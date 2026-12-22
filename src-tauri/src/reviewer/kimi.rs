//! Kimi Code CLI (`kimi -p`) with an agent definition that leaves it only Read, Grep and Glob: Kimi Code does not show
//! the other tools to the model and refuses them again before they run (`tools` in the agent file). Print mode cannot
//! be combined with `--plan`, so the tool list is what keeps it read-only.
//!
//! `kimi` takes its prompt only on the command line, too short for a PR's text on Windows: the prompt goes into a
//! file of the context directory, which `--add-dir` makes readable, and the model is asked to read it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use super::registry::Builtin;
use super::{json_only, prompt_in_file, safe_env, verdict_from_text, Engine};
use crate::config::Config;
use crate::forge::Pr;
use crate::plugins::form::{b, f, p, Plugin, L};
use crate::review::{build_prompt, Verdict};
use crate::util::{run_raw, which, RunOpts};

pub struct Kimi;

/// Kimi Code in the engine registry.
pub static ENTRY: Builtin = Builtin {
    id: "kimi",
    name: "Kimi Code",
    make: || Box::new(Kimi),
    model: |r| &r.kimi.model,
    model_mut: |r| &mut r.kimi.model,
    signin_fix: super::registry::GENERIC_FIX,
    models: |cfg| {
        super::models::kimi_list(&super::models::run(
            &cfg.review.kimi.exe,
            &["provider", "list", "--json"],
        )?)
    },
    plugin,
};

/// Its entry on the Plugins page.
fn plugin(l: &L) -> Plugin {
    p(
        "kimi",
        "engine",
        "Kimi Code",
        l.t(
            "用你自己的 Kimi Code 账号。",
            "Moonshot's Kimi Code CLI on your own account.",
        ),
        "kimi",
        vec![
            f("review.kimi.exe", l.t("程序路径", "Program"), "text")
                .ph("kimi")
                .opt(),
            f("review.kimi.model", l.t("模型", "Model"), "text")
                .ph(&l.t("默认", "Default"))
                .help(l.t(
                    "填 Kimi Code 配置里的模型别名。",
                    "An alias from Kimi Code's config.",
                ))
                .opt(),
        ],
        vec![
            b("good", l.t("读整个仓库", "Reads the whole repository")),
            b("good", l.t("只读，不能执行命令", "Read-only, no commands")),
        ],
        "https://moonshotai.github.io/kimi-code/",
    )
}

/// The agent definition: Kimi Code's own system prompt, and only the three read-only tools.
pub const AGENT: &str = "---
name: nod-reviewer
description: Nod's read-only code reviewer
tools: [Read, Grep, Glob]
disallowedTools: [Bash, Write, Edit, Agent, AgentSwarm]
subagents: []
---
${base_prompt}
";

pub fn tools(lang: &str) -> &'static str {
    if lang == "en" {
        "You only have three read-only tools — Read, Grep and Glob — and cannot run commands."
    } else {
        "你只有 Read、Grep、Glob 三个只读工具，不能执行命令。"
    }
}

/// The command line; `ask` is the short request that points at the prompt file.
pub fn args(cfg: &Config, exe: &str, ctx: &Path, agent: &Path, ask: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        exe.into(),
        "--prompt".into(),
        ask.into(),
        "--agent-file".into(),
        agent.to_string_lossy().into(),
        "--output-format".into(),
        "stream-json".into(),
        "--add-dir".into(),
        ctx.to_string_lossy().into(),
    ];
    if !cfg.review.kimi.model.is_empty() {
        a.push("--model".into());
        a.push(cfg.review.kimi.model.clone());
    }
    a
}

/// The last thing Kimi Code said: the last assistant message of `--output-format stream-json` with text and no tool
/// calls.
pub fn final_text(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["role"] == "assistant" && v["tool_calls"].is_null())
        .filter_map(|v| v["content"].as_str().map(str::to_string))
        .find(|t| !t.trim().is_empty())
}

