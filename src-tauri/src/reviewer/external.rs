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
            Duration::from_secs_f64(cfg.review.timeout_min * 60.0),
        )?;
        let verdict = r.get("verdict").cloned().unwrap_or(r);
        let mut v = crate::review::validate_verdict(&verdict)?;
        v.meta.engine = format!("ext:{}", self.host.manifest.name);
        v.meta.no_approve = caps.isolation != "strong";
        Ok(v)
    }
}
