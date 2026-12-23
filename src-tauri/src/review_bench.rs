//! Live driver for tests/review_bench/run.py, built only with the review-bench feature.
use std::{fs, path::PathBuf, sync::Arc, time::Instant};

use anyhow::{bail, ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::Config;
use crate::engine::{Engine, Store};
use crate::forge::{DiffLines, Forge, Pr, PrStatus, Remote};
use crate::notify::NoNotify;
use crate::reviewer::{api_tools, Router, Workspace};

#[derive(Deserialize)]
struct Snapshot {
    number: u64,
    head: String,
    title: String,
    body: String,
    diff: String,
    remote: String,
}

impl Forge for Snapshot {
    fn current_user(&self) -> Result<String> {
        Ok("review-bench".into())
    }
    fn fetch_pr(&self, repo: &str, number: u64) -> Result<Pr> {
        ensure!(number == self.number && repo == "larrygogo/nod");
        Ok(Pr {
            repo: repo.into(),
            number,
            title: self.title.clone(),
            body: self.body.clone(),
            head: self.head.clone(),
            base: "main".into(),
            base_sha: String::new(),
            author: "author".into(),
            url: format!("https://github.com/{repo}/pull/{number}"),
            state: "open".into(),
            draft: false,
            run_key: None,
        })
    }
    fn requested_prs(&self, _: bool) -> Result<Vec<(String, u64)>> {
        Ok(vec![])
    }
    fn ci_state(&self, _: &Pr) -> Result<String> {
        Ok("success".into())
    }
    fn pr_status(&self, _: &str, _: u64) -> Result<PrStatus> {
        Ok(PrStatus {
            state: "open".into(),
            ..Default::default()
        })
    }
    fn discussion(&self, _: &Pr) -> Result<String> {
        Ok(String::new())
    }
    fn diff_lines(&self, _: &Pr) -> Result<DiffLines> {
        Ok(api_tools::split_diff(&self.diff)
            .into_iter()
            .map(|file| (file.path, crate::forge::commentable_lines(&file.text)))
            .collect())
    }
    fn post_review(&self, _: &Pr, _: &Value) -> Result<(String, u64)> {
        bail!("publishing disabled")
    }
    fn list_reviews(&self, _: &Pr) -> Result<Vec<(u64, String)>> {
        Ok(vec![])
    }
    fn dismiss_review(&self, _: &Pr, _: u64, _: &str) -> Result<()> {
        bail!("dismissal disabled")
    }
    fn remote(&self, _: &str) -> Result<Remote> {
        ensure!(std::path::Path::new(&self.remote).is_dir());
        Ok(Remote::Git {
            url: self.remote.clone(),
            header: None,
        })
    }
}

pub fn review_snapshot() -> Result<()> {
    let dir = PathBuf::from(std::env::var("NOD_BENCH_DIR")?);
    ensure!(dir.is_absolute());
    let snapshot: Snapshot = serde_json::from_slice(&fs::read(dir.join("input.json"))?)?;
    let forge = Arc::new(snapshot);
    let pr = forge.fetch_pr("larrygogo/nod", forge.number)?;
    let mut cfg = Config::default();
    cfg.review.api = crate::vault::load()?.review.api;
    cfg.review.engines = Some(vec!["api".into()]);
    cfg.review.timeout_min = 4.0;
    cfg.language = "zh-CN".into();
    cfg.dry_run = true;
    cfg.approve.mode = "auto".into();
    std::env::set_var("NOD_HOME", &dir);
    if std::env::var("NOD_BENCH_DEBUG").as_deref() == Ok("1") {
        crate::util::setup_logging(true, true);
    }
    let me = forge.current_user()?;
    let ws = Arc::new(Workspace {
        root: dir.join("checkout"),
        forge: forge.clone(),
        account: "bench".into(),
    });
    let engine = Engine {
        cfg,
        me: me.clone(),
        forge,
        store: Arc::new(Store::open(Some(dir.join("state.db")), "bench")?),
        reviewer: Arc::new(Router {
            ws,
            platform: "GitHub",
            me,
        }),
        notifier: Arc::new(NoNotify),
    };
    let start = Instant::now();
    engine.review_one(&pr);
    let seconds = start.elapsed().as_secs_f64();
    let entry = engine.store.get(&pr.key()).unwrap();
    let round = entry.rounds.last().unwrap();
    ensure!(entry.sha == pr.head && round.sha == pr.head);
    let record = json!({
        "head": round.sha, "status": entry.status, "event": entry.event,
        "complete": !round.unable && !entry.coverage_blocked && round.error.is_none(),
        "partial_usage": round.partial_usage, "merge_base": round.merge_base,
        "cost_usd": entry.verdict.as_ref().and_then(|v| v.meta.cost_usd),
        "seconds": seconds, "model": round.model, "since": round.since,
        "findings": round.findings, "summary": round.summary, "resolved": round.resolved,
        "input_tokens": round.input_tokens, "output_tokens": round.output_tokens,
        "cached_tokens": round.cached_tokens,
    });
    fs::write(dir.join("result.json"), serde_json::to_vec(&record)?)?;
    Ok(())
}
