//! OpenAI Codex CLI: `codex exec --sandbox read-only` — the model may read files and run read-only commands; the
//! operating-system sandbox blocks writes and network access. The verdict is constrained by `--output-schema`.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

use super::registry::Builtin;
use super::{json_only, safe_env, verdict_from_text, Engine};
use crate::config::Config;
use crate::forge::Pr;
use crate::plugins::form::{b, f, p, Plugin, L};
use crate::review::{build_prompt, Verdict, SCHEMA};
use crate::util::{run_raw, which, RunOpts};

pub struct Codex;

/// OpenAI Codex in the engine registry.
pub static ENTRY: Builtin = Builtin {
    id: "codex",
    name: "OpenAI Codex",
    make: || Box::new(Codex),
    model: |r| &r.codex.model,
    model_mut: |r| &mut r.codex.model,
    signin_fix: (
        "在终端运行 codex login 重新登录",
        "run codex login in a terminal",
    ),
    models: |cfg| {
        super::models::codex_list(&super::models::run(
            &cfg.review.codex.exe,
            &["debug", "models"],
        )?)
    },
    plugin,
};

/// Its entry on the Plugins page.
fn plugin(l: &L) -> Plugin {
    p(
        "codex",
        "engine",
        "OpenAI Codex",
        l.t(
            "用你自己的 OpenAI 账号，在系统只读沙箱里运行。",
            "OpenAI's Codex CLI on your own account, in its read-only OS sandbox.",
        ),
        "openai",
        vec![
            f("review.codex.exe", l.t("程序路径", "Program"), "text")
                .ph("codex")
                .opt(),
            f("review.codex.model", l.t("模型", "Model"), "text")
                .ph(&l.t("默认", "Default"))
                .opt(),
        ],
        vec![
            b("good", l.t("读整个仓库", "Reads the whole repository")),
            b(
                "good",
                l.t("只读沙箱，不能联网", "Read-only sandbox, no network"),
            ),
        ],
        "https://developers.openai.com/codex/cli",
    )
}

pub fn tools(lang: &str) -> &'static str {
    if lang == "en" {
        "You run in a read-only sandbox: you can read files and run commands that only read, but cannot change files or reach the network."
    } else {
        "你运行在只读沙箱里：可以读文件、运行只读的命令，但不能修改文件，也不能联网。"
    }
}

/// The command line (without the prompt, which goes to stdin).
pub fn args(cfg: &Config, exe: &str, wt: &Path, schema: Option<&Path>, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec![
        exe.into(),
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
        "--ephemeral".into(),
        "--color".into(),
        "never".into(),
        "--cd".into(),
        wt.to_string_lossy().into(),
        "--output-last-message".into(),
        out.to_string_lossy().into(),
    ];
    if let Some(schema) = schema {
        a.push("--output-schema".into());
        a.push(schema.to_string_lossy().into());
    }
    if !cfg.review.codex.model.is_empty() {
        a.push("--model".into());
        a.push(cfg.review.codex.model.clone());
    }
    a.push("-".into());
    a
}

pub(super) fn env() -> std::collections::HashMap<String, String> {
    safe_env(&[
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "CODEX_HOME",
        "OPENAI_BASE_URL",
    ])
}

impl Engine for Codex {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict> {
        let exe = which(&cfg.review.codex.exe)
            .ok_or_else(|| anyhow!("Codex CLI ({:?}) not found on PATH", cfg.review.codex.exe))?;
        let exe = exe.to_string_lossy().to_string();
        // schema and answer live next to the context files, outside the checkout
        let schema = ctx.join("verdict.schema.json");
        let out = ctx.join("verdict.json");
        fs::write(&schema, SCHEMA)?;
        let _ = fs::remove_file(&out);
        let input = super::coverage::FileReview::prepare_for(ctx, cfg)?;
        let prompt = format!(
            "{}\n\n{}",
            build_prompt(cfg, pr, ctx, discussion, platform, tools(&cfg.language)),
            json_only(&cfg.language)
        );
        let a = args(cfg, &exe, wt, Some(&schema), &out);
        let argv: Vec<&str> = a.iter().map(String::as_str).collect();
        let env = env();
        let start = Instant::now();
        let key = pr.tracking_key();
        let o = run_raw(
            &argv,
            RunOpts {
                cwd: Some(wt),
                stdin: Some(&prompt),
                timeout: cfg
                    .reserve_request(Duration::from_secs_f64(cfg.review.timeout_min * 60.0))?,
                env: Some(&env),
                track: Some(&key),
            },
        )?;
        if o.timed_out {
            bail!(
                "Codex did not finish within {} minutes",
                cfg.review.timeout_min
            );
        }
        let text = fs::read_to_string(&out).unwrap_or_default();
        if text.trim().is_empty() {
            bail!(
                "Codex exited {:?} without a verdict: {}",
                o.status,
                crate::util::cli_error(
                    &format!(
                        "{}
{}",
                        o.stderr, o.stdout
                    ),
                    300
                )
            );
        }
        let mut v = verdict_from_text(&text)?;
        v.meta.duration_s = start.elapsed().as_secs();
        v.meta.model = cfg.review.codex.model.clone();
        v.meta.engine = "codex".into();
        input.verify_for(cfg, &mut v)?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_read_only_with_the_schema() {
        let mut cfg = Config::default();
        cfg.review.codex.model = "gpt-5".into();
        let a = args(
            &cfg,
            "codex",
            Path::new("/w"),
            Some(Path::new("/c/s.json")),
            Path::new("/c/o.json"),
        );
        let s = a.join(" ");
        assert!(s.contains("exec --sandbox read-only"));
        assert!(
            s.contains("--output-schema /c/s.json")
                && s.contains("--output-last-message /c/o.json")
        );
        assert!(s.ends_with("--model gpt-5 -"));
        assert!(
            !s.contains("danger") && !s.contains("workspace-write") && !s.contains("--add-dir")
        );
    }
}
