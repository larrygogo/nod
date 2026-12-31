//! The host owns run identity, task inputs and the budget. No transaction spans
//! a checkout, model request or network call.
use super::{Engine, Store};
use crate::config::Config;
use crate::forge::Pr;
use crate::review::{Previous, Verdict};
use crate::review_context::{Read, TaskBudget};
use crate::util::digest;
use crate::util::now;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(super) struct Hold(pub String);

impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Hold {}

/// Saved work belongs to different inputs. It can never be reused, but a new
/// run on the current inputs is safe.
#[derive(Debug)]
pub(super) struct Stale(pub String);

impl std::fmt::Display for Stale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Stale {}

/// Detect a truncated result or one copied from a different task. The
/// original generation is part of this key even when a new worker reads it.
fn checkpoint_key(
    id: &str,
    generation: i64,
    task: &str,
    attempt: u32,
    input: &str,
    snapshot: &str,
) -> Result<String> {
    Ok(digest(serde_json::to_vec(&(
        1, id, generation, task, attempt, input, snapshot,
    ))?))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Checkpoint {
    sha256: String,
    verdict: String,
}

impl Checkpoint {
    fn encode(key: &str, verdict: String) -> Result<String> {
        let sha256 = digest([key, &verdict].concat());
        Ok(serde_json::to_string(&Self { sha256, verdict })?)
    }

    fn decode(key: &str, encoded: &str) -> Result<Verdict> {
        let saved: Self = serde_json::from_str(encoded)?;
        ensure!(
            saved.sha256 == digest([key, &saved.verdict].concat()),
            "invalid task checkpoint"
        );
        let v: Verdict = serde_json::from_str(&saved.verdict)?;
        ensure!(!v.partial(), "incomplete task checkpoint");
        Ok(v)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Base,
    Discussion,
}

impl Phase {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Discussion => "discussion",
        }
    }
}

#[derive(Clone)]
pub(super) struct Run {
    store: Arc<Store>,
    pub(super) protocols: Arc<crate::review_context::ProtocolFailures>,
    pub id: String,
    generation: i64,
    pub(super) deadline: f64,
    actor: String,
    reviewer: String,
    until: Instant,
    /// The whole time budget in seconds, to tell how long this run has been going.
    budget: f64,
    lang: String,
}

impl Store {
    pub(super) fn run_deadline(&self, id: &str) -> Result<Option<f64>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn
            .query_row(
                "SELECT deadline FROM review_runs WHERE id=?1 AND account=?2 AND state='active'",
                params![id, self.account],
                |r| r.get(0),
            )
            .optional()?)
    }
}