/// Kimi Code's own error line ("error: failed to run prompt: No model configured …"), without colour codes.
pub fn error_line(stderr: &str) -> String {
    let plain = regex_lite::Regex::new(r"\x1b\[[0-9;]*m")
        .unwrap()
        .replace_all(stderr, "");
    plain
        .lines()
        .map(str::trim)
        .rfind(|l| l.to_lowercase().starts_with("error"))
        .map(|l| crate::util::truncate(l, 300))
        .unwrap_or_else(|| crate::util::cli_error(&plain, 300))
}

/// The folder of the session this run left under `home` (`~/.kimi-code`): the one the output names, or else the newest
/// one for this checkout; one last written before this run began is an earlier run's and says nothing about this one.
fn session_dir(
    home: &Path,
    wt: &Path,
    stdout: &str,
    started: std::time::SystemTime,
) -> Option<PathBuf> {
    let named = stdout.lines().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        v["session_id"].as_str().map(str::to_string)
    });
    let index = std::fs::read_to_string(home.join("session_index.jsonl")).ok()?;
    let norm = |p: &str| p.replace('\\', "/").trim_end_matches('/').to_lowercase();
    let here = norm(&wt.to_string_lossy());
    // the newest entry is the last line
    let dir = index
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| match &named {
            Some(id) => v["sessionId"].as_str() == Some(id),
            None => v["workDir"].as_str().is_some_and(|w| norm(w) == here),
        })
        .find_map(|v| v["sessionDir"].as_str().map(PathBuf::from))?;
    let wire = dir.join("agents").join("main").join("wire.jsonl");
    if std::fs::metadata(&wire).and_then(|m| m.modified()).ok()? < started - Duration::from_secs(2)
    {
        return None;
    }
    Some(dir)
}

/// Why a run failed, from its session (see `session_dir`): in print mode Kimi Code only says "Prompt turn ended with
/// reason: failed", and the reason (the provider's "all accounts busy", HTTP 503, say) is in the session's event log.
fn session_error(
    home: &Path,
    wt: &Path,
    stdout: &str,
    started: std::time::SystemTime,
) -> Option<String> {
    let wire = session_dir(home, wt, stdout, started)?
        .join("agents")
        .join("main")
        .join("wire.jsonl");
    let ended = std::fs::read_to_string(&wire)
        .ok()?
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "turn.ended")?;
    let e = &ended["error"];
    let message = e["message"].as_str().filter(|m| !m.trim().is_empty())?;
    Some(
        match e["details"]["statusCode"].as_u64() {
            Some(code) => format!("provider error: {message} (HTTP {code})"),
            None => format!("provider error: {message}"),
        }
        .chars()
        .take(300)
        .collect(),
    )
}

/// The tokens a run used, from its session (see `session_dir`): one `usage.record` per model request, in the event
/// log of every agent of the session. (input, of it from the cache, output); none = no record of it.
fn session_usage(
    home: &Path,
    wt: &Path,
    stdout: &str,
    started: std::time::SystemTime,
) -> Option<(u64, u64, u64)> {
    let agents = std::fs::read_dir(session_dir(home, wt, stdout, started)?.join("agents")).ok()?;
    let (mut input, mut cached, mut output, mut any) = (0, 0, 0, false);
    for a in agents.flatten() {
        let Ok(text) = std::fs::read_to_string(a.path().join("wire.jsonl")) else {
            continue;
        };
        for v in text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["type"] == "usage.record")
        {
            let u = &v["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            input += n("inputOther") + n("inputCacheRead") + n("inputCacheCreation");
            cached += n("inputCacheRead");
            output += n("output");
            any = true;
        }
    }
    (any && input > 0).then_some((input, cached, output))
}

pub(super) fn agent_file(ctx: &Path) -> Result<PathBuf> {
    let p = ctx.join("nod-reviewer.md");
    std::fs::write(&p, AGENT)?;
    Ok(p)
}

