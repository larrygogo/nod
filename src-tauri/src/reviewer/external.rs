//! A review engine provided by a third-party plugin (see `plugins::external`).

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

use super::Engine;
use crate::config::Config;
use crate::forge::external::pr_json;
use crate::forge::Pr;
use crate::plugins::external::Host;
use crate::review::{build_prompt, Verdict, SCHEMA};

pub struct ExternalEngine {
    host: Host,
}

impl ExternalEngine {
    pub fn new(cfg: &Config, name: &str) -> Result<Self> {
        Ok(ExternalEngine {
            host: crate::plugins::host(cfg, name, "engine")?,
        })
    }
}

impl Engine for ExternalEngine {
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        platform: &str,
    ) -> Result<Verdict> {
        let caps = &self.host.manifest.capabilities;
        let full = caps.repo_access != "diff";
        let tools = if full {
            crate::reviewer::codex::tools(&cfg.language)
        } else {
            crate::reviewer::api::tools(&cfg.language)
        };
        let input = super::coverage::FileReview::prepare_for(ctx, cfg)?;
        let prompt = format!(
            "{}\n\n{}",
            build_prompt(cfg, pr, ctx, discussion, platform, tools),
            crate::reviewer::json_only(&cfg.language)
        );
        let r = self.host.call_with(
            "review.run",
            json!({"pr": pr_json(pr), "checkout": if full { wt.to_string_lossy().to_string() } else { String::new() },
                   "context_dir": ctx, "prompt": prompt, "schema": serde_json::from_str::<Value>(SCHEMA)?,
                   "language": cfg.language, "platform": platform}),
            cfg.reserve_request(Duration::from_secs_f64(cfg.review.timeout_min * 60.0))?,
        )?;
        let mut v = plugin_verdict(&r, cfg.language == "en")?;
        v.meta.engine = format!("ext:{}", self.host.manifest.name);
        v.meta.no_approve = caps.isolation != "strong";
        input.verify_for(cfg, &mut v)?;
        Ok(v)
    }
}

/// A plugin using the old schema cannot attest to coverage. Keep this a
/// coverage error even when the field has the wrong JSON type.
fn plugin_verdict(response: &Value, en: bool) -> Result<Verdict> {
    let verdict = response.get("verdict").unwrap_or(response);
    if !verdict
        .get("coverage")
        .and_then(Value::as_array)
        .is_some_and(|values| !values.is_empty() && values.iter().all(Value::is_string))
    {
        let message = crate::i18n::t(if en { "en" } else { "zh-CN" }, "review.plugin_coverage");
        anyhow::bail!(super::CoverageFailure(message));
    }
    crate::review::validate_verdict(verdict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_plugin_output_explains_the_upgrade_and_cannot_bypass_coverage() {
        let mut v = serde_json::to_value(crate::review::tests::clean()).unwrap();
        for value in [
            None,
            Some(json!(null)),
            Some(json!(true)),
            Some(json!([])),
            Some(json!([12])),
        ] {
            if let Some(x) = value {
                v["coverage"] = x;
            }
            let err = plugin_verdict(&v, false).unwrap_err();
            assert!(err.is::<super::super::CoverageFailure>());
            assert!(
                err.to_string().contains("coverage")
                    && err.to_string().contains("review-input.patch")
            );
        }
        v["coverage"] = json!(["abc"]);
        assert_eq!(plugin_verdict(&v, true).unwrap().coverage, ["abc"]);
        assert_eq!(
            plugin_verdict(&json!({"verdict": v}), true)
                .unwrap()
                .coverage,
            ["abc"]
        );
    }
}