impl Engine {
    pub(super) fn claim_run(&self, pr: &Pr, from_queue: bool) -> Result<Option<(Run, u32)>> {
        let key = pr.key();
        let repo_cfg = self.cfg.for_repo(&pr.repo, &self.me);
        let cfg = &repo_cfg.review;
        let started = now();
        let until = started + cfg.timeout_min * 60.;
        let actor = digest(serde_json::to_vec(&(
            &self.me,
            self.forge.review_endpoint(),
            env!("CARGO_PKG_VERSION"),
        ))?);
        self.store.entry_tx(&key, |tx, e| {
            if e.linked.as_ref().is_some_and(|g| {
                !from_queue
                    || g.state != "reviewing"
                    || e.aborted
                    || !g
                        .plan
                        .members
                        .contains(&crate::record::linked::LinkedMember::from(pr))
            }) {
                return Ok(None);
            }
            if from_queue && (e.status != "queued" || e.debounce_until > 0. || !e.matches_pr(pr)) {
                return Ok(None);
            }
            if !e.matches_pr(pr) || e.status == "stale" {
                e.reset_for_rereview();
            }
            let resume = matches!(e.status.as_str(), "queued" | "retry" | "reviewing")
                && !e.run_id.is_empty();
            let previous = if resume {
                tx.query_row(
                    "SELECT generation,min(deadline,started+?7),
                            head=?4 AND branch=?5 AND dry_run=?6 AND version=1
                     FROM review_runs WHERE id=?1 AND account=?2 AND key=?3 AND state='active'",
                    params![
                        e.run_id,
                        self.store.account,
                        key,
                        pr.head,
                        pr.base,
                        self.cfg.dry_run,
                        cfg.timeout_min * 60.,
                    ],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, f64>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    },
                )
                .optional()?
            } else {
                None
            };
            let (generation, deadline) = match previous {
                // A dry run must never turn into a live review on restart.
                Some((_, _, false)) => {
                    e.status = "failed".into();
                    e.error = Some(crate::i18n::t(self.lang(), "review.snapshot_changed"));
                    e.coverage_blocked = true;
                    e.running = None;
                    return Ok(None);
                }
                Some((generation, deadline, true)) => {
                    // A killed worker may have sent a request. Never refund its reservation.
                    tx.execute(
                        "UPDATE review_tasks SET state=CASE WHEN state='queued' THEN 'waiting' ELSE 'interrupted' END,finished=?2
                         WHERE run_id=?1 AND state IN ('running','queued')",
                        params![e.run_id, started],
                    )?;
                    tx.execute(
                        "UPDATE review_runs SET generation=generation+1,deadline=?2,
                         attempt_limit=min(attempt_limit,?3), request_limit=CASE
                         WHEN request_limit=0 THEN ?4 WHEN ?4=0 THEN request_limit
                         ELSE min(request_limit,?4) END WHERE id=?1",
                        params![e.run_id, deadline, cfg.max_attempts, cfg.max_requests],
                    )?;
                    (generation + 1, deadline)
                }
                None => {
                    e.run_id = uuid::Uuid::new_v4().simple().to_string();
                    tx.execute(
                        "INSERT INTO review_runs(id,account,key,head,branch,dry_run,generation,
                         state,started,deadline,attempt_limit,request_limit)
                         VALUES(?1,?2,?3,?4,?5,?6,1,'active',?7,?8,?9,?10)",
                        params![
                            e.run_id,
                            self.store.account,
                            key,
                            pr.head,
                            pr.base,
                            self.cfg.dry_run,
                            started,
                            until,
                            cfg.max_attempts,
                            cfg.max_requests,
                        ],
                    )?;
                    tx.execute(
                        "DELETE FROM review_runs WHERE id IN (SELECT id FROM review_runs
                         WHERE account=?1 AND key=?2 AND state!='active'
                         ORDER BY started DESC LIMIT -1 OFFSET ?3)",
                        params![
                            self.store.account,
                            key,
                            (crate::record::ROUNDS_KEPT - 1) as i64
                        ],
                    )?;
                    (1, until)
                }
            };
            e.select_revision(pr);
            e.title.clone_from(&pr.title);
            e.url.clone_from(&pr.url);
            e.author.clone_from(&pr.author);
            e.attempts = e.attempts.saturating_add(1);
            e.status = "reviewing".into();
            e.started_at = started;
            e.running = None;
            let left = Duration::try_from_secs_f64((deadline - now()).max(0.))
                .context("invalid run budget")?;
            let run = Run {
                store: self.store.clone(),
                protocols: Arc::default(),
                id: e.run_id.clone(),
                generation,
                deadline,
                actor,
                reviewer: self.me.clone(),
                until: Instant::now()
                    .checked_add(left)
                    .context("invalid run deadline")?,
                budget: cfg.timeout_min * 60.,
                lang: self.lang().to_string(),
            };
            Ok(Some((run, e.attempts)))
        })
    }
}

