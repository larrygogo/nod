//! Claude Code: `claude -p --restricted` with only Read/Grep/Glob, hooks and MCP servers off, credentials removed
//! from its environment.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::registry::Builtin;
use super::Engine;
use crate::config::Config;
use crate::forge::Pr;
use crate::plugins::form::{b, f, p, Plugin, L};
use crate::review::{
    build_prompt, expand_path, validate_verdict, Meta, Verdict, REVIEW_TOOLS, SCHEMA,
};
use crate::util::{run_raw, which, RunOpts};

pub struct Claude;

/// Claude Code in the engine registry.
pub static ENTRY: Builtin = Builtin {
    id: "claude",
    name: "Claude Code",
    make: || Box::new(Claude),
    model: |r| &r.model,
    model_mut: |r| &mut r.model,
    signin_fix: ("在终端运行 claude，输入 /login 重新登录（想长期不过期可改用 claude setup-token）", "run claude in a terminal and type /login (claude setup-token gives a sign-in that lasts a year)"),
    models: |_| super::models::provider_catalog(&super::models::get_catalog()?, "anthropic"),
    plugin,
};

/// Its entry on the Plugins page.
fn plugin(l: &L) -> Plugin {
    p("claude", "engine", "Claude Code",
      l.t("用你自己的 Claude 订阅。", "Anthropic's Claude Code on your own subscription."),
      "claude",
      vec![
          f("review.claude", l.t("程序路径", "Program"), "text").ph("claude").opt(),
          f("review.claude_config_dir", l.t("Claude 配置目录", "Claude config directory"), "text")
              .ph(&l.t("留空：用终端里登录的账号", "Empty: the account you signed in with in a terminal"))
              .help(l.t(
                  "只在想让 Nod 用另一个 Claude 账号时填：那个账号的配置目录（通常是 ~/.claude），不是用户目录。",
                  "Only to use another Claude account: that account's config directory (normally ~/.claude), not your home folder.",
              )).opt(),
          f("review.model", l.t("模型", "Model"), "text").ph(&l.t("默认", "Default")).opt(),
      ],
      vec![b("good", l.t("读整个仓库", "Reads the whole repository")), b("good", l.t("只读，不能执行命令", "Read-only, no commands"))],
      "https://docs.claude.com/en/docs/claude-code/setup")
}

pub fn tools(lang: &str) -> &'static str {
    if lang == "en" {
        "You only have three read-only tools — Read, Grep and Glob — and cannot run commands."
    } else {
        "你只有 Read、Grep、Glob 三个只读工具，不能执行命令。"
    }
}

impl Engine for Claude {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict> {
        let input = super::coverage::FileReview::prepare_for(ctx, cfg)?;
        let prompt = build_prompt(cfg, pr, ctx, discussion, platform, tools(&cfg.language));
        let exe = which(&cfg.review.claude)
            .ok_or_else(|| anyhow!("Claude Code ({:?}) not found on PATH", cfg.review.claude))?;
        let exe = exe.to_string_lossy().to_string();
        let args = claude_args(cfg, &exe, ctx);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let env = claude_env(cfg);
        let start = Instant::now();
        let timeout =
            cfg.reserve_request(Duration::from_secs_f64(cfg.review.timeout_min * 60.0))?;
        let key = pr.tracking_key();
        let o = run_raw(
            &argv,
            RunOpts {
                cwd: Some(wt),
                stdin: Some(&prompt),
                timeout,
                env: Some(&env),
                track: Some(&key),
            },
        )?;
        if o.timed_out {
            bail!(
                "Claude did not finish within {} minutes",
                cfg.review.timeout_min
            );
        }
        let res: Value = serde_json::from_str(o.stdout.trim()).map_err(|_| {
            anyhow!(
                "Claude exited {:?}: {}",
                o.status,
                crate::util::truncate(o.stderr.trim(), 300)
            )
        })?;
        if res["is_error"].as_bool() == Some(true) {
            let why = error_text(&res);
            // what it printed besides, when the result says little (its own errors go to stderr)
            let said = o.stderr.trim();
            if !said.is_empty() && !res["errors"].as_array().is_some_and(|e| !e.is_empty()) {
                bail!(
                    "Claude returned an error: {why} · {}",
                    crate::util::truncate(said, 300)
                );
            }
            bail!("Claude returned an error: {why}");
        }
        let so = &res["structured_output"];
        if so.is_null() {
            bail!(
                "Claude gave no structured verdict: {}",
                crate::util::truncate(&res["result"].to_string(), 300)
            );
        }
        let mut v = validate_verdict(so)?;
        if let (Some(inputs), Some(models)) = (&cfg.inputs, res["modelUsage"].as_object()) {
            for model in models.keys() {
                inputs.reported(model);
            }
        }
        v.meta = Meta {
            duration_s: start.elapsed().as_secs(),
            cost_usd: res["total_cost_usd"].as_f64(),
            turns: res["num_turns"].as_u64(),
            model: res["modelUsage"]
                .as_object()
                .and_then(|m| m.keys().next().cloned())
                .unwrap_or_default(),
            engine: "claude".into(),
            ..Default::default()
        };
        apply_usage(&mut v.meta, &res["usage"]);
        input.verify_for(cfg, &mut v)?;
        Ok(v)
    }
}

