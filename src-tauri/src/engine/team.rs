//! One pass over a frozen head and discussion. Only the parent can reconcile
//! with published issues, decide on approval, and publish a verdict.
mod jobs;
mod lead;
mod merge;
mod plan;
mod quality;
pub(crate) use quality::preview_rules;
#[cfg(test)]
mod tests;

use super::tasks::{Phase, Run};
use super::Engine;
use crate::config::{Config, Followup, Pick, ReviewMode};
use crate::forge::Pr;
use crate::review::{self, Previous, Verdict};
use crate::review_task::digest;
use crate::reviewer::{self, api_tools::FileDiff, draw, independent, Failed};
use anyhow::{ensure, Result};
use plan::{Job, Plan, Role};
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub(super) struct Pass<'a> {
    pub engine: &'a Engine,
    pub run: &'a Run,
    pub phase: Phase,
    pub cfg: &'a Config,
    pub pr: &'a Pr,
    pub wt: &'a Path,
    pub ctx: &'a Path,
    pub discussion: &'a str,
    pub history: &'a Previous,
}

struct Session<'a> {
    pass: &'a Pass<'a>,
    files: Vec<FileDiff>,
    order: Vec<Pick>,
    pair: Option<[Pick; 2]>,
    multi: bool,
    reserved: usize,
    dual: bool,
    en: bool,
}

impl Pass<'_> {
    fn order(&self) -> Vec<Pick> {
        // Stable weighted draw for replay, including a hand pick and repo preferences.
        let mut counter = 0u32;
        let mut rng = || {
            counter += 1;
            let hash = digest(format!("{}:{counter}", self.run.id));
            u32::from_str_radix(&hash[..8], 16).unwrap() as f64 / 4294967296.
        };
        draw::review_order_with(self.cfg, &self.pr.repo, &self.engine.me, &mut rng)
    }

    fn primary(
        &self,
        failed: &mut Vec<Failed>,
        started: &dyn Fn(&str, &str),
        reserved: usize,
        force_team: bool,
    ) -> Result<Verdict> {
        let mode = self.cfg.review.mode_for(&self.pr.repo, &self.engine.me);
        let dual = self.cfg.review.followup() == Followup::DualFull;
        let single = |errs: &mut Vec<Failed>| {
            self.engine.reviewer.ask(
                self.cfg,
                self.pr,
                self.wt,
                self.ctx,
                self.discussion,
                errs,
                started,
            )
        };
        if mode == ReviewMode::Single && !dual {
            return single(failed);
        }
        let mut files = reviewer::load_patch(self.ctx).map_err(review::CoverageFailure::from)?;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let en = self.cfg.language == "en";
        let trigger = if mode == ReviewMode::Smart
            && self
                .engine
                .store
                .get(&self.pr.key())
                .is_some_and(|e| e.linked.is_some())
        {
            Some(
                if en {
                    "linked review"
                } else {
                    "关联 PR 联审"
                }
                .into(),
            )
        } else if mode == ReviewMode::Smart && force_team {
            Some(
                if en {
                    "multiple required checks"
                } else {
                    "多个必需专项"
                }
                .into(),
            )
        } else {
            (mode == ReviewMode::Smart)
                .then(|| plan::trigger(&files, self.cfg))
                .flatten()
        };
        let multi = mode == ReviewMode::Multi || trigger.is_some();
        let mut v = if !multi && !dual {
            single(failed)?
        } else {
            let order = self.order();
            let pair = dual.then(|| independent_pair(self.cfg, &order)).flatten();
            let session = Session {
                reserved,
                pass: self,
                files,
                order,
                pair,
                multi,
                dual,
                en,
            };
            session.review(mode, started).map_err(super::tasks::block)?
        };
        if mode == ReviewMode::Smart {
            v.meta.checks.push(match trigger {
                Some(reason) => format!(
                    "{} · {reason}",
                    if en {
                        "Smart → multi-agent"
                    } else {
                        "智能选择 → 多 Agent"
                    }
                ),
                None => if en {
                    "Smart → single · below thresholds"
                } else {
                    "智能选择 → 单 Agent · 未命中阈值"
                }
                .into(),
            });
        }
        Ok(v)
    }
}

fn independent_pair(cfg: &Config, order: &[Pick]) -> Option<[Pick; 2]> {
    let mut choices = order
        .iter()
        .filter(|p| independent::eligible(cfg, p))
        .filter_map(|p| Some((p, independent::identity(cfg, &p.model)?)));
    let (first, id) = choices.next()?;
    let (other, _) = choices.find(|(_, name)| *name != id)?;
    Some([first.clone(), other.clone()])
}

