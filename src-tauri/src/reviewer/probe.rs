//! A manual model test has no PR, checkout, review tools, retries or fallback to another model.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use super::{antigravity, api, claude, codex, kimi, registry};
use crate::config::Config;
use crate::i18n::t;
use crate::util::{cli_error, run_raw, which, RunOpts};

pub(super) const PROMPT: &str = "Do not use tools. Reply with the single word: OK";
pub(super) const TIMEOUT: Duration = Duration::from_secs(90);

pub fn test_model(cfg: &Config, engine: &str, model: &str) -> Result<()> {
    // An empty CLI row means the CLI's own default, even when another row is the first in the draw.
    let cfg = registry::with_exact_model(cfg, engine, model);
    if let Some(a) = cfg.api_for(engine) {
        return api::probe(a, &cfg.language);
    }
    let r = &cfg.review;
    let command = match engine {
        "claude" => &r.claude,
        "codex" => &r.codex.exe,
        "antigravity" => &r.antigravity.exe,
        "kimi" => &r.kimi.exe,
        _ => bail!(t(&cfg.language, "probe.engine")),
    };
    let exe =
        which(command).ok_or_else(|| anyhow!("{} · {command}", t(&cfg.language, "probe.exe")))?;
    cli(&cfg, engine, &exe.to_string_lossy(), TIMEOUT, run_raw).map(|_| ())
}

/// The existing Claude sign-in check also reports the model name and has a longer timeout.
pub fn claude_login(exe: &str, cfg: &Config) -> Result<String> {
    Ok(cli(cfg, "claude", exe, Duration::from_secs(180), run_raw)?.unwrap_or_else(|| "?".into()))
}