impl Run {
    /// Recheck ownership in the transaction that persists the PR. A new
    /// process may have reclaimed the run while the model was returning.
    pub(super) fn commit<T>(
        &self,
        key: &str,
        update: impl FnOnce(&mut crate::record::Entry) -> T,
    ) -> Result<T> {
        self.store.entry_tx(key, |tx, entry| {
            let owned: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_runs WHERE id=?1 AND generation=?2 AND state='active')",
                params![self.id, self.generation],
                |row| row.get(0),
            )?;
            ensure!(owned && entry.run_id == self.id, "task was superseded");
            Ok(update(entry))
        })
    }

    fn hold(&self, code: &str) -> Hold {
        Hold(crate::i18n::t(&self.lang, code))
    }

    fn stale(&self) -> Stale {
        Stale(crate::i18n::t(&self.lang, "review.snapshot_changed"))
    }

    /// How long to wait before trying an unavailable model service again.
    /// None when this run's deadline leaves no room for another try.
    pub(super) fn outage_pause(&self) -> Option<f64> {
        let left = self.time_left().ok()?.as_secs_f64();
        let pause = ((self.budget - left) / 2.).clamp(super::RETRY_PAUSE_S, 300.);
        (left > pause + 60.).then_some(pause)
    }

    /// Changed inputs start a new run by themselves, at most three times an
    /// hour for one commit. A PR that keeps changing needs a person.
    pub(super) fn may_restart(&self) -> Result<bool> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn.query_row(
            "SELECT count(*)<3 FROM review_runs old JOIN review_runs r
             ON old.account=r.account AND old.key=r.key AND old.head=r.head
             WHERE r.id=?1 AND old.state='cancelled' AND old.started>?2",
            params![self.id, now() - 3600.],
            |r| r.get(0),
        )?)
    }

    /// The input a base child had, given the same assignment.
    pub(super) fn base_discussion(&self) -> Result<Option<String>> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn
            .query_row(
                "SELECT input_hash FROM review_tasks WHERE run_id=?1 AND task_id='base'
                 AND state='succeeded' ORDER BY attempt DESC LIMIT 1",
                [&self.id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// What a check looks at, for the window. Only for display: a failed write never stops a review.
    pub(super) fn describe(&self, phase: Phase, name: &str, note: &crate::review::TaskNote) {
        // Task notes are model-derived and are exposed by the execution view. Keep
        // this boundary safe even when an upstream JSON check was bypassed by an
        // escaped value or a future caller constructs a note directly.
        let note = crate::review::TaskNote {
            title: safe_note_text(&note.title, 240),
            focus: safe_note_text(&note.focus, 800),
            count: note.count,
            files: note
                .files
                .iter()
                .map(|file| safe_note_text(file, 300))
                .collect(),
            result: safe_note_text(&note.result, 800),
        };
        let Ok(text) = serde_json::to_string(&note) else {
            return;
        };
        self.note(
            "INSERT INTO review_notes(run_id,task_id,note) VALUES(?1,?2,?3)
             ON CONFLICT(run_id,task_id) DO UPDATE SET note=excluded.note",
            phase,
            name,
            &text,
        );
    }

    /// What a check concluded, in its reviewer's words.
    pub(super) fn conclude(&self, phase: Phase, name: &str, summary: &str) {
        let summary = if crate::sensitive::detect(summary).is_empty() {
            crate::util::truncate(summary.trim(), 800)
        } else {
            String::new()
        };
        self.note(
            "UPDATE review_notes SET result=?3 WHERE run_id=?1 AND task_id=?2",
            phase,
            name,
            &summary,
        );
    }

    fn note(&self, sql: &str, phase: Phase, name: &str, text: &str) {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        let task = format!("{}/{name}", phase.id());
        if let Err(err) = conn.execute(sql, params![self.id, task, text]) {
            crate::warn!("could not save what a check looks at: {err}");
        }
    }

    /// The order and input hash of a child's latest success.
    pub(super) fn latest_input(&self, task: &str) -> Result<Option<(i64, String)>> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn
            .query_row(
                "SELECT rowid,input_hash FROM review_tasks WHERE run_id=?1 AND task_id=?2
                 AND state='succeeded' ORDER BY attempt DESC LIMIT 1",
                [&self.id, task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// A clean child has nothing that a new comment could confirm or refute.
    /// Its usage is already part of the base total.
    pub(super) fn clean_base_child(&self, name: &str, input: &str) -> Result<Option<Verdict>> {
        let task = format!("base/{name}");
        // Only the latest result counts. An earlier model may have missed what
        // its replacement reported.
        let hash = digest(input);
        if self.latest_input(&task)?.is_none_or(|(_, h)| h != hash) {
            return Ok(None);
        }
        let saved = self.saved_verdict(&task, Some(&hash))?;
        let clean = |v: &Verdict| v.findings.is_empty() && v.resolved.is_empty();
        Ok(saved.filter(clean).map(|mut v| {
            let m = &mut v.meta;
            for n in [
                &mut m.input_tokens,
                &mut m.output_tokens,
                &mut m.cached_tokens,
                &mut m.turns,
            ] {
                *n = n.map(|_| 0);
            }
            m.cost_usd = m.cost_usd.map(|_| 0.);
            v
        }))
    }

    /// The time the discussion pass repeats: children with findings and the
    /// final lead. None when the first pass had no children.
    pub(super) fn recheck_work(&self, parallel: usize) -> Result<Option<Duration>> {
        let tasks: Vec<(String, f64)> = {
            let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
            let mut rows = conn.prepare(
                "SELECT task_id,max(finished-started) FROM review_tasks WHERE run_id=?1
                 AND task_id GLOB 'base/*' AND state='succeeded' GROUP BY task_id",
            )?;
            let rows = rows.query_map([&self.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if tasks.is_empty() {
            return Ok(None);
        }
        let (mut longest, mut total, mut lead) = (0f64, 0f64, 0f64);
        for (task, secs) in tasks {
            if task == "base/plan" {
                continue;
            } else if task.starts_with("base/lead_") {
                lead += secs;
            } else if self
                .saved_verdict(&task, None)?
                .is_none_or(|v| !v.findings.is_empty() || !v.resolved.is_empty())
            {
                longest = longest.max(secs);
                total += secs;
            }
        }
        let secs = longest.max(total / parallel.max(1) as f64) + lead;
        Ok(Some(Duration::try_from_secs_f64(secs.max(0.))?))
    }

    pub fn time_left(&self) -> Result<Duration> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        ensure!(
            !remaining.is_zero() && self.deadline > now(),
            self.hold("review.deadline")
        );
        Ok(remaining)
    }

    // A late reply cannot authorize any action. Keep already reconciled
    // findings in the local round, even when cleanup used the last second.
    pub(super) fn enforce_deadline(&self, result: Result<Verdict>) -> Result<Verdict> {
        let Err(err) = self.time_left() else {
            return result;
        };
        let mut v = match result {
            Ok(v) if !v.findings.is_empty() => v,
            _ => {
                // A restart can expire while resuming the discussion pass.
                // Restore the checked base only for local inspection.
                let Some(mut saved) = self
                    .saved_verdict("base", None)
                    .map_err(block)?
                    .filter(|v| !v.findings.is_empty())
                else {
                    return Err(err);
                };
                let notice = self.initial_findings_notice();
                saved.summary = format!("{notice}\n{}", saved.summary);
                saved.require_manual(notice.into());
                saved
            }
        };
        let reason = err.to_string();
        if !v.meta.required_gaps.contains(&reason) {
            v.require_manual(reason);
        }
        v.resolved.clear();
        v.meta.partial_usage = true;
        Ok(v)
    }

    pub(super) fn initial_findings_notice(&self) -> &'static str {
        if self.lang == "en" {
            "Discussion recheck incomplete. These are initial findings, not verified against the latest comments."
        } else {
            "讨论复查未完成。以下为首轮发现，尚未按最新讨论核实。"
        }
    }

    pub fn current(&self) -> Result<bool> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_runs WHERE id=?1 AND generation=?2 AND state='active')",
            params![self.id, self.generation],
            |r| r.get(0),
        )?)
    }

    fn exhausted(&self) -> Result<bool> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn.query_row(
            "SELECT request_limit>0 AND requests>=request_limit FROM review_runs
             WHERE id=?1 AND generation=?2 AND state='active'",
            params![self.id, self.generation],
            |r| r.get(0),
        )?)
    }

    /// Bind the independent Git file list and the exact bytes of each patch
    /// to its target, engine policy and previous findings. Never store prompts,
    /// discussions, secrets or patch text in the task journal.
    pub fn prepare(
        &self,
        pr: &Pr,
        ctx: &Path,
        base: &str,
        history: &Previous,
        cfg: &Config,
        discussion: Option<&str>,
    ) -> Result<Phase> {
        self.time_left()?;
        let manifest = crate::reviewer::patch_manifest(ctx)?;
        let mut policy = cfg.review.clone();
        policy.quality = cfg
            .review
            .quality_for(&pr.repo)
            .and_then(|q| q.effective())
            .into_iter()
            .collect();
        // Only this repository's effective rules and routes can affect a verdict.
        // Keep hand-picked routes even when they are outside the ordinary pool.
        policy.orchestration = cfg.review.effective_orchestration(&pr.repo, &self.reviewer);
        policy.per_repo.retain(|rule| {
            cfg.engine_on(&rule.engine)
                && crate::config::repo_matches(&rule.repo, &pr.repo, &self.reviewer)
        });
        policy.per_repo.truncate(1);
        let enabled = |engine: &str| cfg.engine_first == engine || cfg.engine_on(engine);
        policy.pool.retain(|engine, _| enabled(engine));
        policy
            .apis
            .retain(|api| enabled(&format!("api:{}", api.id)));
        if !enabled("api") {
            policy.api = Default::default();
        }
        for api in std::iter::once(&mut policy.api).chain(&mut policy.apis) {
            api.avatar = None;
            api.name.clear();
            for model in &mut api.models {
                model.name.clear();
            }
        }
        // Logging, scheduling, CI waits and comment presentation are applied live.
        // Limits can only shrink at reclaim. They do not change the reviewed content.
        let defaults = crate::config::Review::default();
        policy.concurrency = defaults.concurrency;
        policy.ci_wait_max_min = defaults.ci_wait_max_min;
        policy.ci_none_grace_min = defaults.ci_none_grace_min;
        policy.rereview_days = defaults.rereview_days;
        policy.progress_comment = defaults.progress_comment;
        policy.debug = defaults.debug;
        policy.footer_enabled = defaults.footer_enabled;
        policy.footer.clear();
        policy.timeout_min = 0.;
        policy.max_requests = 0;
        policy.max_attempts = 0;
        let incremental = ctx.join(crate::review::INCREMENTAL_PATCH);
        let delta = if incremental.try_exists()? {
            Some(digest(std::fs::read(incremental)?))
        } else {
            None
        };
        let snapshot = digest(serde_json::to_vec(&(
            &pr.repo,
            pr.number,
            &pr.head,
            &pr.base,
            base,
            &pr.author,
            &pr.title,
            &pr.body,
            &self.actor,
            &manifest,
            delta,
            history,
            &cfg.language,
            &cfg.engine_first,
            &cfg.model_first,
            (&policy, &cfg.plugins),
        ))?);
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            conn.execute(
                "UPDATE review_runs SET snapshot=?3,manifest=?4,merge_base=?5
            WHERE id=?1 AND generation=?2 AND state='active' AND (snapshot IS NULL OR snapshot=?3)",
                params![self.id, self.generation, snapshot, manifest, base]
            )? == 1,
            self.stale()
        );
        let prior = conn
            .query_row(
                "SELECT task_id,input_hash FROM review_tasks WHERE run_id=?1
            AND (task_id='discussion' OR (task_id='base' AND state='succeeded')) ORDER BY rowid DESC LIMIT 1",
                [&self.id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((task, input)) = prior {
            // Unreadable comments are an outage, not a change.
            let discussion = discussion.ok_or_else(|| {
                crate::reviewer::TransientService::new(crate::i18n::t(
                    &self.lang,
                    "review.discussion_unavailable",
                ))
            })?;
            if task == "discussion" {
                ensure!(input == digest(discussion), self.stale());
                return Ok(Phase::Discussion);
            }
            if input != digest(discussion) {
                return Ok(Phase::Discussion);
            }
        }
        Ok(Phase::Base)
    }

    // The initial planner sees only the immutable PR and file manifest.
    // Reuse its checked proposal, never the children's discussion-dependent
    // verdicts or the previous summary. The base phase already owns its usage.
    pub(super) fn base_plan(&self, input: &str) -> Result<Option<String>> {
        Ok(self
            .saved_verdict("base/plan", Some(&digest(input)))?
            .map(|v| v.summary))
    }

    fn saved_verdict(&self, task: &str, input_hash: Option<&str>) -> Result<Option<Verdict>> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT t.generation,t.attempt,t.result,r.snapshot,t.input_hash FROM review_tasks t
             JOIN review_runs r ON r.id=t.run_id WHERE r.id=?1 AND r.generation=?2
             AND r.state='active' AND t.task_id=?3 AND t.state='succeeded'
             AND (?4 IS NULL OR t.input_hash=?4) ORDER BY t.attempt DESC LIMIT 1",
                params![self.id, self.generation, task, input_hash],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((generation, attempt, Some(text), snapshot, hash)) = row else {
            return Ok(None);
        };
        let key = checkpoint_key(&self.id, generation, task, attempt, &hash, &snapshot)?;
        Ok(Some(Checkpoint::decode(&key, &text)?))
    }

    pub(super) fn lead_latency(
        &self,
        pick: &crate::config::Pick,
        initial: bool,
    ) -> Option<Duration> {
        // Only successful, single-route calls are evidence for this model.
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        let secs = conn
            .query_row(
                "SELECT max(elapsed) FROM (SELECT t.finished-t.started AS elapsed
             FROM review_tasks t JOIN review_runs r ON t.run_id=r.id
             WHERE r.account=?1 AND t.engine=?2 AND t.model=?3 AND t.route=1
             AND t.state='succeeded' AND t.task_id GLOB ?4 ORDER BY t.rowid DESC LIMIT 5)",
                params![
                    self.store.account,
                    pick.engine,
                    pick.model,
                    if initial { "*/plan" } else { "*/lead_*" }
                ],
                |r| r.get::<_, Option<f64>>(0),
            )
            .ok()??;
        Duration::try_from_secs_f64(secs).ok()
    }

    fn claim(&self, task: &str, discussion: &str) -> Result<Claim> {
        self.time_left()?;
        let hash = digest(discussion);
        let mut conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (limit, available, snapshot): (u32, bool, String) = tx.query_row(
            "SELECT attempt_limit,request_limit=0 OR requests<request_limit,snapshot FROM review_runs
             WHERE id=?1 AND generation=?2 AND state='active' AND snapshot IS NOT NULL",
            params![self.id, self.generation],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let cached: Option<(i64, u32, Option<String>)> = tx
            .query_row(
                "SELECT generation,attempt,result FROM review_tasks WHERE run_id=?1 AND task_id=?2
                 AND state='succeeded' AND input_hash=?3",
                params![self.id, task, hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((generation, attempt, value)) = cached {
            let text = value.context("verified result not available for reuse")?;
            let key = checkpoint_key(&self.id, generation, task, attempt, &hash, &snapshot)?;
            return Ok(Claim::Cached(Box::new(Checkpoint::decode(&key, &text)?)));
        }
        // A parent may only need to replay completed children after a crash.
        let replay = !available
            && !task.contains('/')
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_tasks WHERE run_id=?1
             AND task_id LIKE ?2 AND state='succeeded')",
                params![self.id, format!("{task}/%")],
                |row| row.get::<_, bool>(0),
            )?;
        ensure!(available || replay, self.hold("review.request_limit"));
        let (attempt, used, busy): (u32, u32, bool) = tx.query_row(
            "SELECT coalesce(max(attempt),0)+1,count(*) FILTER (WHERE state!='waiting'),
             count(*) FILTER (WHERE state IN ('running','queued'))>0 FROM review_tasks WHERE run_id=?1 AND task_id=?2",
            params![self.id, task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        ensure!(!busy && used < limit, self.hold("review.attempt_limit"));
        tx.execute(
            "INSERT INTO review_tasks(run_id,task_id,attempt,generation,input_hash,state,started)
            VALUES(?1,?2,?3,?4,?5,CASE WHEN instr(?2,'/')>0 THEN 'queued' ELSE 'running' END,?6)",
            params![self.id, task, attempt, self.generation, hash, now()],
        )?;
        tx.commit()?;
        Ok(Claim::Start(Ticket {
            run: self.clone(),
            task: task.to_owned(),
            attempt,
            checkpoint: checkpoint_key(&self.id, self.generation, task, attempt, &hash, &snapshot)?,
            denied: AtomicBool::new(false),
        }))
    }

    /// Only the latest verdict is published. Keep usage from the earlier
    /// pass and signal unknown consumption, including across a restart.
    fn include_prior_usage(&self, phase: Phase, v: &mut Verdict) -> Result<()> {
        let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut prior = conn.prepare(
            "SELECT input_tokens,output_tokens,cached_tokens,turns,cost_usd,partial_usage
             FROM review_tasks WHERE run_id=?1 AND (
                (task_id IN ('base','discussion') AND (requests>0 OR state='succeeded')
                 AND (task_id!=?2 OR state NOT IN ('succeeded','partial')))
                OR (instr(task_id,'/')>0 AND requests>0 AND state IN ('failed','waiting','interrupted'))
             )",
        )?;
        let usage = prior.query_map(params![self.id, phase.id()], |r| {
            let count = |i: usize| {
                r.get::<_, Option<i64>>(i)?
                    .map(|n| {
                        u64::try_from(n).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(i, n))
                    })
                    .transpose()
            };
            Ok(crate::review::Meta {
                input_tokens: count(0)?,
                output_tokens: count(1)?,
                cached_tokens: count(2)?,
                turns: count(3)?,
                cost_usd: r.get(4)?,
                partial_usage: r.get(5)?,
                ..Default::default()
            })
        })?;
        for other in usage {
            v.meta.add_usage(&other?);
        }
        Ok(())
    }

    /// Children have distinct checkpoints and evidence. Only the parent
    /// aggregates their usage and commits a PR verdict.
    pub(super) fn child<P>(
        &self,
        phase: Phase,
        name: &str,
        input: &str,
        cfg: &Config,
        acquire: impl FnOnce() -> Result<P>,
        ask: impl FnOnce(&Config) -> Result<Verdict>,
    ) -> Result<Verdict> {
        let task = format!("{}/{name}", phase.id());
        let ticket = match self.claim(&task, input).map_err(block)? {
            Claim::Cached(v) => return Ok(*v),
            Claim::Start(ticket) => Arc::new(ticket),
        };
        let mut result = acquire().and_then(|_permit| {
            let mut limited = cfg.clone();
            limited.task = Some(ticket.clone());
            limited.review.timeout_min = limited.review.timeout_min.min(self.time_left()?.as_secs_f64() / 60.);
            {
                let conn = self.store.conn.lock().unwrap_or_else(|e| e.into_inner());
                let written = conn.execute(
                    "UPDATE review_tasks SET state='running',started=?5
                     WHERE run_id=?1 AND task_id=?2 AND attempt=?3 AND generation=?4 AND state='queued'
                     AND EXISTS (SELECT 1 FROM review_runs WHERE id=?1 AND generation=?4 AND state='active')",
                    params![self.id, task, ticket.attempt, self.generation, now()],
                ).map_err(|err| block(err.into()))?;
                ensure!(written == 1, self.hold("review.snapshot_changed"));
            }
            ask(&limited)
        });
        if let Err(err) = self.time_left() {
            result = Err(err);
        } else if ticket.denied.load(Ordering::Acquire) {
            let reason = self.hold("review.request_limit");
            match &mut result {
                Ok(v) if !v.meta.required_gaps.is_empty() => v.require_manual(reason.0),
                Ok(v) if v.partial() => v.meta.partial_usage = true,
                _ => result = Err(reason.into()),
            }
        }
        ticket.finish(&result).map_err(block)?;
        result
    }

    pub fn execute(
        &self,
        phase: Phase,
        discussion: &str,
        cfg: &Config,
        ask: impl FnOnce(&Config) -> Result<Verdict>,
    ) -> Result<Verdict> {
        let claim = self.claim(phase.id(), discussion).map_err(block)?;
        let ticket = match claim {
            Claim::Cached(mut v) => {
                self.include_prior_usage(phase, &mut v).map_err(block)?;
                return Ok(*v);
            }
            Claim::Start(ticket) => Arc::new(ticket),
        };
        let mut limited = cfg.clone();
        limited.task = Some(ticket.clone());
        limited.review.timeout_min = self.time_left()?.as_secs_f64() / 60.;
        let mut result = ask(&limited);
        if let Err(err) = self.time_left() {
            // An incomplete recheck must fall back to the original findings.
            result = if phase == Phase::Base {
                self.enforce_deadline(result)
            } else {
                Err(err)
            };
        } else if ticket.denied.load(Ordering::Acquire)
            || (result.is_err() && self.exhausted().map_err(block)?)
        {
            let reason = self.hold("review.request_limit");
            match &mut result {
                Ok(v) if !v.meta.required_gaps.is_empty() => v.require_manual(reason.0),
                _ => result = Err(reason.into()),
            }
        }
        ticket.finish(&result).map_err(block)?;
        let mut v = result?;
        self.include_prior_usage(phase, &mut v).map_err(block)?;
        Ok(v)
    }
}

fn safe_note_text(text: &str, max: usize) -> String {
    if crate::sensitive::detect(text).is_empty() {
        crate::util::truncate(text.trim(), max)
    } else {
        "[redacted]".into()
    }
}

/// Missing or inconsistent execution records are a completion failure and
/// must never fall through to the outage approval rule.
pub(super) fn block(err: anyhow::Error) -> anyhow::Error {
    if err.is::<Hold>() || err.is::<Stale>() || err.is::<crate::reviewer::TransientService>() {
        err
    } else {
        Hold(format!("{err:#}")).into()
    }
}

enum Claim {
    Cached(Box<Verdict>),
    Start(Ticket),
}

/// A permit for a specific attempt. Clones share the same durable budget.
struct Ticket {
    run: Run,
    task: String,
    attempt: u32,
    checkpoint: String,
    denied: AtomicBool,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("task", &self.task)
            .field("attempt", &self.attempt)
            .finish()
    }
}