pub(super) fn env() -> std::collections::HashMap<String, String> {
    let mut env = safe_env(&["KIMI_MODEL_API_KEY"]);
    // no trust prompt for the checkout, and no waiting on background tasks once the answer is in
    env.insert("KIMI_CODE_TRUST_WORKSPACE".into(), "1".into());
    env.insert(
        "KIMI_CODE_BACKGROUND_PRINT_BACKGROUND_MODE".into(),
        "exit".into(),
    );
    env
}

impl Engine for Kimi {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict> {
        let exe = which(&cfg.review.kimi.exe)
            .ok_or_else(|| anyhow!("Kimi Code ({:?}) not found on PATH", cfg.review.kimi.exe))?;
        let exe = exe.to_string_lossy().to_string();
        let input = super::coverage::FileReview::prepare_for(ctx, cfg)?;
        let prompt = format!(
            "{}\n\n{}",
            build_prompt(cfg, pr, ctx, discussion, platform, tools(&cfg.language)),
            json_only(&cfg.language)
        );
        let ask = prompt_in_file(ctx, &prompt)?;
        let agent = agent_file(ctx)?;
        let a = args(cfg, &exe, ctx, &agent, &ask);
        let argv: Vec<&str> = a.iter().map(String::as_str).collect();
        let env = env();
        let start = Instant::now();
        let started = std::time::SystemTime::now();
        let key = pr.tracking_key();
        let o = run_raw(
            &argv,
            RunOpts {
                cwd: Some(wt),
                stdin: None,
                timeout: cfg
                    .reserve_request(Duration::from_secs_f64(cfg.review.timeout_min * 60.0))?,
                env: Some(&env),
                track: Some(&key),
            },
        )?;
        if o.timed_out {
            bail!(
                "Kimi Code did not finish within {} minutes",
                cfg.review.timeout_min
            );
        }
        let home = crate::paths::home_dir().join(".kimi-code");
        if o.status != Some(0) {
            match session_error(&home, wt, &o.stdout, started) {
                Some(why) => bail!(
                    "Kimi Code exited {:?}: {} · {why}",
                    o.status,
                    error_line(&o.stderr)
                ),
                None => bail!("Kimi Code exited {:?}: {}", o.status, error_line(&o.stderr)),
            }
        }
        let text = final_text(&o.stdout).ok_or_else(|| {
            anyhow!(
                "Kimi Code gave no answer: {}",
                error_line(&format!("{}\n{}", o.stdout, o.stderr))
            )
        })?;
        let mut v = verdict_from_text(&text)?;
        v.meta.duration_s = start.elapsed().as_secs();
        v.meta.model = cfg.review.kimi.model.clone();
        v.meta.engine = "kimi".into();
        if let Some((input, cached, output)) = session_usage(&home, wt, &o.stdout, started) {
            v.meta.input_tokens = Some(input);
            v.meta.cached_tokens = Some(cached);
            v.meta.output_tokens = Some(output);
        }
        input.verify_for(cfg, &mut v)?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a failed run left behind (shape of Kimi Code 0.x): the reason is read back, and a session from an
    /// earlier run of the same checkout is not taken for this one.
    #[test]
    fn a_failed_run_says_why_from_its_session() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join(".kimi-code");
        let wt = d.path().join("work").join("acme__app-7");
        let dir = home.join("sessions").join("wd_app").join("session_1");
        std::fs::create_dir_all(dir.join("agents/main")).unwrap();
        std::fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({"sessionId": "session_1", "sessionDir": dir.to_string_lossy(),
                    "workDir": wt.to_string_lossy().replace('/', "\\")})
            ),
        )
        .unwrap();
        let before = std::time::SystemTime::now() - Duration::from_secs(1);
        std::fs::write(
            dir.join("agents/main/wire.jsonl"),
            concat!(
                r#"{"type":"step.begin"}"#, "\n",
                r#"{"type":"turn.ended","reason":"failed","error":{"code":"provider.api_error","message":"all accounts busy","details":{"statusCode":503},"retryable":true}}"#, "\n"
            ),
        )
        .unwrap();
        assert_eq!(
            session_error(&home, &wt, "", before).as_deref(),
            Some("provider error: all accounts busy (HTTP 503)")
        );
        // named in the output
        let out = r#"{"role":"meta","type":"session.resume_hint","session_id":"session_1"}"#;
        assert!(session_error(&home, Path::new("elsewhere"), out, before).is_some());
        // written before this run started: an earlier run's
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        assert_eq!(session_error(&home, &wt, "", later), None);
        // no session at all
        assert_eq!(session_error(&d.path().join("none"), &wt, "", before), None);
    }

    /// The tokens of a run add up the usage record of every model request in its session.
    #[test]
    fn a_run_counts_its_tokens_from_its_session() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join(".kimi-code");
        let wt = d.path().join("work").join("acme__app-7");
        let dir = home.join("sessions").join("wd_app").join("session_1");
        std::fs::create_dir_all(dir.join("agents/main")).unwrap();
        std::fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({"sessionId": "session_1", "sessionDir": dir.to_string_lossy(),
                    "workDir": wt.to_string_lossy()})
            ),
        )
        .unwrap();
        let before = std::time::SystemTime::now() - Duration::from_secs(1);
        std::fs::write(
            dir.join("agents/main/wire.jsonl"),
            concat!(
                r#"{"type":"usage.record","usage":{"inputOther":16588,"output":293,"inputCacheRead":768,"inputCacheCreation":0},"usageScope":"turn"}"#, "\n",
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","usage":{"inputOther":16588,"output":293,"inputCacheRead":768}}}"#, "\n",
                r#"{"type":"usage.record","usage":{"inputOther":321,"output":107,"inputCacheRead":17356,"inputCacheCreation":0},"usageScope":"turn"}"#, "\n",
            ),
        )
        .unwrap();
        assert_eq!(
            session_usage(&home, &wt, "", before),
            Some((16588 + 768 + 321 + 17356, 768 + 17356, 400))
        );
        // an earlier run's session says nothing about this one
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        assert_eq!(session_usage(&home, &wt, "", later), None);
    }

    #[test]
    fn only_read_only_tools() {
        assert!(AGENT.contains("tools: [Read, Grep, Glob]\n"));
        assert!(AGENT.contains("subagents: []"));
        let a = args(
            &Config::default(),
            "kimi",
            Path::new("/c"),
            Path::new("/c/nod-reviewer.md"),
            "read it",
        )
        .join(" ");
        assert!(a.starts_with("kimi --prompt read it --agent-file /c/nod-reviewer.md"));
        assert!(a.contains("--add-dir /c") && a.contains("stream-json"));
        assert!(!a.contains("yolo") && !a.contains("--auto"));
    }

    /// Shapes taken from Kimi Code 2.8.0.
    #[test]
    fn its_answer_and_its_errors() {
        let out = r#"{"role":"meta","type":"system.version","version":"2.8.0"}
{"role":"assistant","tool_calls":[{"type":"function","id":"c1","function":{"name":"Read","arguments":"{\"path\":\"a.txt\"}"}}]}
{"role":"tool","tool_call_id":"c1","content":"1\tsecret"}
{"role":"assistant","content":"{\"summary\":\"ok\"}"}
{"role":"meta","type":"session.resume_hint","session_id":"s","content":"To resume this session: kimi -r s"}
"#;
        assert_eq!(final_text(out).unwrap(), r#"{"summary":"ok"}"#);
        assert!(final_text("{\"role\":\"meta\"}\n").is_none());
        let err = "\x1b[38;2;232;84;84merror: failed to run prompt: No model configured. Run `kimi` and use /login to sign in, then retry; or set default_model in config.toml.\x1b[39m\nSee log: C:\\x\\kimi-code.log\n";
        let e = error_line(err);
        assert!(
            e.starts_with("error: failed to run prompt: No model configured"),
            "{e}"
        );
        assert_eq!(
            crate::reviewer::classify(&e, 0.0),
            crate::reviewer::Trouble::Unavailable
        );
    }
}