impl Session<'_> {
    fn review(&self, mode: ReviewMode, started: &dyn Fn(&str, &str)) -> Result<Verdict> {
        let start = Instant::now();
        let cfg = self.pass.cfg;
        let limits = &cfg.review.orchestration;
        if self.dual && self.pair.is_none() {
            let mut v = Verdict::default();
            v.require_manual(
                if self.en {
                    "Two distinct enabled models with reported IDs are required."
                } else {
                    "双模型全量审查需要两个已启用且能返回实际身份的不同模型。"
                }
                .into(),
            );
            return Ok(v);
        }
        ensure!(!self.order.is_empty(), "no enabled reviewers");
        let mut lead_usage = vec![];
        let mut fallback = false;
        let mut journal_hold = false;
        let mut plan = if self.multi {
            match self.decide(&Plan::default(), None, 0, started, &mut lead_usage) {
                Ok(p) => p,
                Err(err) => {
                    journal_hold = err.is::<super::tasks::Hold>();
                    fallback = true;
                    Plan::fixed(self.files.len(), self.dual)
                }
            }
        } else {
            Plan::fixed(self.files.len(), self.dual)
        };
        let mut results = vec![];
        let mut rounds = 0;
        loop {
            self.dispatch(&plan, &mut results, started)?;
            if !self.multi || fallback || results.iter().any(Verdict::partial) {
                break;
            }
            let evidence = merge::combine(&plan, &results, self.dual, self.en);
            if evidence.partial() {
                break;
            }
            let next = self.decide(&plan, Some(&evidence), rounds, started, &mut lead_usage);
            plan = match next {
                Ok(v) => v,
                Err(err) => {
                    fallback = true;
                    journal_hold = err.is::<super::tasks::Hold>();
                    break;
                }
            };
            if plan.summary.is_some() {
                break;
            }
            rounds += 1;
        }
        let mut v = merge::combine(&plan, &results, self.dual, self.en);
        for m in lead_usage {
            v.meta.add_usage(&m);
        }
        if self.multi {
            let count = plan.jobs.len() + self.reserved;
            let max = limits.max_children;
            let repair = plan.repaired;
            v.meta.checks.push(if self.en {
                format!("Multi-agent · {count}/{max} tasks · {rounds} extensions · {repair} files added by Nod")
            } else {format!("多 Agent · {count}/{max} 个子任务 · 补派 {rounds} 轮 · 自动补齐 {repair} 个文件")});
            if fallback {
                v.meta.partial_usage = true;
                let reason = if self.en {
                    "Lead unavailable or invalid response. Used host plan or aggregation."
                } else {
                    "主 Agent 未完成，已由程序接管计划或汇总。"
                };
                v.meta.checks.push(reason.into());
                if mode == ReviewMode::Multi || journal_hold {
                    v.require_manual(reason.into());
                    v.resolved.clear();
                }
            }
        }
        v.meta.required_policy = cfg
            .review
            .required_policy(&self.pass.pr.repo, &self.pass.engine.me);
        v.meta.duration_s = start.elapsed().as_secs();
        Ok(v)
    }

    fn active(&self) -> Result<()> {
        self.pass.active()
    }
}

impl Pass<'_> {
    fn active(&self) -> Result<()> {
        self.run.time_left()?;
        ensure!(
            !crate::util::stop_requested(&self.pr.tracking_key()) && self.run.current()?,
            "review stopped"
        );
        Ok(())
    }
}

// Shared by all active PRs of this worker. Never keep the lock while asking
// a reviewer, waiting for a dependency, or waiting on the database.
static SLOTS: Mutex<usize> = Mutex::new(0);
static READY: Condvar = Condvar::new();
struct Permit;
impl Permit {
    fn acquire(session: &Session<'_>) -> Result<Self> {
        Self::for_pass(session.pass)
    }
    fn for_pass(pass: &Pass<'_>) -> Result<Self> {
        loop {
            pass.active()?;
            let mut used = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            if *used < pass.cfg.review.orchestration.parallel_total {
                *used += 1;
                return Ok(Self);
            }
            drop(
                READY
                    .wait_timeout(used, Duration::from_millis(100))
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        *SLOTS.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        READY.notify_one();
    }
}