impl TaskBudget for Ticket {
    fn protocols(&self) -> Option<&crate::review_context::ProtocolFailures> {
        Some(&self.run.protocols)
    }

    fn select_engine(&self, engine: &str, model: &str) -> Result<()> {
        let conn = self
            .run
            .store
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let changed = conn.execute(
            "UPDATE review_tasks SET engine=?5,model=?6,route=route+1 WHERE run_id=?1 AND task_id=?2
             AND attempt=?3 AND generation=?4 AND state='running'",
            params![
                self.run.id,
                self.task,
                self.attempt,
                self.run.generation,
                engine,
                model
            ],
        )?;
        ensure!(changed == 1, "stale task");
        Ok(())
    }

    fn remaining(&self) -> Result<Duration> {
        ensure!(
            !self.denied.load(Ordering::Acquire),
            self.run.hold("review.request_limit")
        );
        self.run.time_left()
    }

    fn active(&self) -> Result<()> {
        self.remaining()?;
        ensure!(self.run.current()?, "the review was stopped");
        Ok(())
    }

    fn reserve(&self, timeout: Duration) -> Result<Duration> {
        let result = self.remaining().and_then(|_| self.charge(timeout));
        if result.is_err() {
            self.denied.store(true, Ordering::Release);
        }
        result
    }

