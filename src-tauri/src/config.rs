//! Configuration: a TOML file in the user's config directory, validated on load.
//!
//! Secrets may come from the environment instead of the file:
//! `NOD_FEISHU_APP_SECRET`, `NOD_WEBHOOK_SECRET`.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
mod profile;
pub(crate) mod quality;
pub use profile::ReviewProfile;

pub const LANGUAGES: [&str; 2] = ["zh-CN", "en"];
pub const APPROVE_MODES: [&str; 2] = ["auto", "never"];
/// Built-in notification channels ("none" is the legacy single-channel value for "nothing").
pub const CHANNELS: [&str; 8] = [
    "system",
    "feishu",
    "feishu_bot",
    "webhook",
    "dingtalk",
    "wecom",
    "slack",
    "none",
];
/// Built-in review engines.
pub const ENGINES: [&str; 5] = ["claude", "codex", "antigravity", "kimi", "api"];
/// Built-in code hosts.
pub const FORGES: [&str; 4] = ["github", "gitlab", "gitee", "gitea"];
pub const RECIPIENT_TYPES: [&str; 4] = ["open_id", "union_id", "user_id", "email"];

/// The Feishu recipient as `<type>:<id>`, from what people actually type: an email address, an open_id ("ou_…") or a
/// union_id ("on_…") needs no prefix. An explicit `<type>:<id>` is kept; anything else is returned as typed, so
/// validation can say what is wrong.
pub fn feishu_recipient(raw: &str) -> String {
    let s = raw.trim();
    if let Some((t, id)) = s.split_once(':') {
        // "Email:a@b.c" as typed: the type is matched without case and written the way Feishu expects
        let t = t.to_ascii_lowercase();
        if RECIPIENT_TYPES.contains(&t.as_str()) {
            return format!("{t}:{}", id.trim());
        }
    }
    if s.contains('@') && !s.contains(char::is_whitespace) {
        format!("email:{s}")
    } else if s.starts_with("ou_") {
        format!("open_id:{s}")
    } else if s.starts_with("on_") {
        format!("union_id:{s}")
    } else {
        s.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Followup {
    Off,
    SameTargeted,
    OtherTargeted,
    DualFull,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    #[default]
    Single,
    Smart,
    Multi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Smart {
    pub files: usize,
    pub changed_lines: usize,
    pub modules: usize,
}

impl Default for Smart {
    fn default() -> Self {
        Self {
            files: 20,
            changed_lines: 800,
            modules: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeRule {
    pub repo: String,
    pub mode: ReviewMode,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Callers {
    #[default]
    Off,
    Observe,
    On,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Orchestration {
    pub mode: ReviewMode,
    pub smart: Smart,
    pub max_children: usize,
    pub parallel_per_pr: usize,
    pub parallel_total: usize,
    pub max_replans: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub per_repo: Vec<ModeRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub followup: Option<Followup>,
    pub callers: Callers,
    pub context_lines: u16,
    pub deletion_checks: bool,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub model_aliases: std::collections::BTreeMap<String, String>,
    /// Preferences only reorder eligible routes. They never enable an engine.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub preferred_models: std::collections::BTreeMap<String, Pick>,
}

impl Default for Orchestration {
    fn default() -> Self {
        Self {
            mode: ReviewMode::Single,
            smart: Smart::default(),
            max_children: 6,
            parallel_per_pr: 3,
            parallel_total: 4,
            max_replans: 2,
            per_repo: vec![],
            followup: None,
            callers: Callers::Off,
            context_lines: 20,
            deletion_checks: false,
            model_aliases: Default::default(),
            preferred_models: Default::default(),
        }
    }
}

impl Orchestration {
    fn empty(&self) -> bool {
        self == &Self::default()
    }
}

impl Review {
    pub fn followup(&self) -> Followup {
        self.orchestration
            .followup
            .unwrap_or(if self.targeted_recheck {
                Followup::SameTargeted
            } else {
                Followup::Off
            })
    }

    pub fn mode_for(&self, repo: &str, me: &str) -> ReviewMode {
        let policy = &self.orchestration;
        policy
            .per_repo
            .iter()
            .find(|r| repo_matches(&r.repo, repo, me))
            .map_or(policy.mode, |r| r.mode)
    }

    pub fn required_checks(&self, repo: &str, me: &str) -> bool {
        self.quality_for(repo)
            .is_some_and(quality::Quality::required)
            || self.orchestration.callers == Callers::Required
            || matches!(
                self.followup(),
                Followup::OtherTargeted | Followup::DualFull
            )
            || self.mode_for(repo, me) != ReviewMode::Single
    }

    // Scheduling affects when evidence arrives, never which evidence is mandatory.
    // Keep the checkpoint and the pre-publication check in agreement.
    pub(crate) fn effective_orchestration(&self, repo: &str, me: &str) -> Orchestration {
        let defaults = Orchestration::default();
        let mut effective = self.orchestration.clone();
        effective.mode = self.mode_for(repo, me);
        effective.per_repo.clear();
        effective.parallel_per_pr = defaults.parallel_per_pr;
        effective.parallel_total = defaults.parallel_total;
        effective
    }

    pub fn required_policy(&self, repo: &str, me: &str) -> String {
        if !self.required_checks(repo, me) {
            return String::new();
        }
        let effective = self.effective_orchestration(repo, me);
        let checks = self
            .quality_for(repo)
            .filter(|q| q.formal())
            .map(quality::Quality::fingerprint);
        let data = if let Some(checks) = checks {
            serde_json::to_vec(&(2, effective, self.followup(), checks))
        } else {
            serde_json::to_vec(&(1, effective, self.followup()))
        }
        .expect("review policy contains only settings");
        crate::util::digest(data)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Review {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quality: Vec<quality::Quality>,
    #[serde(skip_serializing_if = "Orchestration::empty")]
    pub orchestration: Orchestration,
    /// Before: the default engine, always switched on. Read from older settings into `engines`, never written.
    #[serde(skip_serializing)]
    pub engine: String,
    /// Use another engine for some repositories (first match wins).
    pub per_repo: Vec<EngineRule>,
    /// Before: the engine to use when the default failed. Read from older settings into `engines`, never written.
    #[serde(skip_serializing)]
    pub fallback: String,
    /// Claude Code (the original settings, kept at the top level of [review] for older files).
    pub claude: String,
    pub claude_config_dir: String,
    pub model: String,
    pub timeout_min: f64,
    /// Shared by all model invocations for the same run. Zero disables the count limit.
    pub max_requests: u32,
    /// Check selected high-risk paths in a fresh context before accepting a clean verdict.
    pub targeted_recheck: bool,
    /// Upper bound within the time left on this engine's review.
    pub recheck_timeout_seconds: u32,
    pub max_attempts: u32,
    /// How many pull requests one code-host account reviews at the same time. Two commits of the same PR never run
    /// together.
    pub concurrency: u32,
    pub ci_wait_max_min: f64,
    pub ci_none_grace_min: f64,
    pub rereview_days: f64,
    /// Show the current review in one editable comment on the pull request.
    pub progress_comment: bool,
    /// Write structured diagnostics for review and dry-run workers.
    pub debug: bool,
    /// Add a short signature ("tail") at the end of every review Nod posts.
    pub footer_enabled: bool,
    /// The signature text (Markdown); empty = Nod's own, naming the engine. `{engine}` is replaced by the engine's
    /// name.
    pub footer: String,
    pub codex: Codex,
    pub antigravity: Antigravity,
    pub kimi: Kimi,
    /// Gemini CLI, replaced by Antigravity: still read so that older settings files load, never written.
    #[serde(skip_serializing)]
    pub gemini: Gemini,
    pub api: ApiEngine,
    /// More OpenAI-compatible endpoints, each an engine of its own (`api:<id>`), beside `api`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub apis: Vec<ApiEngine>,
    /// The engines switched on. Each review takes one of them at random (a repository's own engine first, when a
    /// rule names one) and, when it fails, the next, until one gives a verdict. Not set (older files): the ones in
    /// use (default, fallback, per-repository rules); `upgrade` fills it in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engines: Option<Vec<String>>,
    /// The models of each engine that take part in the draw, with their weights (`[[review.pool.claude]]`). An
    /// engine not listed draws only the model it is set to use, with weight 1; a model with weight 0 sits out.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pool: std::collections::BTreeMap<String, Vec<PoolModel>>,
}

/// One model of an engine in the draw. Each review orders every (engine, model) switched on at random, the chance
/// of going first in proportion to `weight`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[serde(default, deny_unknown_fields)]
pub struct PoolModel {
    /// Empty = the engine's own default model.
    pub model: String,
    pub weight: u32,
}

impl Default for PoolModel {
    fn default() -> Self {
        PoolModel {
            model: String::new(),
            weight: 1,
        }
    }
}

/// One way to review: an engine and the model it uses ("" = its default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub engine: String,
    pub model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct EngineRule {
    /// Repository pattern, as in [scope].
    pub repo: String,
    pub engine: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Codex {
    pub exe: String,
    pub model: String,
}

impl Default for Codex {
    fn default() -> Self {
        Codex {
            exe: "codex".into(),
            model: String::new(),
        }
    }
}

/// Google Antigravity CLI (`agy`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Antigravity {
    pub exe: String,
    pub model: String,
    /// Antigravity has no operating-system sandbox here, only its "plan" mode. Its verdicts never lead to an approval
    /// unless this is turned on explicitly.
    pub allow_approve: bool,
}

impl Default for Antigravity {
    fn default() -> Self {
        Antigravity {
            exe: "agy".into(),
            model: String::new(),
            allow_approve: false,
        }
    }
}

/// Kimi Code CLI (`kimi`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Kimi {
    pub exe: String,
    /// A model alias from Kimi Code's config.toml; empty = its default_model.
    pub model: String,
}

impl Default for Kimi {
    fn default() -> Self {
        Kimi {
            exe: "kimi".into(),
            model: String::new(),
        }
    }
}

/// Settings of the Gemini CLI engine of 0.1.x (see [`Review::gemini`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Gemini {
    pub exe: String,
    pub model: String,
    pub allow_approve: bool,
}

impl Default for Gemini {
    fn default() -> Self {
        Gemini {
            exe: "gemini".into(),
            model: String::new(),
            allow_approve: false,
        }
    }
}

/// Any OpenAI-compatible chat completions endpoint (OpenAI, DeepSeek, Qwen, OpenRouter, Ollama, …).
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
#[serde(default, deny_unknown_fields)]
#[ts(rename = "ApiEndpoint")]
pub struct ApiEngine {
    /// For an endpoint in `review.apis`: its engine is `api:<id>`. Empty for `review.api` itself.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// What the window calls it; empty = "OpenAI-compatible API".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The wire protocol, one of API_PROTOCOLS: "openai" (chat completions), "openai-responses", "anthropic"
    /// (Messages) or "google" (Gemini generateContent).
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    /// Stored in the system keychain; only kept here when the keychain is unavailable.
    pub key: String,
    /// A JSON object merged into every request (`{"temperature": 0.2, "top_p": 0.9}`); a `null` value takes a
    /// default out (`{"temperature": null}`). Empty: the defaults alone.
    pub params: String,
    /// No longer used: the engine finds the model's context by itself. Still read so that settings files of 0.1.x
    /// load; never written.
    #[serde(skip_serializing)]
    #[ts(skip)]
    pub max_diff_kb: u64,
    /// The endpoint's models as listed in the window; `model` is the one that reviews.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ApiModel>,
    /// How the window draws it; none = its initial (or the plug, unnamed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Avatar>,
}

/// A picture for an API engine, made in the window: up to two characters on a colour, or an image.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[serde(default, deny_unknown_fields)]
pub struct Avatar {
    /// Up to two characters; empty = the engine's initial.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// "solid" (white text on the colour) or "outline" (coloured text and ring).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub style: String,
    /// A colour of the window's palette, by name ("blue", "g-ocean", …).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    /// A small picture (a data: URL, at most 96 px), drawn instead of the text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image: String,
}

/// One model of an API endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[serde(default, deny_unknown_fields)]
pub struct ApiModel {
    pub id: String,
    /// Context length in tokens; 0 = not known (the engine finds out by itself).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub context: u64,
    /// What the window shows; empty = the id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

impl Default for ApiEngine {
    fn default() -> Self {
        ApiEngine {
            id: String::new(),
            name: String::new(),
            protocol: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: String::new(),
            key: String::new(),
            params: String::new(),
            max_diff_kb: 0,
            models: vec![],
            avatar: None,
        }
    }
}

/// Request fields the API engine fills in itself; `review.api.params` cannot set them.
pub const API_RESERVED: [&str; 5] = ["model", "messages", "tools", "tool_choice", "stream"];

/// Protocols an API endpoint can speak.
pub const API_PROTOCOLS: [&str; 4] = ["openai", "openai-responses", "anthropic", "google"];

impl ApiEngine {
    /// The context length (tokens) listed for the reviewing model, if any.
    pub fn context(&self) -> Option<u64> {
        self.models
            .iter()
            .find(|m| m.id == self.model)
            .map(|m| m.context)
            .filter(|&c| c > 0)
    }

    /// `params` read as a JSON object (empty when it is empty).
    pub fn extra(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        if self.params.trim().is_empty() {
            return Ok(Default::default());
        }
        let v: serde_json::Value = serde_json::from_str(&self.params)
            .map_err(|e| anyhow!("review.api.params is not valid JSON: {e}"))?;
        let serde_json::Value::Object(m) = v else {
            return Err(anyhow!(
                "review.api.params must be a JSON object, like {{\"temperature\": 0.2}}"
            ));
        };
        if let Some(k) = m.keys().find(|k| API_RESERVED.contains(&k.as_str())) {
            return Err(anyhow!(
                "review.api.params cannot set {k:?}: Nod fills it in itself"
            ));
        }
        Ok(m)
    }
}

impl Default for Review {
    fn default() -> Self {
        Review {
            quality: vec![],
            orchestration: Orchestration::default(),
            engine: String::new(),
            per_repo: vec![],
            fallback: String::new(),
            claude: "claude".into(),
            claude_config_dir: String::new(),
            model: String::new(),
            timeout_min: 25.0,
            max_requests: 0,
            targeted_recheck: true,
            recheck_timeout_seconds: 300,
            max_attempts: 2,
            concurrency: 3,
            ci_wait_max_min: 60.0,
            ci_none_grace_min: 10.0,
            rereview_days: 14.0,
            progress_comment: false,
            debug: false,
            footer_enabled: true,
            footer: String::new(),
            codex: Codex::default(),
            antigravity: Antigravity::default(),
            kimi: Kimi::default(),
            gemini: Gemini::default(),
            api: ApiEngine::default(),
            apis: vec![],
            engines: None,
            pool: Default::default(),
        }
    }
}

/// Which pull requests get reviewed.
///
/// Patterns: `owner/repo`, `owner/*` (a whole user or organisation), `*/repo`, `*`, and `@me` for your own login,
/// e.g. `@me/*`. Matching is case-insensitive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scope {
    /// Only these repositories (empty = every repository you are asked to review in).
    pub repos: Vec<String>,
    pub exclude_repos: Vec<String>,
    /// Only PRs by these authors are reviewed when they ask you (logins, as in [approve]; empty = anyone). A PR you
    /// hand to Nod yourself ("Review" in the window) is reviewed whoever wrote it.
    pub authors: Vec<String>,
    pub exclude_authors: Vec<String>,
    /// Also review PRs that request a review from a team you are in, not only from you personally.
    pub team_requests: bool,
}

/// When an approval may be posted. These rules come on top of the quality rules (no high-severity issue, ...);
/// a PR outside them still gets a review with comments, just never an approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Approve {
    /// "auto": approve when every rule passes; "never": comment only.
    pub mode: String,
    /// Repositories where approving is allowed (patterns; empty = every reviewed repository).
    pub repos: Vec<String>,
    /// PR authors whose PRs may be approved (logins; `*`, `@me` and `name[bot]` allowed; empty = anyone).
    pub authors: Vec<String>,
    pub exclude_repos: Vec<String>,
    pub exclude_authors: Vec<String>,
    /// Approve whenever asked, whatever the review finds and whether or not CI passed: PRs matching any of these
    /// rules. The review still runs and its comments are posted. Independent of `mode`.
    pub always: Vec<AlwaysRule>,
    /// Earlier form of `always` (an author anywhere / a whole repository); read once and turned into rules.
    #[serde(skip_serializing)]
    pub always_authors: Vec<String>,
    #[serde(skip_serializing)]
    pub always_repos: Vec<String>,
}

/// One "always approve" rule: PRs in `repo` by `author`. An empty side matches anything; not both empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AlwaysRule {
    pub repo: String,
    pub author: String,
}

impl AlwaysRule {
    pub fn matches(&self, repo: &str, author: &str, me: &str) -> bool {
        (!self.repo.is_empty() || !self.author.is_empty())
            && (self.repo.is_empty() || repo_matches(&self.repo, repo, me))
            && (self.author.is_empty() || author_matches(&self.author, author, me))
    }
}

impl Default for Approve {
    fn default() -> Self {
        Approve {
            mode: "auto".into(),
            repos: vec![],
            authors: vec![],
            exclude_repos: vec![],
            exclude_authors: vec![],
            always: vec![],
            always_authors: vec![],
            always_repos: vec![],
        }
    }
}

/// Case-insensitive match of `owner/repo` against a pattern (`owner/repo`, `owner/*`, `*/repo`, `*`, `@me/...`).
pub fn repo_matches(pattern: &str, repo: &str, me: &str) -> bool {
    let p = pattern.trim().replace("@me", me).to_lowercase();
    let r = repo.to_lowercase();
    if p == "*" {
        return true;
    }
    // `owner/*` matches everything below owner (some hosts nest groups); `*/name` matches the last segment.
    if let Some(prefix) = p.strip_suffix("/*") {
        return prefix != "*" && r.starts_with(&format!("{prefix}/"))
            || prefix == "*" && r.contains('/');
    }
    if let Some(name) = p.strip_prefix("*/") {
        return r.rsplit_once('/').is_some_and(|(_, n)| n == name);
    }
    p == r
}

/// Case-insensitive match of a PR author against a pattern: a login (`alice`, `dependabot[bot]`), `@me`, or a
/// wildcard pattern where `*` matches any run of characters (`*`, `*[bot]`, `renovate*`).
pub fn author_matches(pattern: &str, author: &str, me: &str) -> bool {
    let p = pattern.trim();
    let p = if p.eq_ignore_ascii_case("@me") {
        me.to_lowercase()
    } else {
        p.to_lowercase()
    };
    wildcard(&p, &author.to_lowercase())
}

/// `*` matches any (possibly empty) run of characters; everything else literally.
fn wildcard(p: &str, s: &str) -> bool {
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == s;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !s.starts_with(first)
        || !s[first.len()..].ends_with(last)
        || s.len() < first.len() + last.len()
    {
        return false;
    }
    let mut rest = &s[first.len()..s.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// `true` if selected by the include list (empty = everything) and not by the exclude list.
pub fn selected(include: &[String], exclude: &[String], m: impl Fn(&str) -> bool) -> bool {
    (include.is_empty() || include.iter().any(|p| m(p))) && !exclude.iter().any(|p| m(p))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Daemon {
    pub poll_seconds: f64,
    pub refresh_seconds: f64,
}

impl Default for Daemon {
    fn default() -> Self {
        Daemon {
            poll_seconds: 30.0,
            refresh_seconds: 120.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Feishu {
    pub app_id: String,
    pub app_secret: String,
    /// `<type>:<id>` with type in RECIPIENT_TYPES
    pub recipient: String,
    /// The recipient's name, when it was found by signing in to Feishu (shown only).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub recipient_name: String,
    /// The app's name, when it was connected from the window (shown only).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app_name: String,
    pub domain: String,
}

impl Default for Feishu {
    fn default() -> Self {
        Feishu {
            app_id: String::new(),
            app_secret: String::new(),
            recipient: String::new(),
            recipient_name: String::new(),
            app_name: String::new(),
            domain: "https://open.feishu.cn".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Webhook {
    pub url: String,
    /// HMAC-SHA256 key for the X-Nod-Signature header
    pub secret: String,
}

/// A chat robot reached through an incoming-webhook URL (DingTalk, WeCom, Slack). The URL carries the robot's token,
/// so it is stored in the system keychain like a password.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Robot {
    pub url: String,
    /// Signature secret (optional): DingTalk "加签", Feishu "签名校验"; WeCom and Slack have none.
    pub secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Notify {
    /// Enabled channels (CHANNELS or `ext:<plugin>`). Older files have a single `channel` instead.
    pub channels: Vec<String>,
    /// Legacy single channel; read when `channels` is empty.
    pub channel: String,
    pub feishu: Feishu,
    pub webhook: Webhook,
    /// A Feishu / Lark group's custom bot (an incoming webhook), as opposed to `feishu`, the Feishu app.
    pub feishu_bot: Robot,
    pub dingtalk: Robot,
    pub wecom: Robot,
    pub slack: Robot,
}

impl Default for Notify {
    fn default() -> Self {
        Notify {
            channels: vec![],
            channel: "none".into(),
            feishu: Feishu::default(),
            webhook: Webhook::default(),
            feishu_bot: Robot::default(),
            dingtalk: Robot::default(),
            wecom: Robot::default(),
            slack: Robot::default(),
        }
    }
}

impl Notify {
    /// The channels in effect (new list, or the legacy single channel).
    pub fn active(&self) -> Vec<String> {
        if !self.channels.is_empty() {
            return self
                .channels
                .iter()
                .filter(|c| *c != "none")
                .cloned()
                .collect();
        }
        if self.channel.is_empty() || self.channel == "none" {
            vec![]
        } else {
            vec![self.channel.clone()]
        }
    }
}

/// One code-host account.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ForgeAccount {
    /// Stable id: names the state file and keychain entry. `github` is the original GitHub account.
    pub id: String,
    /// FORGES or `ext:<plugin>`
    pub kind: String,
    /// Web address for self-hosted instances / GitHub Enterprise (empty = the public service).
    pub url: String,
    pub enabled: bool,
    /// Stored in the system keychain; only kept here when the keychain is unavailable. (GitHub signs in with Nod's OAuth App instead; see forge::github_auth.)
    pub token: String,
    /// Settings of an external plugin.
    #[serde(skip_serializing_if = "toml::Table::is_empty")]
    pub settings: toml::Table,
}

impl ForgeAccount {
    /// The keychain name of this account's token.
    pub fn secret_name(&self) -> String {
        format!("forge.{}.token", self.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub language: String,
    /// Code-host accounts. Empty = the original single GitHub account (id `github`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub forges: Vec<ForgeAccount>,
    /// Settings of external plugins, by plugin name.
    #[serde(skip_serializing_if = "toml::Table::is_empty")]
    pub plugins: toml::Table,
    pub review: Review,
    /// Named review profiles bound to repositories; when empty, top-level [review] / [approve] apply.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_profiles: Vec<ReviewProfile>,
    /// Default profile ID used when no repository pattern matches; empty falls back to globals.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default_profile: String,
    pub scope: Scope,
    pub approve: Approve,
    pub daemon: Daemon,
    pub notify: Notify,
    /// Runtime only, never written.
    #[serde(skip)]
    pub dry_run: bool,
    /// Development aid, not documented.
    #[serde(skip)]
    pub test_direct_button_on_own_pr: bool,
    /// Runtime only: the engine someone picked for this one review ("Review" with an engine chosen), tried first.
    #[serde(skip)]
    pub engine_first: String,
    /// Runtime only: the model picked with `engine_first`; empty = the engine's models drawn as usual.
    #[serde(skip)]
    pub model_first: String,
    /// Runtime only: active profile ID applied by `for_repo`.
    #[serde(skip)]
    pub active_profile: String,
    /// Bound only for the duration of one scheduled task.
    #[serde(skip)]
    pub(crate) task: Option<std::sync::Arc<dyn crate::review_context::TaskBudget>>,
    #[serde(skip)]
    pub(crate) inputs: Option<std::sync::Arc<crate::review_context::Inputs>>,
    #[serde(skip)]
    pub(crate) assignment: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            language: "zh-CN".into(),
            forges: vec![],
            plugins: toml::Table::new(),
            review: Review::default(),
            review_profiles: vec![],
            default_profile: String::new(),
            scope: Scope::default(),
            approve: Approve::default(),
            daemon: Daemon::default(),
            notify: Notify::default(),
            dry_run: false,
            test_direct_button_on_own_pr: false,
            engine_first: String::new(),
            model_first: String::new(),
            active_profile: String::new(),
            task: None,
            inputs: None,
            assignment: String::new(),
        }
    }
}

fn is_repo_pattern(s: &str) -> bool {
    if s == "*" {
        return true;
    }
    let ok = |p: &str| {
        !p.is_empty()
            && (p == "*"
                || p == "@me"
                || p.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)))
    };
    let parts: Vec<&str> = s.split('/').collect();
    parts.len() >= 2 && parts.iter().all(|p| ok(p))
}

/// `@me`, or a code-host login, optionally ending in `[bot]`, with `*` wildcards.
fn is_login_pattern(s: &str) -> bool {
    if s.eq_ignore_ascii_case("@me") {
        return true;
    }
    let core = s.strip_suffix("[bot]").unwrap_or(s);
    !core.is_empty()
        && core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._*".contains(c))
}

fn http(u: &str) -> bool {
    u.starts_with("http://") || u.starts_with("https://")
}

fn valid_base_url(url: &str, api_suffix: Option<&str>) -> bool {
    url.is_empty()
        || http(url)
            && ureq::get(url).request_url().is_ok_and(|parsed| {
                let u = parsed.as_url();
                u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
                    && api_suffix.is_none_or(|sfx| !u.path().trim_end_matches('/').ends_with(sfx))
            })
}

/// Parse the address with the REST client's URL parser without sending a request.
pub(crate) fn valid_gitlab_url(url: &str) -> bool {
    valid_base_url(url, Some("/api/v4"))
}

impl Config {
    pub(crate) fn compatible_route(&self, pick: &Pick) -> bool {
        self.task
            .as_ref()
            .and_then(|t| t.protocols())
            .is_none_or(|p| p.allows(&pick.engine, &pick.model))
    }

    pub(crate) fn reserve_request(&self, timeout: Duration) -> Result<Duration> {
        match &self.task {
            Some(task) => task.reserve(timeout),
            None => Ok(timeout),
        }
    }

    /// Settings written by earlier versions, in their current form.
    pub fn upgrade(&mut self) {
        // Gemini CLI became Antigravity CLI: the engine choice carries over, its program and model do not (another
        // program, other model names), nor its approval opt-in, which was given for the other program
        let r = &mut self.review;
        for e in [&mut r.engine, &mut r.fallback]
            .into_iter()
            .chain(r.per_repo.iter_mut().map(|x| &mut x.engine))
            .chain(self.review_profiles.iter_mut().map(|p| &mut p.engine))
        {
            if e == "gemini" {
                *e = "antigravity".into();
            }
        }
        // "Default" and "fallback" gave way to one list of engines switched on, tried in random order. The default
        // was always on, so it joins the list; the fallback only when the list was not set (it was off otherwise).
        let legacy = std::mem::take(&mut r.engine);
        let fallback = std::mem::take(&mut r.fallback);
        let derived = r.engines.is_none();
        let mut on = r.engines.take().unwrap_or_default();
        let mut add = |e: &str| {
            if !e.is_empty() && !on.iter().any(|x| x == e) {
                on.push(e.to_string());
            }
        };
        add(&legacy);
        if derived {
            add(&fallback);
            for rule in &r.per_repo {
                add(&rule.engine);
            }
        }
        if derived && on.is_empty() {
            on.push("claude".into()); // an old file that never named an engine used Claude Code
        }
        // the default came first; keep it first so the list reads as before
        if let Some(i) = on.iter().position(|e| *e == legacy) {
            let d = on.remove(i);
            on.insert(0, d);
        }
        r.engines = Some(on);
        let a = &mut self.approve;
        for author in std::mem::take(&mut a.always_authors) {
            a.always.push(AlwaysRule {
                repo: String::new(),
                author,
            });
        }
        for repo in std::mem::take(&mut a.always_repos) {
            a.always.push(AlwaysRule {
                repo,
                author: String::new(),
            });
        }
    }

    fn validate_notifications(&self, errs: &mut Vec<String>) {
        let active = self.notify.active();
        let legacy = self.notify.channels.is_empty();
        if legacy
            && !CHANNELS.contains(&self.notify.channel.as_str())
            && !self.notify.channel.starts_with("ext:")
        {
            errs.push(format!(
                "notify.channel must be one of {CHANNELS:?}, got {:?}",
                self.notify.channel
            ));
        }
        for ch in &active {
            if !CHANNELS.contains(&ch.as_str()) && !ch.starts_with("ext:") {
                errs.push(format!("notify.channels: unknown channel {ch:?}"));
            }
        }
        let on = |c: &str| active.iter().any(|x| x == c);
        if on("feishu") {
            let f = &self.notify.feishu;
            if f.app_id.is_empty() {
                errs.push("notify.feishu.app_id is required for the Feishu channel".into());
            }
            if self.feishu_secret().is_empty() {
                errs.push(
                    "notify.feishu.app_secret (or env NOD_FEISHU_APP_SECRET) is required".into(),
                );
            }
            let r = feishu_recipient(&f.recipient);
            let (t, id) = r.split_once(':').unwrap_or(("", ""));
            if !RECIPIENT_TYPES.contains(&t) || id.is_empty() {
                errs.push(format!(
                    "notify.feishu.recipient must be an email address, an open_id (ou_…) or a union_id (on_…), or \"<type>:<id>\" (types: {})",
                    RECIPIENT_TYPES.join(", ")
                ));
            }
            if !valid_base_url(&f.domain, None) {
                errs.push(
                    "notify.feishu.domain must be an http(s) URL without credentials, query parameters or fragments"
                        .into(),
                );
            }
        }

        if on("webhook") && !http(&self.notify.webhook.url) {
            errs.push("notify.webhook.url must be an http(s) URL for the webhook channel".into());
        }
        for (name, robot) in [
            ("feishu_bot", &self.notify.feishu_bot),
            ("dingtalk", &self.notify.dingtalk),
            ("wecom", &self.notify.wecom),
            ("slack", &self.notify.slack),
        ] {
            if on(name) && !http(&robot.url) {
                errs.push(format!(
                    "notify.{name}.url must be the robot's http(s) webhook URL"
                ));
            }
        }
    }

    // A missing keychain entry must not keep unrelated channels and reviews offline.
    pub fn isolate_invalid_channels(&mut self) {
        let active = self.notify.active();
        let mut kept = Vec::new();
        for channel in active {
            self.notify.channels = vec![channel.clone()];
            let mut errors = Vec::new();
            self.validate_notifications(&mut errors);
            if errors.is_empty() {
                kept.push(channel);
            } else {
                crate::warn!(
                    "skipping notification channel {channel}: {}",
                    errors.join(", ")
                );
            }
        }
        self.notify.channels = kept;
        self.notify.channel = "none".into();
    }

    pub fn validate_api_selection(&self) -> Result<()> {
        for engine in self.enabled_engines() {
            if let Some(api) = self.api_for(&engine) {
                let pooled = self.review.pool.get(&engine).is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.weight > 0 && !item.model.trim().is_empty())
                });
                if api.model.trim().is_empty() && !pooled {
                    return Err(anyhow!(
                        "{engine}: select a model or disable the API engine"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Saving and importing settings checks every account. At startup the daemon checks
    /// each account separately, after validating the policy shared by all accounts.
    pub fn validate(self) -> Result<Self> {
        let errors = self
            .forges
            .iter()
            .filter_map(|a| self.validate_account(a).err())
            .map(|e| e.to_string())
            .collect();
        self.validate_settings(errors)
    }

    pub fn validate_shared(self) -> Result<Self> {
        self.validate_settings(Vec::new())
    }

    pub fn validate_account(&self, a: &ForgeAccount) -> Result<()> {
        // Accounts sharing an id would share credentials, queues and review history.
        // Reject both, regardless of their order or whether one is disabled.
        let valid_id = !a.id.is_empty()
            && a.id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid_id || self.forges.iter().filter(|other| other.id == a.id).count() > 1 {
            return Err(anyhow!(
                "forges: id {:?} must be unique and made of letters, digits, - and _",
                a.id
            ));
        }
        if !FORGES.contains(&a.kind.as_str()) && !a.kind.starts_with("ext:") {
            return Err(anyhow!("forges.{}: unknown kind {:?}", a.id, a.kind));
        }
        if a.kind == "gitea" && (a.url.is_empty() || !valid_base_url(&a.url, Some("/api/v1"))) {
            return Err(anyhow!(
                "forges.{}: Gitea needs its web root without credentials, query parameters, fragments or /api/v1",
                a.id
            ));
        }
        if a.kind == "gitee" && !valid_base_url(&a.url, Some("/api/v5")) {
            return Err(anyhow!(
                "forges.{}: use the Gitee web root without credentials, query parameters, fragments or /api/v5",
                a.id
            ));
        }
        if a.kind == "gitlab" && !valid_gitlab_url(&a.url) {
            return Err(anyhow!("forges.{}: use the GitLab web root without credentials, query parameters or /api/v4", a.id));
        }
        if !a.url.is_empty() && !http(&a.url) && a.kind != "github" {
            return Err(anyhow!("forges.{}: url must start with http(s)://", a.id));
        }
        Ok(())
    }

    fn validate_settings(self, mut errs: Vec<String>) -> Result<Self> {
        self.review.validate_quality(&self.forges, &mut errs);
        for r in &self.approve.always {
            let ok = (!r.repo.is_empty() || !r.author.is_empty())
                && (r.repo.is_empty() || is_repo_pattern(&r.repo))
                && (r.author.is_empty() || is_login_pattern(&r.author));
            if !ok {
                errs.push(format!(
                    "approve.always: repo {:?} / author {:?} needs a repository pattern, a login, or both",
                    r.repo, r.author
                ));
            }
        }
        if !LANGUAGES.contains(&self.language.as_str()) {
            errs.push(format!(
                "language must be one of {LANGUAGES:?}, got {:?}",
                self.language
            ));
        }
        let r = &self.review;
        if !APPROVE_MODES.contains(&self.approve.mode.as_str()) {
            errs.push(format!(
                "approve.mode must be one of {APPROVE_MODES:?}, got {:?}",
                self.approve.mode
            ));
        }
        for (name, v) in [
            ("timeout_min", r.timeout_min),
            ("ci_wait_max_min", r.ci_wait_max_min),
            ("ci_none_grace_min", r.ci_none_grace_min),
            ("rereview_days", r.rereview_days),
        ] {
            if v < 0.0 {
                errs.push(format!("review.{name} must be >= 0"));
            }
        }
        let o = &r.orchestration;
        if !(1..=32).contains(&o.max_children)
            || !(1..=8).contains(&o.parallel_per_pr)
            || o.parallel_per_pr > o.max_children
            || !(1..=16).contains(&o.parallel_total)
            || o.max_replans > 3
        {
            errs.push("review.orchestration: max_children 1..32, parallel_per_pr 1..8 (at most max_children), parallel_total 1..16, max_replans 0..3".into());
        }
        if r.followup() == Followup::DualFull && o.max_children < 2 {
            errs.push("review.orchestration.dual_full requires max_children >= 2".into());
        }
        if o.preferred_models.iter().any(|(role, p)| {
            !matches!(
                role.as_str(),
                "lead" | "module" | "bugs" | "verify" | "contract" | "quality"
            ) || p.engine.trim().is_empty()
                || p.engine.chars().any(char::is_control)
                || p.model.chars().any(char::is_control)
        }) {
            errs.push(
                "review.orchestration.preferred_models contains an invalid role or model".into(),
            );
        }
        if [o.smart.files, o.smart.changed_lines, o.smart.modules].contains(&0)
            || o.per_repo.iter().any(|rule| !is_repo_pattern(&rule.repo))
        {
            errs.push("review.orchestration: invalid repository pattern or smart threshold".into());
        }
        if !(1..=100).contains(&r.orchestration.context_lines) {
            errs.push("review.orchestration.context_lines must be between 1 and 100".into());
        }
        if r.orchestration.model_aliases.iter().any(|(k, v)| {
            k.trim().is_empty()
                || v.trim().is_empty()
                || k.len() > 200
                || v.len() > 200
                || k.chars().chain(v.chars()).any(char::is_control)
        }) {
            errs.push("review.orchestration.model_aliases contains an invalid model ID".into());
        }
        if r.recheck_timeout_seconds < 15 {
            errs.push("review.recheck_timeout_seconds must be >= 15".into());
        }
        if r.max_attempts < 1 {
            errs.push("review.max_attempts must be >= 1".into());
        }
        if !(1..=16).contains(&r.concurrency) {
            errs.push("review.concurrency must be between 1 and 16".into());
        }
        if let Err(e) = r.api.extra() {
            errs.push(e.to_string());
        }
        for a in std::iter::once(&r.api).chain(&r.apis) {
            if !a.protocol.is_empty() && !API_PROTOCOLS.contains(&a.protocol.as_str()) {
                errs.push(format!(
                    "review.api{}: protocol must be one of {API_PROTOCOLS:?}, got {:?}",
                    if a.id.is_empty() {
                        String::new()
                    } else {
                        format!("s.{}", a.id)
                    },
                    a.protocol
                ));
            }
        }
        let mut api_ids = std::collections::HashSet::new();
        for a in &r.apis {
            let id_ok = !a.id.is_empty()
                && a.id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !id_ok || !api_ids.insert(a.id.clone()) {
                errs.push(format!(
                    "review.apis: id {:?} must be unique and made of letters, digits, - and _",
                    a.id
                ));
            }
            if let Err(e) = a.extra() {
                errs.push(format!("review.apis.{}: {e}", a.id));
            }
        }
        if self.daemon.poll_seconds < 10.0 {
            errs.push(
                "daemon.poll_seconds must be >= 10 (GitHub search API is rate limited)".into(),
            );
        }
        for (name, list) in [
            ("scope.repos", &self.scope.repos),
            ("scope.exclude_repos", &self.scope.exclude_repos),
            ("approve.repos", &self.approve.repos),
            ("approve.exclude_repos", &self.approve.exclude_repos),
        ] {
            for x in list {
                if !is_repo_pattern(x) {
                    errs.push(format!("{name}: {x:?} is not owner/repo, owner/* or @me/*"));
                }
            }
        }
        for (name, list) in [
            ("approve.authors", &self.approve.authors),
            ("approve.exclude_authors", &self.approve.exclude_authors),
            ("scope.authors", &self.scope.authors),
            ("scope.exclude_authors", &self.scope.exclude_authors),
        ] {
            for x in list {
                if !is_login_pattern(x) {
                    errs.push(format!("{name}: {x:?} is not a valid login"));
                }
            }
        }
        self.validate_notifications(&mut errs);
        let engine_ok =
            |e: &str| ENGINES.contains(&e) || e.starts_with("ext:") || self.api_for(e).is_some();
        let on = self.enabled_engines();
        if on.is_empty() {
            errs.push("review.engines: switch on at least one review engine".into());
        }
        for e in &on {
            if !engine_ok(e) {
                errs.push(format!(
                    "review.engines: {e:?} is not one of {ENGINES:?}, an `api:` endpoint or an `ext:` plugin"
                ));
            }
        }
        for rule in &self.review.per_repo {
            if !engine_ok(&rule.engine) || !is_repo_pattern(&rule.repo) {
                errs.push(format!(
                    "review.per_repo: {:?} -> {:?} is not a repository pattern and engine",
                    rule.repo, rule.engine
                ));
            }
        }
        let mut profile_ids = std::collections::HashSet::new();
        if self.review_profiles.len() > 64 {
            errs.push("review_profiles: at most 64 profiles".into());
        }
        for (i, p) in self.review_profiles.iter().enumerate() {
            let tag = format!("review_profiles[{}]", i + 1);
            let id_ok = !p.id.is_empty()
                && p.id.len() <= 64
                && p.id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            if !id_ok || !profile_ids.insert(&p.id) {
                errs.push(format!(
                    "{tag}: id {:?} must be unique ASCII alphanumeric, '-' or '_'",
                    p.id
                ));
            }
            if p.name.trim().is_empty() || p.name.len() > 64 || p.name.chars().any(char::is_control)
            {
                errs.push(format!("{tag}: name must be non-empty (up to 64 bytes)"));
            }
            for pat in &p.repos {
                if !is_repo_pattern(pat) {
                    errs.push(format!(
                        "{tag}: {:?} is not a valid repository pattern",
                        pat
                    ));
                }
            }
            if !p.engine.is_empty() && !engine_ok(&p.engine) {
                errs.push(format!("{tag}: engine {:?} is not configured", p.engine));
            }
            if !p.approve_mode.is_empty() && !APPROVE_MODES.contains(&p.approve_mode.as_str()) {
                errs.push(format!(
                    "{tag}: approve_mode must be one of {APPROVE_MODES:?} or empty"
                ));
            }
            if p.preferred_models.iter().any(|(role, pick)| {
                !matches!(
                    role.as_str(),
                    "lead" | "module" | "bugs" | "verify" | "contract" | "quality"
                ) || pick.engine.trim().is_empty()
                    || pick.engine.chars().any(char::is_control)
                    || pick.model.chars().any(char::is_control)
            }) {
                errs.push(format!(
                    "{tag}: preferred_models contains an invalid role or model"
                ));
            }
            if let Some(s) = &p.smart {
                if [s.files, s.changed_lines, s.modules].contains(&0) {
                    errs.push(format!("{tag}: smart thresholds must be >= 1"));
                }
            }
            if let Some(lines) = p.context_lines {
                if !(1..=100).contains(&lines) {
                    errs.push(format!("{tag}: context_lines must be between 1 and 100"));
                }
            }
            if let Some(v) = p.timeout_min {
                if !v.is_finite() || v < 0.0 {
                    errs.push(format!("{tag}: timeout_min must be >= 0"));
                }
            }
            if let Some(v) = p.recheck_timeout_seconds {
                if v < 15 {
                    errs.push(format!("{tag}: recheck_timeout_seconds must be >= 15"));
                }
            }
            let max_children = p
                .max_children
                .unwrap_or(self.review.orchestration.max_children);
            let parallel_per_pr = p
                .parallel_per_pr
                .unwrap_or(self.review.orchestration.parallel_per_pr);
            let max_replans = p
                .max_replans
                .unwrap_or(self.review.orchestration.max_replans);
            if !(1..=32).contains(&max_children)
                || !(1..=8).contains(&parallel_per_pr)
                || parallel_per_pr > max_children
                || max_replans > 3
            {
                errs.push(format!("{tag}: max_children 1..32, parallel_per_pr 1..8 (at most max_children), max_replans 0..3"));
            }
            let eff_followup = p.followup.unwrap_or_else(|| self.review.followup());
            if eff_followup == Followup::DualFull && max_children < 2 {
                errs.push(format!("{tag}: dual_full requires max_children >= 2"));
            }
        }
        if !self.default_profile.is_empty() && !profile_ids.contains(&self.default_profile) {
            errs.push(format!(
                "default_profile {:?} does not match any review profile id",
                self.default_profile
            ));
        }
        if !self.forges.is_empty() && !self.forges.iter().any(|a| a.enabled) {
            errs.push("forges: enable at least one code host account".into());
        }
        if errs.is_empty() {
            Ok(self)
        } else {
            Err(anyhow!(
                "invalid configuration:\n  - {}",
                errs.join("\n  - ")
            ))
        }
    }

    /// The code-host accounts in effect: `[[forges]]`, or the implicit GitHub account of older configurations.
    pub fn accounts(&self) -> Vec<ForgeAccount> {
        if self.forges.is_empty() {
            return vec![ForgeAccount {
                id: "github".into(),
                kind: "github".into(),
                enabled: true,
                ..Default::default()
            }];
        }
        self.forges.clone()
    }

    /// The settings of an OpenAI-compatible engine: `api`, or `api:<id>` from `review.apis`.
    pub fn api_for(&self, engine: &str) -> Option<&ApiEngine> {
        if engine == "api" {
            return Some(&self.review.api);
        }
        let id = engine.strip_prefix("api:")?;
        self.review.apis.iter().find(|a| a.id == id)
    }

    /// The engines switched on (see `review.engines`).
    pub fn enabled_engines(&self) -> Vec<String> {
        // not set only in settings that were never read from text (`parse` fills it in): Nod's own default
        self.review
            .engines
            .clone()
            .unwrap_or_else(|| vec!["claude".into()])
    }

    pub fn engine_on(&self, engine: &str) -> bool {
        self.enabled_engines().iter().any(|e| e == engine)
    }

    pub fn feishu_secret(&self) -> String {
        std::env::var("NOD_FEISHU_APP_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.notify.feishu.app_secret.clone())
    }

    pub fn webhook_secret(&self) -> String {
        std::env::var("NOD_WEBHOOK_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.notify.webhook.secret.clone())
    }
}

pub fn parse(text: &str) -> Result<Config> {
    let mut c = toml::from_str::<Config>(text).map_err(|e| anyhow!("{}", e.to_string().trim()))?;
    c.upgrade();
    Ok(c)
}

pub fn load_from(path: &Path, validate: bool) -> Result<Config> {
    if !path.exists() {
        if validate {
            return Err(anyhow!(
                "no configuration at {}; finish the setup in the Nod window first",
                path.display()
            ));
        }
        return Ok(Config::default());
    }
    let text = fs::read_to_string(path)?;
    let cfg = parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| anyhow!("{}: {e}", path.display()))?;
    if validate {
        cfg.validate()
    } else {
        Ok(cfg)
    }
}

/// The configuration as TOML: how it is stored, and what "Export" writes.
pub fn dumps(cfg: &Config) -> String {
    format!(
        "# Nod configuration. Docs: https://github.com/larrygogo/nod#configuration
{}",
        toml::to_string_pretty(cfg).unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn bad_channel_does_not_disable_other_channels() {
        let mut c = Config::default();
        c.notify.channels = vec!["feishu".into(), "system".into()];
        c.isolate_invalid_channels();
        assert_eq!(c.notify.active(), ["system"]);
    }

    #[test]
    fn empty_api_is_excluded_at_save_and_draw() {
        let mut c = Config::default();
        c.review.engines = Some(vec!["api".into(), "claude".into()]);
        c.review.api.model = " ".into();
        assert!(c.validate_api_selection().is_err());
        assert_eq!(
            crate::reviewer::draw::engines_in_order(&c, "o/r", "me"),
            ["claude"]
        );
        c.review.api.model = "m".into();
        assert!(c.validate_api_selection().is_ok());
    }

    #[test]
    fn a_pool_and_a_picture_come_back_as_they_were_written() {
        // what the window sends: two Claude models with weights, an endpoint with a picture
        let v = serde_json::json!({
            "review": {
                "engines": ["claude", "api:relay"],
                "pool": {"claude": [{"model": "opus", "weight": 3}, {"model": "sonnet", "weight": 1}]},
                "apis": [{"id": "relay", "name": "Relay", "protocol": "openai", "base_url": "https://x.example/v1",
                          "model": "m", "key": "", "params": "",
                          "avatar": {"text": "中转", "style": "outline", "color": "g-sunset", "image": ""}}]
            }
        });
        let c: Config = serde_json::from_value(v).unwrap();
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("[[review.pool.claude]]"), "{text}");
        let back = parse(&text).unwrap();
        assert_eq!(back.review.pool["claude"].len(), 2);
        assert_eq!(back.review.pool["claude"][0].weight, 3);
        let a = back.review.apis[0].avatar.clone().unwrap();
        assert_eq!(
            (a.text.as_str(), a.style.as_str(), a.color.as_str()),
            ("中转", "outline", "g-sunset")
        );
        // nothing set: nothing written
        assert!(!toml::to_string(&Config::default())
            .unwrap()
            .contains("pool"));
        assert!(!toml::to_string(&Config::default())
            .unwrap()
            .contains("avatar"));
    }

    #[test]
    fn feishu_recipient_takes_what_people_type() {
        for (raw, want) in [
            ("you@example.com", "email:you@example.com"),
            (" you@example.com ", "email:you@example.com"),
            ("ou_abc", "open_id:ou_abc"),
            ("on_abc", "union_id:on_abc"),
            ("union_id:on_abc", "union_id:on_abc"),
            ("email:a@b.c", "email:a@b.c"),
            ("Email:a@b.c", "email:a@b.c"),
            ("user_id:123", "user_id:123"),
            ("bob", "bob"),
        ] {
            assert_eq!(feishu_recipient(raw), want, "{raw:?}");
        }
    }

    use super::*;

    #[test]
    fn roundtrip() {
        let mut c = Config {
            language: "en".into(),
            ..Default::default()
        };
        c.scope.repos = vec!["acme/*".into()];
        c.approve.authors = vec!["dependabot[bot]".into()];
        c.notify.channel = "webhook".into();
        c.notify.webhook.url = "https://example.com/h".into();
        let back = parse(&dumps(&c)).unwrap().validate().unwrap();
        assert_eq!(back.language, "en");
        assert_eq!(back.scope.repos, vec!["acme/*"]);
        assert_eq!(back.approve.authors, vec!["dependabot[bot]"]);
        assert_eq!(back.notify.webhook.url, "https://example.com/h");
    }

    #[test]
    fn orchestration_preserves_legacy_settings_and_rejects_invalid_policies() {
        let old = parse("[review]\ntargeted_recheck=false").unwrap();
        assert_eq!(old.review.followup(), Followup::Off);
        assert!(!dumps(&old).contains("orchestration"));
        assert!(!old.review.required_checks("o/r", "me"));
        let cfg = parse(
            r#"[review]
targeted_recheck=false
[review.orchestration]
callers="required"
context_lines=12
followup="other_targeted"
deletion_checks=true
[review.orchestration.model_aliases]
"my-provider/gpt"="example"
"#,
        )
        .unwrap()
        .validate()
        .unwrap();
        assert_eq!(cfg.review.followup(), Followup::OtherTargeted);
        assert!(cfg.review.required_checks("o/r", "me"));
        assert_eq!(
            parse(&dumps(&cfg)).unwrap().review.orchestration,
            cfg.review.orchestration
        );
        for invalid in [
            "callers='auto'",
            "mode='unknown'",
            "max_children=33",
            "parallel_per_pr=7",
            "parallel_total=0",
            "max_replans=4",
            "smart={ files=0 }",
            "per_repo=[{repo='bad',mode='multi'}]",
            "max_children=1\nparallel_per_pr=1\nfollowup='dual_full'",
            "followup='other'",
            "context_lines=0",
            "context_lines=101",
            "model_aliases={ foo='' }",
            "typo=true",
        ] {
            let text = format!("[review.orchestration]\n{invalid}");
            assert!(parse(&text).and_then(Config::validate).is_err(), "{text}");
        }
    }

    #[test]
    fn targeted_recheck_defaults_on_for_old_configs_and_can_be_disabled() {
        let old = parse("[review]\ntimeout_min = 10").unwrap();
        assert!(old.review.targeted_recheck);
        assert_eq!(old.review.recheck_timeout_seconds, 300);
        let mut draft = serde_json::to_value(&old).unwrap();
        draft["review"]["targeted_recheck"] = serde_json::json!(false);
        draft["review"]["recheck_timeout_seconds"] = serde_json::json!(45);
        let changed: Config = serde_json::from_value(draft).unwrap();
        let reloaded = parse(&dumps(&changed)).unwrap().validate().unwrap();
        assert!(!reloaded.review.targeted_recheck);
        assert_eq!(reloaded.review.recheck_timeout_seconds, 45);
        assert_eq!(reloaded.review.timeout_min, 10.);
    }

    #[test]
    fn example_file_is_valid() {
        let c = parse(include_str!("../../examples/config.example.toml"))
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(c.notify.channel, "none");
    }

    #[test]
    fn validation_errors() {
        for (text, msg) in [
            ("language = \"fr\"", "language"),
            ("[approve]\nmode = \"yolo\"", "approve.mode"),
            ("[review]\napprove_policy = \"approve-clean\"", "unknown field"),
            ("[review]\ntimeout_min = \"ten\"", "invalid type"),
            ("[review]\nrecheck_timeout_seconds = 14", "recheck_timeout_seconds"),
            ("[scope]\nrepos = [\"not a repo\"]", "owner/repo"),
            ("[approve]\nauthors = [\"bad name!\"]", "valid login"),
            ("[daemon]\npoll_seconds = 1", "poll_seconds"),
            ("unknown = 1", "unknown field"),
            ("[notify]\nchannel = \"feishu\"", "app_id"),
            ("[notify]\nchannel = \"webhook\"\n[notify.webhook]\nurl = \"ftp://x\"", "http"),
            (
                "[notify]\nchannel = \"feishu\"\n[notify.feishu]\napp_id = \"a\"\napp_secret = \"b\"\nrecipient = \"bob\"",
                "recipient",
            ),
        ] {
            let err = parse(text).and_then(|c| c.validate()).unwrap_err().to_string();
            assert!(err.contains(msg), "{text:?} -> {err}");
        }
    }

    #[test]
    fn patterns() {
        assert!(repo_matches("acme/*", "ACME/api", "me"));
        assert!(repo_matches("acme/api", "acme/api", "me"));
        assert!(!repo_matches("acme/api", "acme/web", "me"));
        assert!(repo_matches("@me/*", "Me/dotfiles", "me"));
        assert!(repo_matches("*/docs", "acme/docs", "me"));
        assert!(repo_matches("*", "x/y", "me"));
        assert!(author_matches("dependabot[bot]", "Dependabot[bot]", "me"));
        assert!(author_matches("@me", "ME", "me"));
        assert!(author_matches("*[bot]", "dependabot[bot]", "me"));
        assert!(author_matches("renovate*", "renovate[bot]", "me"));
        assert!(!author_matches("*[bot]", "alice", "me"));
        assert!(!author_matches("@meow", "xow", "x")); // @me is only replaced as a whole pattern
        assert!(
            is_login_pattern("dependabot[bot]")
                && is_login_pattern("first.last_dev")
                && is_login_pattern("*[bot]")
                && is_login_pattern("@me")
        );
        assert!(
            !is_login_pattern("a@me")
                && !is_login_pattern("bad name")
                && !is_login_pattern("[bot]")
        );
        let inc = vec!["acme/*".to_string()];
        let exc = vec!["acme/secret".to_string()];
        assert!(selected(&inc, &exc, |p| repo_matches(p, "acme/api", "me")));
        assert!(!selected(&inc, &exc, |p| repo_matches(
            p,
            "acme/secret",
            "me"
        )));
        assert!(!selected(&inc, &exc, |p| repo_matches(
            p,
            "other/api",
            "me"
        )));
        assert!(selected(&[], &[], |p| repo_matches(p, "any/thing", "me")));
    }

    #[test]
    fn ints_are_accepted_for_floats() {
        let c = parse("[review]\ntimeout_min = 30").unwrap();
        assert_eq!(c.review.timeout_min, 30.0);
    }

    #[test]
    fn always_rules_need_both_sides_when_both_are_given() {
        let r = AlwaysRule {
            repo: "acme/docs".into(),
            author: "alice".into(),
        };
        assert!(r.matches("acme/docs", "Alice", "me"));
        assert!(!r.matches("acme/api", "alice", "me"), "another repository");
        assert!(!r.matches("acme/docs", "bob", "me"), "another author");
        let any_repo = AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        };
        assert!(any_repo.matches("x/y", "alice", "me"));
        assert!(
            !AlwaysRule::default().matches("x/y", "alice", "me"),
            "an empty rule matches nothing"
        );
    }

    #[test]
    fn earlier_always_lists_become_rules() {
        let c = parse(
            "[approve]
always_authors = [\"alice\"]
always_repos = [\"acme/*\"]
",
        )
        .unwrap();
        assert_eq!(
            c.approve.always,
            vec![
                AlwaysRule {
                    repo: "".into(),
                    author: "alice".into()
                },
                AlwaysRule {
                    repo: "acme/*".into(),
                    author: "".into()
                },
            ]
        );
        let text = toml::to_string(&c).unwrap();
        assert!(
            !text.contains("always_authors") && text.contains("[[approve.always]]"),
            "{text}"
        );
        let bad = parse(
            "[[approve.always]]
repo = \"\"
author = \"\"
",
        )
        .unwrap()
        .validate();
        assert!(bad.is_err());
    }

    /// 0.1.x had Gemini CLI; its settings still load, a choice of it becomes Antigravity, and it is not written again.
    #[test]
    fn gemini_becomes_antigravity() {
        let c = parse(
            "[review]
engine = \"gemini\"
fallback = \"gemini\"
per_repo = [{ repo = \"acme/*\", engine = \"gemini\" }]

[review.gemini]
exe = \"gemini\"
allow_approve = true
",
        )
        .unwrap();
        assert_eq!(c.enabled_engines(), ["antigravity"]);
        assert_eq!(c.review.per_repo[0].engine, "antigravity");
        assert!(
            !c.review.antigravity.allow_approve,
            "the opt-in was for another program"
        );
        let out = toml::to_string(&c).unwrap();
        assert!(!out.contains("gemini") && out.contains("[review.antigravity]"));
        c.validate().unwrap();
    }

    /// "Default" and "fallback" became the list of engines switched on: the default joins it (it was always on), the
    /// fallback only when the list was not set, and neither is written again.
    #[test]
    fn the_default_and_fallback_join_the_engines_switched_on() {
        let c = parse(
            "[review]
engine = \"kimi\"
fallback = \"codex\"
",
        )
        .unwrap();
        assert_eq!(c.enabled_engines(), ["kimi", "codex"]);
        let c = parse(
            "[review]
engine = \"kimi\"
fallback = \"codex\"
engines = [\"claude\"]
",
        )
        .unwrap();
        assert_eq!(
            c.enabled_engines(),
            ["kimi", "claude"],
            "the fallback was off"
        );
        let out = dumps(&c);
        assert!(
            !out.contains("fallback") && !out.contains("engine ="),
            "{out}"
        );
        let back = parse(&out).unwrap();
        assert_eq!(back.enabled_engines(), ["kimi", "claude"]);
        // a list switched all off stays so (and does not validate)
        assert!(parse(
            "[review]
engines = []
"
        )
        .unwrap()
        .enabled_engines()
        .is_empty());
        assert_eq!(parse("").unwrap().enabled_engines(), ["claude"]);
    }

    #[test]
    fn an_engine_picked_for_one_review_goes_first_with_its_model() {
        let mut c = Config::default();
        c.review.engines = Some(vec!["claude".into(), "kimi".into()]);
        c.review.per_repo = vec![EngineRule {
            repo: "o/r".into(),
            engine: "kimi".into(),
        }];
        let p = crate::reviewer::registry::with_pick(&c, "codex", "gpt-x");
        let o = crate::reviewer::draw::engines_in_order(&p, "o/r", "me");
        assert_eq!(
            o,
            ["codex", "kimi", "claude"],
            "picked, then the rule's, then the rest"
        );
        assert_eq!(p.review.codex.model, "gpt-x");
        assert_eq!(
            crate::reviewer::registry::with_pick(&c, "kimi", "")
                .review
                .kimi
                .model,
            c.review.kimi.model
        );
        assert_eq!(
            crate::reviewer::registry::with_pick(&c, "kimi", "k3")
                .review
                .kimi
                .model,
            "k3"
        );
    }

    #[test]
    fn every_engine_switched_on_gets_its_turn() {
        let mut c = Config::default();
        c.review.engines = Some(vec!["claude".into(), "codex".into(), "kimi".into()]);
        let mut firsts = std::collections::HashSet::new();
        for _ in 0..300 {
            let o = crate::reviewer::draw::engines_in_order(&c, "o/r", "me");
            assert_eq!(o.len(), 3);
            firsts.insert(o[0].clone());
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        assert_eq!(firsts.len(), 3, "{firsts:?}");
    }

    #[test]
    fn extra_api_parameters_must_be_an_object_without_nods_own_fields() {
        let with = |p: &str| {
            let mut c = Config::default();
            c.review.api.params = p.into();
            c.validate()
        };
        assert!(with("").is_ok());
        assert!(with(r#"{"temperature": null, "top_p": 0.9}"#).is_ok());
        assert!(with("[1]").is_err());
        assert!(with("{temperature: 1}").is_err());
        let e = with(r#"{"messages": []}"#).unwrap_err().to_string();
        assert!(e.contains("review.api.params cannot set \"messages\""));
    }

    /// 0.1.x wrote `max_diff_kb`; such a file still loads, and the key is not written again.
    #[test]
    fn the_old_diff_size_setting_still_loads_and_is_dropped() {
        let c = parse(
            "[review.api]
max_diff_kb = 64
",
        )
        .unwrap();
        assert!(!toml::to_string(&c).unwrap().contains("max_diff_kb"));
    }

    /// Engines are switched on apart from being configured; a rule naming an engine that is off does not apply;
    /// extra API endpoints are engines of their own.
    #[test]
    fn engines_switched_on_and_extra_api_endpoints() {
        let mut c = Config::default();
        c.review.engines = Some(vec!["kimi".into(), "codex".into(), "api:ds".into()]);
        c.review.per_repo = vec![EngineRule {
            repo: "o/a".into(),
            engine: "api:ds".into(),
        }];
        c.review.apis = vec![ApiEngine {
            id: "ds".into(),
            name: "DeepSeek".into(),
            model: "deepseek-chat".into(),
            ..Default::default()
        }];
        assert_eq!(c.api_for("api:ds").unwrap().model, "deepseek-chat");
        assert!(c.api_for("api:nope").is_none() && c.api_for("api").is_some());
        // the repository's own engine first, then the others
        let o = crate::reviewer::draw::engines_in_order(&c, "o/a", "me");
        assert_eq!(o[0], "api:ds");
        let mut rest = o[1..].to_vec();
        rest.sort();
        assert_eq!(rest, ["codex", "kimi"]);
        assert!(c.clone().validate().is_ok());

        c.review.engines = Some(vec!["kimi".into()]);
        assert_eq!(
            crate::reviewer::draw::engines_in_order(&c, "o/a", "me"),
            ["kimi"],
            "the rule's engine is off"
        );
        c.review.engines = Some(vec![]);
        assert!(c
            .clone()
            .validate()
            .unwrap_err()
            .to_string()
            .contains("at least one"));
        c.review.engines = Some(vec!["kimi".into()]);

        c.review.apis.push(ApiEngine {
            id: "ds".into(),
            ..Default::default()
        });
        assert!(c
            .clone()
            .validate()
            .unwrap_err()
            .to_string()
            .contains("must be unique"));
        c.review.apis.pop();
        c.review.engines = Some(vec!["api:gone".into()]);
        assert!(c.validate().is_err());

        // written back: the extra endpoint keeps its id and name, the main one stays as it was
        let mut c = Config::default();
        c.review.apis = vec![ApiEngine {
            id: "ds".into(),
            name: "DeepSeek".into(),
            ..Default::default()
        }];
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("[[review.apis]]") && text.contains("name = \"DeepSeek\""));
        assert!(!text.contains("engines ="));
        assert_eq!(
            toml::from_str::<Config>(&text).unwrap().review.apis[0].id,
            "ds"
        );
    }

    #[test]
    fn validates_feishu_domain_and_gitea_gitee_urls() {
        let mut c = Config::default();
        c.notify.channel = "feishu".into();
        c.notify.feishu.app_id = "cli_a".into();
        c.notify.feishu.app_secret = "sec".into();
        c.notify.feishu.recipient = "open_id:ou_1".into();
        for ok in ["", "https://open.feishu.cn", "https://open.larksuite.com"] {
            c.notify.feishu.domain = ok.into();
            assert!(c.clone().validate().is_ok(), "{ok:?}");
        }
        for bad in [
            "ftp://open.feishu.cn",
            "https://user:pw@open.feishu.cn",
            "https://open.feishu.cn?x=1",
            "https://open.feishu.cn#frag",
        ] {
            c.notify.feishu.domain = bad.into();
            assert!(c.clone().validate().is_err(), "{bad:?}");
        }

        let base = Config::default();
        for (kind, ok_url, bad_urls) in [
            (
                "gitea",
                "https://gitea.example.com",
                vec![
                    "",
                    "https://user:pw@gitea.example.com",
                    "https://gitea.example.com?a=1",
                    "https://gitea.example.com#x",
                    "https://gitea.example.com/api/v1",
                    "https://gitea.example.com/api/v1/",
                ],
            ),
            (
                "gitee",
                "https://gitee.com",
                vec![
                    "https://user:pw@gitee.com",
                    "https://gitee.com?a=1",
                    "https://gitee.com#x",
                    "https://gitee.com/api/v5",
                ],
            ),
        ] {
            let acc = |url: &str| ForgeAccount {
                id: "acc".into(),
                kind: kind.into(),
                url: url.into(),
                enabled: true,
                ..Default::default()
            };
            assert!(
                base.validate_account(&acc(ok_url)).is_ok(),
                "{kind} {ok_url}"
            );
            for bad in bad_urls {
                assert!(base.validate_account(&acc(bad)).is_err(), "{kind} {bad:?}");
            }
        }
    }

    #[test]
    fn review_profiles_roundtrip_resolve_and_validate() {
        let legacy = parse("[review]\ntimeout_min = 12")
            .unwrap()
            .validate()
            .unwrap();
        assert!(!legacy.has_profiles());
        assert!(!dumps(&legacy).contains("review_profiles"));
        assert!(!dumps(&legacy).contains("default_profile"));

        let text = r#"
default_profile = "daily"

[review]
engines = ["claude", "codex", "api"]
timeout_min = 20
[review.api]
base_url = "https://example.com/v1"
model = "lead-m"

[[review_profiles]]
id = "daily"
name = "Daily"
mode = "single"
followup = "same_targeted"
callers = "off"

[[review_profiles]]
id = "core"
name = "Core Strict"
repos = ["acme/*", "group/sub/repo"]
mode = "multi"
followup = "dual_full"
callers = "required"
engine = "codex"
timeout_min = 45
max_requests = 30
max_children = 4
parallel_per_pr = 2
approve_mode = "never"
[review_profiles.preferred_models]
lead = { engine = "api", model = "lead-m" }
"#;
        let cfg = parse(text).unwrap().validate().unwrap();
        assert!(cfg.has_profiles());
        assert_eq!(
            parse(&dumps(&cfg)).unwrap().review_profiles,
            cfg.review_profiles
        );

        // Matched repo uses `core`
        let core = cfg.for_repo("acme/api", "me");
        assert_eq!(core.active_profile, "core");
        assert!(!core.has_profiles());
        assert_eq!(core.review.orchestration.mode, ReviewMode::Multi);
        assert_eq!(core.review.followup(), Followup::DualFull);
        assert_eq!(core.review.orchestration.callers, Callers::Required);
        assert_eq!(core.review.timeout_min, 45.0);
        assert_eq!(core.review.max_requests, 30);
        assert_eq!(core.review.orchestration.max_children, 4);
        assert_eq!(core.review.orchestration.parallel_per_pr, 2);
        assert_eq!(core.approve.mode, "never");
        assert_eq!(core.review.per_repo[0].engine, "codex");
        assert_eq!(
            core.review.orchestration.preferred_models["lead"].model,
            "lead-m"
        );
        // Idempotent when called again on resolved config
        assert_eq!(core.for_repo("acme/api", "me").active_profile, "core");
        assert_eq!(core.for_repo("other/repo", "me").approve.mode, "never");

        // Multi-segment GitLab subgroup repo matches
        assert_eq!(cfg.for_repo("group/sub/repo", "me").active_profile, "core");

        // Unmatched repo falls back to default_profile (`daily`)
        let daily = cfg.for_repo("other/repo", "me");
        assert_eq!(daily.active_profile, "daily");
        assert_eq!(daily.review.orchestration.mode, ReviewMode::Single);
        assert_eq!(daily.review.timeout_min, 20.0);
        assert_eq!(daily.approve.mode, "auto");

        // Validation catches bad ids, duplicates, missing default, bad repos, dual_full room, parallel > max_children
        for bad in [
            "default_profile = \"missing\"\n[[review_profiles]]\nid = \"a\"\nname = \"A\"",
            "[[review_profiles]]\nid = \"bad id\"\nname = \"A\"",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\n[[review_profiles]]\nid = \"a\"\nname = \"B\"",
            "[[review_profiles]]\nid = \"a\"\nname = \"\"",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\nrepos = [\"invalid\"]",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\napprove_mode = \"yolo\"",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\nfollowup = \"dual_full\"\nmax_children = 1\nparallel_per_pr = 1",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\nmax_children = 2\nparallel_per_pr = 4",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\ntimeout_min = -1",
            "[[review_profiles]]\nid = \"a\"\nname = \"A\"\nengine = \"nonexistent\"",
        ] {
            assert!(parse(bad).and_then(Config::validate).is_err(), "expected error for:\n{bad}");
        }
    }

    #[test]
    fn upgrade_rewrites_legacy_gemini_engine_in_review_profiles() {
        let mut cfg =
            parse("[[review_profiles]]\nid = \"p\"\nname = \"P\"\nengine = \"gemini\"").unwrap();
        cfg.upgrade();
        assert_eq!(cfg.review_profiles[0].engine, "antigravity");
    }
}