fn apply_usage(meta: &mut Meta, u: &Value) {
    let input = u["input_tokens"].as_u64();
    let created = u["cache_creation_input_tokens"].as_u64();
    let read = u["cache_read_input_tokens"].as_u64();
    if input.is_some() || created.is_some() || read.is_some() {
        meta.input_tokens = Some(
            input
                .unwrap_or(0)
                .saturating_add(created.unwrap_or(0))
                .saturating_add(read.unwrap_or(0)),
        );
    }
    meta.cached_tokens = read;
    meta.output_tokens = u["output_tokens"].as_u64();
}

/// Why Claude Code gave up, from its `--output-format json` result. A failure with a message has it in `result` (kept
/// quoted, as the quota and sign-in checks read it); one that stopped on the way — too many turns, an error while
/// running — has no `result`, only `subtype` and `errors` (seen 2026-12: every such failure was recorded as `null`).
pub(super) fn error_text(res: &Value) -> String {
    if res["result"].as_str().is_some_and(|s| !s.trim().is_empty()) {
        return crate::util::truncate(&res["result"].to_string(), 500);
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = res["subtype"].as_str().filter(|s| !s.is_empty()) {
        parts.push(s.to_string());
    }
    let errors: Vec<&str> = res["errors"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !errors.is_empty() {
        parts.push(errors.join("; "));
    }
    if let Some(r) = res["terminal_reason"]
        .as_str()
        .filter(|r| !r.is_empty() && !parts.iter().any(|p| p.contains(r)))
    {
        parts.push(format!("stopped: {r}"));
    }
    if parts.is_empty() {
        return "no reason given".into();
    }
    if let Some(n) = res["num_turns"].as_u64() {
        parts.push(format!("after {n} turns"));
    }
    crate::util::truncate(&parts.join(" · "), 500)
}

pub fn claude_args(cfg: &Config, exe: &str, ctx: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        exe,
        "-p",
        "--restricted",
        "--strict-mcp-config",
        "--tools",
        REVIEW_TOOLS,
        "--permission-mode",
        "dontAsk",
        "--disable-slash-commands",
        "--add-dir",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(ctx.to_string_lossy().into());
    a.extend(
        [
            "--output-format",
            "json",
            "--json-schema",
            SCHEMA,
            "--no-session-persistence",
            "--settings",
        ]
        .map(String::from),
    );
    a.push(json!({"disableAllHooks": true}).to_string());
    if !cfg.review.model.is_empty() {
        a.push("--model".into());
        a.push(cfg.review.model.clone());
    }
    a
}

/// Claude Code's own sign-in, which it needs to run: an API key or an OAuth token from `claude setup-token`. Like the
/// other engines, Claude keeps its own login; it has no shell or network tool, so the review cannot read or send it.
pub const CLAUDE_LOGIN: [&str; 3] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];
/// Cloud credentials, kept only when Claude Code is set to run through that cloud (`CLAUDE_CODE_USE_BEDROCK` /
/// `CLAUDE_CODE_USE_VERTEX`); otherwise they are general credentials Claude does not need.
const BEDROCK_LOGIN: [&str; 4] = [
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
];
const VERTEX_LOGIN: [&str; 1] = ["GOOGLE_APPLICATION_CREDENTIALS"];

/// The environment Claude runs with: everything except variables that look like credentials, apart from its login.
pub fn claude_env(cfg: &Config) -> HashMap<String, String> {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty() && v != "0");
    let mut keep: Vec<&str> = CLAUDE_LOGIN.to_vec();
    if on("CLAUDE_CODE_USE_BEDROCK") {
        keep.extend(BEDROCK_LOGIN);
    }
    if on("CLAUDE_CODE_USE_VERTEX") {
        keep.extend(VERTEX_LOGIN);
    }
    let mut env = super::safe_env(&keep);
    if !cfg.review.claude_config_dir.is_empty() {
        env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            expand_path(&cfg.review.claude_config_dir),
        );
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Claude Code 2.1 printed when it ran out of turns (ids and usage left out): no `result` at all.
    const MAX_TURNS: &str = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"num_turns":2,
        "stop_reason":"tool_use","terminal_reason":"max_turns","errors":["Reached maximum number of turns (1)"]}"#;

    #[test]
    fn a_failure_without_a_message_still_says_why() {
        let res: Value = serde_json::from_str(MAX_TURNS).unwrap();
        assert_eq!(
            error_text(&res),
            "error_max_turns · Reached maximum number of turns (1) · after 2 turns"
        );
        let res = json!({"is_error": true, "subtype": "error_during_execution", "result": null});
        assert_eq!(error_text(&res), "error_during_execution");
        let res = json!({"is_error": true, "terminal_reason": "aborted", "errors": []});
        assert_eq!(error_text(&res), "stopped: aborted");
        assert_eq!(error_text(&json!({"is_error": true})), "no reason given");
        assert_eq!(
            error_text(&json!({"is_error": true, "result": "  "})),
            "no reason given"
        );
    }

    /// A message stays quoted as before: the quota and sign-in checks read it that way.
    #[test]
    fn a_failure_with_a_message_reads_as_before() {
        let res = json!({"is_error": true, "subtype": "success",
            "result": "You've hit your 5-hour limit · resets 4pm (Asia/Singapore)"});
        let text = format!("Claude returned an error: {}", error_text(&res));
        assert_eq!(
            text,
            "Claude returned an error: \"You've hit your 5-hour limit · resets 4pm (Asia/Singapore)\""
        );
        assert!(matches!(
            super::super::classify(&text, 1_000_000.0),
            super::super::Trouble::Quota { until: Some(_) }
        ));
    }

    #[test]
    fn usage_is_recorded_without_cache_read_tokens() {
        let mut meta = Meta::default();
        apply_usage(
            &mut meta,
            &json!({"input_tokens": 120, "output_tokens": 35}),
        );
        assert_eq!(meta.input_tokens, Some(120));
        assert_eq!(meta.cached_tokens, None);
        assert_eq!(meta.output_tokens, Some(35));

        let mut meta = Meta::default();
        apply_usage(
            &mut meta,
            &json!({"input_tokens": 10, "cache_creation_input_tokens": 40, "output_tokens": 5}),
        );
        assert_eq!(meta.input_tokens, Some(50));
        assert_eq!(meta.cached_tokens, None);
        assert_eq!(meta.output_tokens, Some(5));

        let mut meta = Meta::default();
        apply_usage(
            &mut meta,
            &json!({"input_tokens": 10, "cache_creation_input_tokens": 40, "cache_read_input_tokens": 500, "output_tokens": 25}),
        );
        assert_eq!(meta.input_tokens, Some(550));
        assert_eq!(meta.cached_tokens, Some(500));
        assert_eq!(meta.output_tokens, Some(25));

        let mut meta = Meta::default();
        apply_usage(&mut meta, &json!({"output_tokens": 9}));
        assert_eq!(meta.input_tokens, None);
        assert_eq!(meta.cached_tokens, None);
        assert_eq!(meta.output_tokens, Some(9));

        let mut meta = Meta::default();
        apply_usage(&mut meta, &json!({}));
        assert_eq!(meta.input_tokens, None);
        assert_eq!(meta.cached_tokens, None);
        assert_eq!(meta.output_tokens, None);
    }
}