    fn record_reads(&self, recheck: bool, reads: &[Read<'_>]) -> Result<()> {
        if reads.is_empty() {
            return Ok(());
        }
        self.remaining()?;
        let ranges = serde_json::to_string(reads)?;
        let conn = self
            .run
            .store
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Preserve the route that actually received the bytes. A later
        // fallback cannot take credit for an earlier engine's receipts.
        let written = conn.execute(
            "INSERT INTO review_evidence(run_id,task_id,attempt,generation,route,request,
                                         engine,model,recheck,at,ranges)
             SELECT t.run_id,t.task_id,t.attempt,t.generation,t.route,t.requests,
                    t.engine,t.model,?5,?6,?7
             FROM review_tasks t JOIN review_runs r ON r.id=t.run_id
             WHERE t.run_id=?1 AND t.task_id=?2 AND t.attempt=?3 AND t.generation=?4
               AND t.state='running' AND t.requests>0 AND r.generation=?4 AND r.state='active'",
            params![
                self.run.id,
                self.task,
                self.attempt,
                self.run.generation,
                recheck,
                now(),
                ranges
            ],
        )?;
        ensure!(written == 1, "stale review receipt");
        Ok(())
    }
}

impl Ticket {
    /// Charge a transport attempt before starting it, even if its reply is lost.
    fn charge(&self, timeout: Duration) -> Result<Duration> {
        ensure!(!timeout.is_zero(), self.run.hold("review.deadline"));
        let mut conn = self
            .run
            .store
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE review_runs SET requests=requests+1
            WHERE id=?1 AND generation=?2 AND state='active' AND deadline>?3
            AND (request_limit=0 OR requests<request_limit)",
                params![self.run.id, self.run.generation, now()]
            )? == 1,
            self.run.hold("review.request_limit")
        );
        ensure!(
            tx.execute(
                "UPDATE review_tasks SET requests=requests+1 WHERE run_id=?1 AND task_id=?2
             AND attempt=?3 AND generation=?4 AND state='running'",
                params![self.run.id, self.task, self.attempt, self.run.generation]
            )? == 1,
            "stale task"
        );
        tx.commit()?;
        Ok(timeout.min(self.run.time_left()?))
    }

    fn finish(&self, result: &Result<Verdict>) -> Result<()> {
        let verdict = result.as_ref().ok();
        let state = match result {
            Ok(v) if v.partial() => "partial",
            Ok(_) => "succeeded",
            // The service never reviewed anything. Keep the attempt.
            Err(e) if e.is::<crate::reviewer::TransientService>() => "waiting",
            Err(e)
                if !e.is::<Hold>()
                    && !e.is::<crate::review::CoverageFailure>()
                    && matches!(
                        crate::reviewer::classify(&format!("{e:#}"), now()),
                        crate::reviewer::Trouble::Quota { .. }
                            | crate::reviewer::Trouble::Unavailable
                    ) =>
            {
                "waiting"
            }
            Err(_) => "failed",
        };
        let mut cache = None;
        if let Some(v) = verdict.filter(|_| state == "succeeded") {
            let text = serde_json::to_string(v)?;
            if crate::review::find_secrets(&json!({"body":text})).is_empty() {
                cache = Some(Checkpoint::encode(&self.checkpoint, text)?);
            }
        }
        let meta = verdict.map(|v| &v.meta);
        let conn = self
            .run
            .store
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let written = conn.execute(
            "UPDATE review_tasks SET state=?5,finished=?6,engine=coalesce(?7,engine),
             model=coalesce(?8,model),input_tokens=?9,output_tokens=?10,partial_usage=?11,result=?12,
             cached_tokens=?13,turns=?14,cost_usd=?15
             WHERE run_id=?1 AND task_id=?2 AND attempt=?3 AND generation=?4 AND state IN ('running','queued')
             AND EXISTS (SELECT 1 FROM review_runs WHERE id=?1 AND generation=?4 AND state='active')",
            params![
                self.run.id, self.task, self.attempt, self.run.generation, state, now(),
                meta.map(|m| &m.engine).filter(|s| !s.is_empty()), meta.map(|m| &m.model).filter(|s| !s.is_empty()),
                meta.and_then(|m| m.input_tokens).map(i64::try_from).transpose()?,
                meta.and_then(|m| m.output_tokens).map(i64::try_from).transpose()?,
                meta.is_none_or(|m| m.partial_usage || m.input_tokens.is_none() || m.output_tokens.is_none()),
                cache,
                meta.and_then(|m| m.cached_tokens).map(i64::try_from).transpose()?,
                meta.and_then(|m| m.turns).map(i64::try_from).transpose()?,
                meta.and_then(|m| m.cost_usd),
            ],
        )?;
        ensure!(written == 1, "task was superseded");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::safe_note_text;

    #[test]
    fn task_note_text_is_truncated_and_redacted() {
        assert_eq!(safe_note_text("  focus  ", 20), "focus");
        let truncated = safe_note_text(&"x".repeat(30), 20);
        assert!(truncated.starts_with(&"x".repeat(20)));
        assert!(truncated.len() <= 23);
        assert_eq!(
            safe_note_text("sk-abcdefghijklmnopqrstuvwxyz", 200),
            "[redacted]"
        );
    }
}
