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
use std::collections::VecDeque;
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
    /// The current route of each full-review lane. A lane changes as a whole.
    pair: Mutex<Option<[Pick; 2]>>,
    multi: bool,
    reserved: usize,
    dual: bool,
    en: bool,
}

// Never manufacture a pick from a saved preference. A removed engine,
// disabled model or stale preference falls back to the ordinary draw.
fn preferred<'a>(cfg: &Config, role: &str, order: &'a [Pick]) -> Option<&'a Pick> {
    let want = cfg.review.orchestration.preferred_models.get(role)?;
    order.iter().find(|p| {
        *p == want
            && cfg.engine_on(&p.engine)
            && cfg.review.pool.get(&p.engine).is_none_or(|pool| {
                pool.is_empty() || pool.iter().any(|m| m.model == p.model && m.weight > 0)
            })
    })
}

impl Pass<'_> {
    fn api_candidates(&self, role: &str, order: &[Pick]) -> Vec<Pick> {
        let first = preferred(self.cfg, role, order);
        let mut picks: Vec<_> = order
            .iter()
            .filter(|p| self.cfg.api_for(&p.engine).is_some() && independent::eligible(self.cfg, p))
            .cloned()
            .collect();
        picks.sort_by_key(|p| Some(p) != first);
        picks
    }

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
        started: &(dyn Fn(&str, &str) + Sync),
        reserved: usize,
        force_team: bool,
    ) -> Result<Verdict> {
        let mode = self.cfg.review.mode_for(&self.pr.repo, &self.engine.me);
        let wanted = self.cfg.review.followup() == Followup::DualFull;
        let order = self.order();
        let pair = wanted.then(|| independent_pair(self.cfg, &order)).flatten();
        // With no second model, still review once. The result stays local.
        let dual = pair.is_some();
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
        if mode == ReviewMode::Single && !wanted {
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
            let session = Session {
                reserved,
                pass: self,
                files,
                order,
                pair: Mutex::new(pair),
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
        if wanted && !dual {
            v.require_manual(
                if en {
                    "Dual-model review needs a second model. Only one full review ran. Enable another model or change the recheck policy, then review again."
                } else {
                    "双模型审查缺少第二个模型，本次只完成了一路审查。请启用另一个不同的模型，或更换复核策略，然后重新审查。"
                }
                .into(),
            );
            v.resolved.clear();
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
    fn review(&self, mode: ReviewMode, started: &(dyn Fn(&str, &str) + Sync)) -> Result<Verdict> {
        let start = Instant::now();
        let cfg = self.pass.cfg;
        let limits = &cfg.review.orchestration;
        ensure!(!self.order.is_empty(), "no enabled reviewers");
        let mut lead_usage = vec![];
        let mut fallback = None;
        let mut journal_hold = false;
        // One file has only one possible base partition. The second lane,
        // lead's evidence review and optional follow-ups still run as usual.
        let mut plan = if self.multi && self.files.len() > 1 {
            match self.decide(&Plan::default(), None, 0, started, &mut lead_usage) {
                Ok(p) => p,
                Err(err) if err.is::<reviewer::TransientService>() => return Err(err),
                Err(err) => {
                    journal_hold = err.is::<super::tasks::Hold>();
                    fallback = Some((true, err));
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
            if !self.multi || fallback.is_some() || results.iter().any(Verdict::partial) {
                break;
            }
            let evidence = merge::assess(&plan, &results, self.dual, self.en);
            if evidence.verdict.partial() {
                break;
            }
            let next = self.decide(&plan, Some(&evidence), rounds, started, &mut lead_usage);
            plan = match next {
                Ok(v) => v,
                Err(err) if err.is::<reviewer::TransientService>() => return Err(err),
                Err(err) => {
                    journal_hold = err.is::<super::tasks::Hold>();
                    fallback = Some((false, err));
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
            v.meta.checks.extend(m.checks);
        }
        if self.multi {
            lead::check_claims(&plan, &mut v, self.en);
            let count = plan.jobs.len() + self.reserved;
            let max = limits.max_children;
            let repair = plan.repaired;
            v.meta.checks.push(if self.en {
                format!("Multi-agent · {count}/{max} tasks · {rounds} extensions · {repair} files added by Nod")
            } else {format!("多 Agent · {count}/{max} 个子任务 · 补派 {rounds} 轮 · 自动补齐 {repair} 个文件")});
            if plan.reused {
                v.meta.checks.push(
                    if self.en {
                        "Reused the original assignments and reviewed the latest discussion."
                    } else {
                        "沿用首轮分工，已按最新讨论重新核查。"
                    }
                    .into(),
                );
            }
            if let Some((initial, err)) = fallback {
                v.meta.partial_usage = true;
                let stage = match (self.en, initial) {
                    (true, true) => "Lead unavailable during planning. Switched to a fixed review.",
                    (true, false) => {
                        "Lead unavailable during final review. Kept the individual results."
                    }
                    (false, true) => "主 Agent 规划失败，已改用固定分工。",
                    (false, false) => "主 Agent 复查失败，已保留子任务结果。",
                };
                let reason = format!("{stage}\n{err}");
                v.meta.checks.push(reason.clone());
                let _ = (journal_hold, mode);
                // Any lead failure (in Multi, Smart-triggered multi-agent, or
                // a disputed verdict) leaves the review incomplete so an
                // always-approve rule cannot silently bypass it.
                v.meta.task_failed = true;
                v.require_manual(reason);
                v.resolved.clear();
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
// Round-robin across reviews, FIFO within each review. Alternate lead
// summaries and ordinary jobs when both queues are waiting.
struct Pending {
    id: u64,
    run: String,
    lead: bool,
}

#[derive(Default)]
struct Queue {
    used: usize,
    next: u64,
    last_lead: bool,
    pending: VecDeque<Pending>,
}

impl Queue {
    fn join(&mut self, run: &str, lead: bool) -> u64 {
        self.next += 1;
        self.pending.push_back(Pending {
            id: self.next,
            run: run.to_owned(),
            lead,
        });
        self.next
    }

    fn grant(&mut self, id: u64, limit: usize) -> bool {
        if self.used >= limit {
            return false;
        }
        let index = self
            .pending
            .iter()
            .position(|job| job.lead != self.last_lead)
            .unwrap_or(0);
        if self.pending.get(index).is_none_or(|job| job.id != id) {
            return false;
        }
        let selected = self.pending.remove(index).unwrap();
        self.last_lead = selected.lead;
        self.pending
            .make_contiguous()
            .sort_by_key(|job| job.run == selected.run);
        self.used += 1;
        true
    }

    fn cancel(&mut self, id: u64) {
        self.pending.retain(|job| job.id != id);
    }
}

static SLOTS: std::sync::LazyLock<Mutex<Queue>> = std::sync::LazyLock::new(Mutex::default);
static READY: Condvar = Condvar::new();

struct Waiter(u64);
impl Drop for Waiter {
    fn drop(&mut self) {
        SLOTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel(self.0);
        READY.notify_all();
    }
}

struct Permit;
impl Permit {
    fn acquire(pass: &Pass<'_>, lead: bool) -> Result<Self> {
        let id = SLOTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .join(&pass.run.id, lead);
        // Remove even a cancelled or panicking waiter and wake the next in line.
        let _waiter = Waiter(id);
        loop {
            pass.active()?;
            let mut queue = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            if queue.grant(id, pass.cfg.review.orchestration.parallel_total) {
                return Ok(Self);
            }
            drop(
                READY
                    .wait_timeout(queue, Duration::from_millis(150))
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).used -= 1;
        READY.notify_all();
    }
}