fn cli(
    cfg: &Config,
    engine: &str,
    exe: &str,
    timeout: Duration,
    run: impl FnOnce(&[&str], RunOpts<'_>) -> Result<crate::util::Output>,
) -> Result<Option<String>> {
    let dir = tempfile::tempdir()?;
    let cwd = dir.path();
    let lang = &cfg.language;
    let call = |args: Vec<String>, env, stdin| {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(
            &argv,
            RunOpts {
                cwd: Some(cwd),
                stdin,
                timeout,
                env: Some(&env),
                track: None,
            },
        )?;
        if o.timed_out {
            bail!(t(lang, "probe.timeout"));
        }
        if o.status != Some(0) {
            let detail = match engine {
                "claude" => serde_json::from_str(&o.stdout)
                    .map(|res| claude::error_text(&res))
                    .unwrap_or_else(|_| cli_error(&o.stderr, 300)),
                "kimi" => kimi::error_line(&o.stderr),
                _ => cli_error(&o.stderr, 300),
            };
            if detail.is_empty() {
                bail!(t(lang, "probe.cli"));
            }
            bail!("{} · {detail}", t(lang, "probe.cli"));
        }
        Ok(o)
    };
    let mut reported = None;
    let reply = match engine {
        "claude" => {
            let mut args = vec![
                exe,
                "-p",
                "--restricted",
                "--tools",
                "",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--settings",
                "{\"disableAllHooks\":true}",
            ];
            if !cfg.review.model.is_empty() {
                args.extend(["--model", &cfg.review.model]);
            }
            let o = call(
                args.into_iter().map(String::from).collect(),
                claude::claude_env(cfg),
                Some(PROMPT),
            )?;
            let res: Value =
                serde_json::from_str(&o.stdout).map_err(|_| anyhow!(t(lang, "probe.cli")))?;
            if res["is_error"] == true {
                bail!(claude::error_text(&res));
            }
            reported = res["modelUsage"]
                .as_object()
                .and_then(|m| m.keys().next().cloned());
            res["result"].as_str().unwrap_or_default().to_string()
        }
        "codex" => {
            let out = cwd.join("reply.txt");
            call(
                codex::args(cfg, exe, cwd, None, &out),
                codex::env(),
                Some(PROMPT),
            )?;
            std::fs::read_to_string(out).unwrap_or_default()
        }
        "antigravity" => {
            let args = antigravity::args(cfg, exe, cwd, PROMPT, None);
            let o = call(args, antigravity::env(), None)?;
            antigravity::response(&o.stdout, &o.stderr, o.status)?.0
        }
        "kimi" => {
            let args = kimi::args(cfg, exe, cwd, &kimi::agent_file(cwd)?, PROMPT);
            let o = call(args, kimi::env(), None)?;
            kimi::final_text(&o.stdout).unwrap_or_default()
        }
        _ => bail!(t(lang, "probe.engine")),
    };
    if reply.trim().is_empty() {
        bail!(t(lang, "probe.empty"));
    }
    Ok(reported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ApiEngine;
    use crate::forge::http::fake;
    use serde_json::json;

    fn output(stdout: &str) -> crate::util::Output {
        crate::util::Output {
            status: Some(0),
            timed_out: false,
            stderr: String::new(),
            stdout: stdout.into(),
        }
    }

    #[test]
    fn cli_tests_use_only_the_row_and_a_short_prompt_in_a_scratch_directory() {
        for engine in ["claude", "codex", "antigravity", "kimi"] {
            let cfg = registry::with_exact_model(&Config::default(), engine, "candidate");
            let reported = cli(&cfg, engine, "fake", TIMEOUT, |args, opts| {
                let cwd = opts.cwd.unwrap();
                assert!(cwd.is_dir() && !cwd.join(".git").exists());
                assert!(opts.track.is_none() && opts.env.is_some());
                assert!(args.windows(2).any(|a| a == ["--model", "candidate"]));
                assert!(opts.stdin == Some(PROMPT) || args.contains(&PROMPT));
                assert!(!args.contains(&"--output-schema"));
                Ok(match engine {
                    "claude" => {
                        assert!(args.contains(&"--restricted"));
                        assert!(args.windows(2).any(|a| a == ["--tools", ""]));
                        output(r#"{"result":"OK","modelUsage":{"actual":{}}}"#)
                    }
                    "codex" => {
                        assert!(args.contains(&"read-only") && args.contains(&"--ephemeral"));
                        let i = args
                            .iter()
                            .position(|a| *a == "--output-last-message")
                            .unwrap();
                        assert_eq!(std::path::Path::new(args[i + 1]).parent(), Some(cwd));
                        std::fs::write(args[i + 1], "OK")?;
                        output("")
                    }
                    "antigravity" => {
                        assert!(args.windows(2).any(|a| a == ["--mode", "plan"]));
                        output(r#"{"status":"SUCCESS","response":"OK"}"#)
                    }
                    "kimi" => {
                        assert!(args.contains(&"--agent-file"));
                        output(r#"{"role":"assistant","content":"OK"}"#)
                    }
                    _ => unreachable!(),
                })
            })
            .unwrap();
            assert_eq!(
                reported.as_deref(),
                (engine == "claude").then_some("actual")
            );
        }
    }

    #[test]
    fn cli_success_requires_a_completed_run_and_a_nonempty_answer() {
        let mut cfg = Config::default();
        cfg.review.model = "usual".into();
        let cfg = registry::with_exact_model(&cfg, "claude", "");
        for o in [
            output("{}"),
            output(r#"{"is_error":true,"result":"denied"}"#),
            crate::util::Output {
                timed_out: true,
                ..output(r#"{"result":"OK"}"#)
            },
            crate::util::Output {
                status: Some(1),
                ..output(r#"{"result":"OK"}"#)
            },
        ] {
            assert!(cli(&cfg, "claude", "fake", TIMEOUT, |args, _| {
                assert!(!args.contains(&"--model"));
                Ok(o)
            })
            .is_err());
        }
    }

    #[test]
    fn tests_only_the_requested_model_at_the_selected_endpoint() {
        let f = fake::serve(vec![(
            "POST /extra/chat/completions",
            200,
            json!({"choices":[{"message":{"content":[{"text":"OK"}]}}]}).to_string(),
        )]);
        let mut c = Config::default();
        c.review.api.base_url = format!("{}/main", f.url);
        c.review.apis.push(ApiEngine {
            id: "other".into(),
            base_url: format!("{}/extra/", f.url),
            model: "usual".into(),
            key: "test-secret".into(),
            params: r#"{"top_p":0.8,"temperature":null}"#.into(),
            ..Default::default()
        });
        test_model(&c, "api:other", "candidate").unwrap();
        assert_eq!(c.review.apis[0].model, "usual");
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].auth, "Bearer test-secret");
        assert_eq!(
            serde_json::from_str::<Value>(&seen[0].body).unwrap(),
            json!({
                "model":"candidate","messages":[{"role":"user","content":PROMPT}],"top_p":0.8
            })
        );
    }

    #[test]
    fn uses_each_protocols_generation_route_and_reply_format() {
        for (protocol, route, reply) in [
            (
                "openai-responses",
                "POST /responses",
                json!({"output":[{"type":"message","content":[{"type":"output_text","text":"OK"}]}]}),
            ),
            (
                "anthropic",
                "POST /messages",
                json!({"content":[{"type":"text","text":"OK"}]}),
            ),
            (
                "google",
                "POST /models/candidate:generateContent",
                json!({"candidates":[{"content":{"parts":[{"text":"OK"}]}}]}),
            ),
        ] {
            let f = fake::serve(vec![(route, 200, reply.to_string())]);
            let mut c = Config::default();
            c.review.api.base_url = f.url;
            c.review.api.protocol = protocol.into();
            test_model(&c, "api", "candidate").unwrap();
            let seen = f.seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert!(seen[0].body.contains(PROMPT));
            assert!(!seen[0].body.contains("\"tools\""));
            if protocol != "google" {
                assert_eq!(
                    serde_json::from_str::<Value>(&seen[0].body).unwrap()["model"],
                    "candidate"
                );
            }
        }
    }

    #[test]
    fn rejects_empty_and_error_replies_without_retrying_or_echoing_keys() {
        let route = "POST /chat/completions";
        let f = fake::serve(vec![
            (
                route,
                200,
                json!({"choices":[{"message":{"content":"  "}}]}).to_string(),
            ),
            (
                route,
                200,
                json!({"error":{"message":"rejected test-secret"}}).to_string(),
            ),
            (route, 200, "not JSON".into()),
            (route, 401, "rejected test-secret".into()),
            (route, 503, "unavailable".into()),
        ]);
        let mut c = Config::default();
        c.review.api.base_url = f.url;
        c.review.api.key = "test-secret".into();
        for expected in [
            "probe.empty",
            "probe.rejected",
            "probe.invalid",
            "HTTP 401",
            "HTTP 503",
        ] {
            let err = test_model(&c, "api", "candidate").unwrap_err().to_string();
            assert!(err.contains(&t(&c.language, expected)), "{err}");
            assert!(!err.contains("test-secret"));
        }
        assert_eq!(f.seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn invalid_rows_never_contact_a_default_endpoint() {
        let f = fake::serve(vec![]);
        let mut c = Config::default();
        c.review.api.base_url = f.url;
        c.review.api.model = "usual".into();
        assert!(test_model(&c, "api", "  ").is_err());
        assert!(test_model(&c, "api:unknown", "candidate").is_err());
        assert!(test_model(&c, "ext:other", "candidate").is_err());
        c.review.api.params = r#"{"model":"override"}"#.into();
        assert!(test_model(&c, "api", "candidate").is_err());
        assert!(f.seen.lock().unwrap().is_empty());
    }
}
