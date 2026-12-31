//! Review lifecycle and persistent state, independent of how notifications are delivered.
//!
//! Entry statuses (per PR, per head commit):
//! queued → reviewing → reviewed → (awaiting_ci →) posted
//!                     ↘ retry (transient failure) → queued     ↘ failed (gave up; user notified)
//! Any of the above → direct_approved when the user approves from a notification.
//! Other: stale (new commit during review), closed, aborted, dry-run.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::Config;
use crate::forge::{split_key as parse_key, Forge, Pr, PrStatus};
use crate::i18n::{t, tf, NON_QUALITY_REASONS};
use crate::notify::Notifier;
use crate::record::{Entry, Note, PendingProgress, Round, StateData};
use crate::review::{self, trace, Verdict};
use crate::reviewer::Reviewer;
use crate::util::{self, now, truncate};
use crate::{error, info, paths, warn};

mod delivery;
pub(crate) mod linked;
mod tasks;
mod team;
use delivery::Stage;
pub(crate) use team::preview_rules;

/// Keep provider response bodies out of the persistent PR record and review
/// history. Preserve fixed host-generated Gemini hints and coarse error
/// categories so the UI can still show actionable causes without leaking
/// upstream payloads or credentials.
fn safe_persisted_error(text: &str) -> String {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let known_hint = [
        "api.native_gemini",
        "api.gemini_relay_rejected",
        "api.gemini_route",
        "api.openai_responses",
    ]
    .into_iter()
    .flat_map(|key| [t("zh-CN", key), t("en", key)])
    .find(|hint| !hint.is_empty() && text.contains(hint.as_str()));
    if let Some(code) = lower.split("http ").skip(1).find_map(|part| {
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        let code = digits.parse::<u16>().ok()?;
        (400..600).contains(&code).then_some(code)
    }) {
        return match known_hint {
            Some(hint) => format!("HTTP {code} · {hint}"),
            None => format!("HTTP {code}"),
        };
    }
    if lower.contains("cannot reach the api") {
        return "Cannot reach the API".into();
    }
    if lower.contains("api request")
        || lower.contains("api replied")
        || lower.contains("provider error")
    {
        if lower.contains("timed out") || lower.contains("timeout") {
            return "API request timed out".into();
        }
        return "Temporary model service failure".into();
    }
    if !crate::sensitive::detect(text).is_empty() {
        return "Sensitive error redacted".into();
    }
    truncate(text, 800)
}

/// An account's PRs, kept in memory and written to the database. Long operations (GitHub, Claude) never hold the
/// lock.
pub struct Store {
    account: String,
    conn: Mutex<rusqlite::Connection>,
    /// Each PR as last written, so a save writes only what changed.
    saved: Mutex<HashMap<String, String>>,
    data: Mutex<StateData>,
    pr_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    linked_delivery: Mutex<()>,
}

impl Store {
    /// Commit the PR snapshot and its task or delivery changes together. Do not hold locks during HTTP.
    fn entry_tx<T>(
        &self,
        key: &str,
        f: impl FnOnce(&rusqlite::Transaction<'_>, &mut Entry) -> Result<T>,
    ) -> Result<T> {
        let mut data = self.lock();
        let mut saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        anyhow::ensure!(
            crate::db::review(&tx, &self.account, key)?.as_ref() == saved.get(key),
            "review record changed in another worker"
        );
        let mut e = data.prs.get(key).cloned().unwrap_or_default();
        let value = f(&tx, &mut e)?;
        let text = serde_json::to_string(&e)?;
        crate::db::write_prs_in(&tx, &self.account, &[(key, &text)], &[])?;
        tx.commit()?;
        saved.insert(key.into(), text);
        data.prs.insert(key.into(), e);
        Ok(value)
    }

    /// The PRs of `account` in the database at `db` (the app's when `None`).
    pub fn open(db: Option<PathBuf>, account: &str) -> Result<Store> {
        let conn = crate::db::connect(&db.unwrap_or_else(crate::db::path))?;
        let raw = crate::db::load_raw(&conn, account)?;
        let mut prs = HashMap::new();
        let mut saved = HashMap::new();
        for (k, text) in raw {
            if let Ok(e) = crate::record::parse_entry(&text) {
                prs.insert(k.clone(), e);
                saved.insert(k, text);
            }
        }
        Ok(Store {
            account: account.to_string(),
            conn: Mutex::new(conn),
            saved: Mutex::new(saved),
            data: Mutex::new(StateData { prs }),
            pr_locks: Mutex::new(HashMap::new()),
            linked_delivery: Mutex::new(()),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, StateData> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read or modify one entry (created if missing).
    pub fn with<R>(&self, key: &str, f: impl FnOnce(&mut Entry) -> R) -> R {
        let mut d = self.lock();
        f(d.prs.entry(key.to_string()).or_default())
    }

    pub fn get(&self, key: &str) -> Option<Entry> {
        self.lock().prs.get(key).cloned()
    }

    pub fn keys(&self) -> Vec<String> {
        self.lock().prs.keys().cloned().collect()
    }

    /// Serialises publishing, direct approvals, withdrawals and changes of
    /// the queued revision for the same PR. Model calls never hold this lock.
    pub fn pr_lock(&self, key: &str) -> Arc<Mutex<()>> {
        self.pr_locks
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    /// A value kept next to the records (same database).
    pub fn value(&self, key: &str) -> Option<String> {
        crate::db::get(&self.conn.lock().unwrap_or_else(|e| e.into_inner()), key)
    }

    pub fn set_value(&self, key: &str, value: &str) {
        if let Err(e) = crate::db::set(
            &self.conn.lock().unwrap_or_else(|e| e.into_inner()),
            key,
            value,
        ) {
            warn!("saving {key} failed: {e:#}");
        }
    }

    pub fn save(&self) {
        if let Err(err) = self.try_save() {
            warn!("saving the records failed: {err:#}");
        }
    }

    pub(crate) fn run_key(&self, key: &str, sha: &str) -> String {
        let data = self.lock();
        let run_id = data.prs.get(key).map_or("", |e| e.run_id.as_str());
        self.run_key_for(key, sha, run_id)
    }

    pub(crate) fn run_key_for(&self, key: &str, sha: &str, run_id: &str) -> String {
        format!(
            "{}:{}:{key}:{sha}:{run_id}",
            self.account.len(),
            self.account
        )
    }

    pub(crate) fn try_save(&self) -> Result<()> {
        // Hold the lock while writing so a slower save can never overwrite a newer snapshot.
        let guard = self.lock();
        let mut saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        let now: HashMap<&str, String> = guard
            .prs
            .iter()
            .map(|(k, e)| (k.as_str(), serde_json::to_string(e).unwrap_or_default()))
            .collect();
        let changed: Vec<(&str, &str)> = now
            .iter()
            .filter(|(k, t)| saved.get(**k) != Some(*t))
            .map(|(k, t)| (*k, t.as_str()))
            .collect();
        let removed: Vec<&str> = saved
            .keys()
            .map(String::as_str)
            .filter(|k| !now.contains_key(k))
            .collect();
        if changed.is_empty() && removed.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for key in changed
            .iter()
            .map(|(k, _)| *k)
            .chain(removed.iter().copied())
        {
            anyhow::ensure!(
                crate::db::review(&tx, &self.account, key)?.as_ref() == saved.get(key),
                "review record changed in another worker"
            );
        }
        crate::db::write_prs_in(&tx, &self.account, &changed, &removed)?;
        tx.commit()?;
        *saved = now.into_iter().map(|(k, t)| (k.to_string(), t)).collect();
        Ok(())
    }
}

fn short(s: &str) -> &str {
    &s[..8.min(s.len())]
}

pub fn card_kind(event: &str, reasons: &[String]) -> &'static str {
    if event == "APPROVE" {
        "approve"
    } else if !reasons.is_empty()
        && reasons
            .iter()
            .all(|r| NON_QUALITY_REASONS.contains(&r.as_str()))
    {
        "ready"
    } else {
        "comment"
    }
}

/// Pause before trying again after an ordinary error, so a passing hiccup does not use up both attempts at once.
pub const RETRY_PAUSE_S: f64 = 60.0;

/// Maximum consecutive `HeadMoved` checkout retries before stopping instead of looping until the run deadline.
pub const HEAD_MOVED_MAX_RETRIES: u32 = 3;

/// Wait after the `n`th "out of quota" without a reset time: 15 minutes, doubling, at most 6 hours.
pub fn quota_backoff(n: u32) -> f64 {
    (900.0 * 2f64.powi(n.saturating_sub(1).min(10) as i32)).min(6.0 * 3600.0)
}

/// An engine that is signed out is tried again at least this often, so fixing the sign-in is noticed soon.
pub const SIGNIN_RETRY_MAX_S: f64 = 1800.0;

const RECALL: [&str; 7] = [
    "posted",
    "failed",
    "stale",
    "direct_approved",
    "aborted",
    "retry",
    "withdrawn",
];
/// Statuses that mean this commit needs no (new) review. "reviewed" = the verdict is being posted right now: the PR
/// is often still requested at that moment, and picking it up again reviewed the same commit twice.
pub(crate) const DONE_FOR_SHA: [&str; 9] = [
    "reviewed",
    "withdrawn",
    "posted",
    "failed",
    "awaiting_ci",
    "dry-run",
    "direct_approved",
    "aborted",
    "queued",
];

pub struct Engine {
    pub cfg: Config,
    pub store: Arc<Store>,
    pub me: String,
    pub forge: Arc<dyn Forge>,
    pub reviewer: Arc<dyn Reviewer>,
    pub notifier: Arc<dyn Notifier>,
}

impl Engine {
    fn lang(&self) -> &str {
        &self.cfg.language
    }

    // ------------------------------------------------------------ notifications

    /// Push the entry's current state to the notification channel. Returns whether it was delivered.
    pub fn refresh(&self, key: &str, st: Option<PrStatus>, fetch: bool) -> bool {
        let mut st = st;
        if st.is_none() && fetch {
            match parse_key(key).and_then(|(r, n)| self.forge.pr_status(&r, n)) {
                Ok(s) => st = Some(s),
                Err(e) => warn!("{key}: could not read PR status: {e}"),
            }
        }
        let mut e = match self.store.get(key) {
            Some(e) => e,
            None => return false,
        };
        if st.is_some() {
            e.last_pr_status = st.clone();
        }
        let shown = st.or_else(|| e.last_pr_status.clone());
        // Channels render the verdict as well as the notification text.
        // Only the local copy retains the disputed reports.
        self.prepare_notification(&mut e);
        let mut channels = e.channels.clone();
        let ok = match self.notifier.update(key, &e, shown.as_ref(), &mut channels) {
            Ok(ok) => ok,
            Err(err) => {
                warn!("{key}: notification failed: {err}");
                false
            }
        };
        // Write back only the fields the notifier and refresh own, so concurrent status changes are not lost.
        self.store.with(key, |cur| {
            cur.last_pr_status = e.last_pr_status.clone();
            cur.channels = channels;
        });
        self.store.save();
        ok
    }

    pub(crate) fn prepare_notification(&self, e: &mut Entry) {
        if let Some(v) = e.verdict.as_mut().filter(|v| v.meta.disputed) {
            v.summary = if e.event.as_deref() == Some("APPROVE")
                && !e.coverage_blocked
                && e.verdict_sha == e.sha
                && v.dispute_only()
            {
                t(self.lang(), "review.always_disputed")
            } else {
                v.unable_reason.clone()
            };
            v.findings.clear();
            v.meta.checks.clear();
        }
    }

    pub fn note(&self, key: &str, kind: &str, text: &str, link: Option<&str>) {
        self.store.with(key, |e| {
            e.note = Some(Note {
                kind: kind.into(),
                text: text.into(),
            });
            if let Some(l) = link {
                e.review_url = Some(l.into());
            }
        });
        self.refresh(key, None, true);
    }

    /// A whole round failed (signed out of GitHub, network…). At most once every 6 hours.
    pub fn alert(&self, text: &str) {
        self.send_alert(&tf(
            self.lang(),
            "note.system_failed",
            &[("err", &truncate(text, 400))],
        ));
    }

    /// The code host has been unreachable for `min` minutes in a row: say so in words, with the last error.
    pub fn alert_offline(&self, min: u64, last: &str) {
        self.send_alert(&tf(
            self.lang(),
            "note.offline",
            &[("min", &min.to_string()), ("err", &truncate(last, 300))],
        ));
    }

    /// GitHub has been rate limiting this account for `min` minutes in a row.
    pub fn alert_rate_limited(&self, min: u64, last: &str) {
        self.send_alert(&tf(
            self.lang(),
            "note.rate_limited",
            &[("min", &min.to_string()), ("err", &truncate(last, 300))],
        ));
    }

    /// At most one alert every six hours, whatever it says.
    fn send_alert(&self, text: &str) {
        let last = self
            .store
            .value("alert")
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["at"].as_f64())
            .unwrap_or(0.0);
        if now() - last < 6.0 * 3600.0 {
            return;
        }
        if self.cfg.dry_run {
            info!("[dry-run] alert: {}", truncate(text, 200));
            return;
        }
        self.store
            .set_value("alert", &serde_json::json!({"at": now()}).to_string());
        if let Err(e) = self.notifier.alert(text) {
            warn!("alert failed: {e}");
        }
    }

    fn stale_approve_note(&self, e: &Entry) -> String {
        if e.approve_ids.is_empty() {
            String::new()
        } else {
            format!("\n{}", t(self.lang(), "note.stale_approve"))
        }
    }

    // ------------------------------------------------------------ choosing work

    /// Whether `repo` is in the review scope (`[scope] repos` / `exclude_repos`, patterns like `owner/*`).
    pub fn allowed(&self, repo: &str) -> bool {
        let s = &self.cfg.scope;
        crate::config::selected(&s.repos, &s.exclude_repos, |p| {
            crate::config::repo_matches(p, repo, &self.me)
        })
    }

    /// Whether a request from `author` starts a review (`[scope] authors` / `exclude_authors`).
    pub fn author_allowed(&self, author: &str) -> bool {
        let s = &self.cfg.scope;
        crate::config::selected(&s.authors, &s.exclude_authors, |p| {
            crate::config::author_matches(p, author, &self.me)
        })
    }

    /// Verify the actual Git refs. An unchanged host base SHA can be stale.
    fn target_matches(&self, e: &Entry, pr: &Pr) -> Result<bool> {
        if e.base_ref.is_empty() || e.base_ref != pr.base {
            return Ok(false);
        }
        let Some(round) = e
            .rounds
            .iter()
            .rev()
            .find(|r| r.sha == pr.head && r.error.is_none() && r.run_id == e.run_id)
        else {
            return Ok(false);
        };
        match self.reviewer.current_merge_base(pr) {
            Ok(base) if base == round.merge_base => {}
            Ok(_) => return Ok(false),
            Err(err) if err.is::<crate::reviewer::HeadMoved>() => return Ok(false),
            Err(err) => return Err(err),
        }
        if !pr.base_sha.is_empty() && pr.base_sha != e.base_sha {
            self.store.with(&pr.key(), |current| {
                if current.matches_pr(pr) && current.base_sha == e.base_sha {
                    current.base_sha.clone_from(&pr.base_sha);
                }
            });
        }
        Ok(true)
    }

    /// PRs that need a review: you were asked to review them, or you reviewed them and new commits arrived.
    pub fn collect_todo(&self) -> Result<Vec<Pr>> {
        let mut cands: Vec<(String, (String, u64))> = vec![];
        for (r, n) in self.forge.requested_prs(self.cfg.scope.team_requests)? {
            cands.push((format!("{r}#{n}"), (r, n)));
        }
        let horizon = now() - self.cfg.review.rereview_days * 86400.0;
        {
            let d = self.store.lock();
            for (key, e) in &d.prs {
                // reviewed_at too: a review whose comments went up while it waited for CI and then went stale on a new
                // commit has no posted_at, and GitHub dropped the review request when the comments went up, so without
                // it nothing would bring the new commit back (one PR sat 17 minutes).
                let recent = e.posted_at > horizon
                    || e.reviewed_at > horizon
                    || (matches!(e.status.as_str(), "failed" | "retry") && e.queued_at > horizon)
                    || !e.approve_ids.is_empty();
                if ((RECALL.contains(&e.status.as_str()) && recent)
                    || (e.status == "queued" && e.debounce_until > 0.))
                    && !cands.iter().any(|(k, _)| k == key)
                {
                    if let Ok(rn) = parse_key(key) {
                        cands.push((key.clone(), rn));
                    }
                }
            }
        }
        let mut todo = vec![];
        for (key, (r, n)) in cands {
            if self.store.get(&key).is_some_and(|e| e.linked.is_some()) {
                continue;
            }
            if !self.allowed(&r) {
                continue;
            }
            let pr = match self.forge.fetch_pr(&r, n) {
                Ok(p) => p,
                Err(e) => {
                    warn!("{key}: could not read PR: {e}");
                    continue;
                }
            };
            let e = self.store.get(&key).unwrap_or_default();
            if pr.state != "open" {
                if self.store.get(&key).is_some() {
                    self.store.with(&key, |e| e.mark_closed());
                }
                continue;
            }
            if !self.author_allowed(&pr.author) {
                continue; // [scope] authors: not reviewed automatically (a PR handed over by hand still is)
            }
            if pr.draft {
                if e.draft_sha != pr.head {
                    info!("{key} is a draft, skipping");
                }
                self.store.with(&key, |e| {
                    e.draft_sha = pr.head.clone();
                    e.title = pr.title.clone();
                });
                continue;
            }
            let same = e.matches_pr(&pr);
            if same
                && e.status == "posted"
                && !e.base_ref.is_empty()
                && !pr.base_sha.is_empty()
                && e.base_sha != pr.base_sha
            {
                match self.target_matches(&e, &pr) {
                    Ok(true) => continue,
                    Err(err) => {
                        warn!("{key}: cannot check the new target: {err:#}");
                        continue;
                    }
                    Ok(false) => {
                        self.store.with(&key, |current| {
                            if current.matches_pr(&pr)
                                && current.status == "posted"
                                && current.base_sha == e.base_sha
                            {
                                current.status = "stale".into();
                            }
                        });
                        todo.push(pr);
                        continue;
                    }
                }
            }
            if same && e.status == "reviewing" {
                // A crashed review may be reclaimed after its deadline and a cleanup grace period.
                // Legacy entries without a run used a separate timeout for each model.
                let deadline = self.store.run_deadline(&e.run_id)?.unwrap_or_else(|| {
                    let units: usize = self
                        .cfg
                        .enabled_engines()
                        .iter()
                        .map(|e| crate::reviewer::draw::pool_of(&self.cfg, e).len())
                        .sum();
                    // an engine picked by hand for this commit runs too, switched on or not, with its whole pool plus the
                    // picked model (which may sit outside the pool); counting it twice only waits a little longer
                    let picked = e.pick.as_ref().filter(|p| p.sha == pr.head).map_or(0, |p| {
                        crate::reviewer::draw::pool_of(&self.cfg, &p.engine).len() + 1
                    });
                    let runs = (units + picked).max(1) as f64;
                    let timeout_min = self.cfg.for_repo(&pr.repo, &self.me).review.timeout_min;
                    e.started_at + runs * timeout_min * 60.0
                });
                if now() < deadline + 600.0 {
                    continue;
                }
            } else if same && e.status == "queued" && e.debounce_until > 0. {
                if now() < e.debounce_until {
                    continue;
                }
            } else if same && (DONE_FOR_SHA.contains(&e.status.as_str()) || e.waiting()) {
                continue;
            }
            if !same && ["posted", "direct_approved", "aborted"].contains(&e.status.as_str()) {
                info!(
                    "{key} has a new commit {}, reviewing again",
                    &pr.head[..8.min(pr.head.len())]
                );
            }
            todo.push(pr);
        }
        Ok(todo)
    }

    // ------------------------------------------------------------ reviewing

    pub fn review_one(&self, pr: &Pr) {
        self.start_review(pr, false);
    }

    /// Claim a queue entry and set its revision in one critical section.
    /// A notification may take long enough for a newer push to supersede it.
    pub(crate) fn start_review(&self, pr: &Pr, from_queue: bool) -> bool {
        let started_at = std::time::Instant::now();
        let key = pr.key();
        let (run, attempts) = match self.claim_run(pr, from_queue) {
            Ok(Some(claim)) => claim,
            Ok(None) => return false,
            Err(err) => {
                error!("{key}: could not persist review start: {err:#}");
                return false;
            }
        };
        let mut scoped = pr.clone();
        scoped.run_key = Some(self.store.run_key_for(&key, &pr.head, &run.id));
        let pr = &scoped;
        if from_queue {
            self.refresh(&key, None, false);
            if !self.store.with(&key, |e| {
                e.status == "reviewing" && e.run_id == run.id && e.matches_pr(pr) && !e.aborted
            }) {
                return false;
            }
        }
        info!(
            "reviewing {key} @{} (attempt {attempts})",
            &pr.head[..8.min(pr.head.len())]
        );
        trace::emit(pr, "review.start", || {
            let repo_cfg = self.cfg.for_repo(&pr.repo, &self.me);
            json!({
                "attempt": attempts, "dry_run": self.cfg.dry_run,
                "profile": repo_cfg.active_profile,
                "timeout_min": repo_cfg.review.timeout_min
            })
        });
        let comment = run.time_left().ok().and_then(|_| {
            self.start_progress(pr).unwrap_or_else(|err| {
                warn!("{key}: could not announce review: {err}");
                None
            })
        });
        self.run_review(pr, attempts, &run);
        if let Some(id) = comment {
            if let Err(err) = self.finish_progress(pr, Some(id)) {
                warn!("{key}: could not update review progress: {err}");
            }
        }
        trace::emit(pr, "review.end", || {
            json!({
                "attempt": attempts, "elapsed_ms": started_at.elapsed().as_millis(),
                "status": self.store.get(&key).map(|e| e.status)
            })
        });
        true
    }

    fn start_progress(&self, pr: &Pr) -> Result<Option<u64>> {
        if self
            .store
            .get(&pr.key())
            .is_some_and(|e| e.linked.is_some())
            || !self.cfg.review.progress_comment
            || self.cfg.dry_run
            || pr.state != "open"
            || pr.draft
            || !self.allowed(&pr.repo)
        {
            return Ok(None);
        }
        let key = pr.key();
        let current = self.forge.find_progress(pr, &self.me)?;
        // A restarted worker may be resuming a review whose announcement was edited manually.
        if let Some((_, body)) = &current {
            let changed = self.store.with(&key, |e| {
                e.pending_progress
                    .as_ref()
                    .is_some_and(|p| p.start_text != *body)
            });
            if changed {
                self.clear_progress(&key);
                return Ok(None);
            }
        }
        let id = current.map(|(id, _)| id);
        let at = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S %:z")
            .to_string();
        let text = tf(
            self.lang(),
            "progress.started",
            &[("sha", short(&pr.head)), ("at", &at)],
        );
        // Record the intent first: even a lost POST response can be reconciled by reading the PR.
        self.store.with(&key, |e| {
            e.pending_progress = Some(PendingProgress {
                sha: pr.head.clone(),
                start_text: text.clone(),
            });
        });
        self.store.try_save()?;
        let written = self.forge.progress_comment(pr, id, &text)?;
        if written.is_none() {
            self.clear_progress(&key);
        }
        Ok(written)
    }

    fn clear_progress(&self, key: &str) {
        self.store.with(key, |e| e.pending_progress = None);
        self.store.save();
    }

    /// Both the worker and crash recovery must check for manual edits and later announcements.
    fn finish_progress(&self, pr: &Pr, expected_id: Option<u64>) -> Result<()> {
        let key = pr.key();
        let Some(pending) = self.store.with(&key, |e| e.pending_progress.clone()) else {
            return Ok(());
        };
        let current = self.forge.find_progress(pr, &self.me)?;
        let Some((id, _)) = current.filter(|(id, body)| {
            expected_id.is_none_or(|expected| expected == *id) && *body == pending.start_text
        }) else {
            self.clear_progress(&key);
            return Ok(());
        };
        let sha = pending.sha.as_str();
        let message = self.store.with(&key, |e| {
            if e.sha != sha {
                return "progress.stopped";
            }
            match e.status.as_str() {
                "posted" => "progress.posted",
                "reviewed" | "awaiting_ci" => "progress.reviewed",
                "direct_approved" => "progress.direct",
                "retry" => "progress.retry",
                "failed" => "progress.failed",
                _ => "progress.stopped",
            }
        });
        let text = tf(self.lang(), message, &[("sha", short(sha))]);
        self.forge.progress_comment(pr, Some(id), &text)?;
        self.clear_progress(&key);
        Ok(())
    }

    /// The daemon holds this PR while repairing an interrupted edit.
    pub(crate) fn recover_progress(&self, key: &str) -> Result<()> {
        let (repo, number) = parse_key(key)?;
        if self.cfg.dry_run || !self.cfg.review.progress_comment || !self.allowed(&repo) {
            return Ok(());
        }
        let pr = self.forge.fetch_pr(&repo, number)?;
        self.finish_progress(&pr, None)
    }

    fn run_review(&self, pr: &Pr, attempts: u32, run: &tasks::Run) {
        let run_id = run.id.as_str();
        let key = pr.key();
        let tracking_key = pr.tracking_key();
        let _scope = util::track_in_process(&tracking_key);
        let aborted = || {
            util::stop_requested(&tracking_key)
                || self
                    .store
                    .get(&key)
                    .is_none_or(|e| e.aborted || e.run_id != run_id)
        };
        let mut wt = None;
        // Engine runs that gave no verdict (the first engine, when the fallback took over): each leaves a round.
        let mut failed: Vec<crate::reviewer::Failed> = Vec::new();
        // the commit this review built on, when it looked only at what changed since
        let mut since: Option<String> = None;
        let mut merge_base = String::new();
        let mut linked_facts = Vec::new();
        let result: Result<Verdict> = (|| {
            if aborted() {
                anyhow::bail!("aborted");
            }
            run.time_left()?;
            // a newer commit of a PR reviewed before: when the change since then is small, the engine looks at that
            // and checks the earlier findings, instead of reading the whole PR again
            let entry = self.store.get(&key).unwrap_or_default();
            if let Some(group) = &entry.linked {
                self.linked_checkout(group)
                    .map_err(review::CoverageFailure::from)?;
            }
            let before = entry.reviewed_before(&pr.head);
            let checkout_started = std::time::Instant::now();
            let repo_cfg = self.cfg.for_repo(&pr.repo, &self.me);
            let (w, ctx) = self.reviewer.checkout(
                pr,
                before
                    .filter(|_| {
                        entry.linked.is_none()
                            && !repo_cfg.review.required_checks(&pr.repo, &self.me)
                            && !repo_cfg
                                .review
                                .quality_for(&pr.repo)
                                .is_some_and(|q| q.formal())
                            && repo_cfg.review.orchestration.callers != crate::config::Callers::On
                            && !repo_cfg.review.orchestration.deletion_checks
                    })
                    .filter(|r| r.base_ref == pr.base)
                    .map(|r| crate::reviewer::ReviewPoint {
                        head: &r.sha,
                        merge_base: &r.merge_base,
                    }),
            )?;
            wt = Some(w.clone());
            if let Some(g) = &entry.linked {
                linked_facts = linked::evidence(g, &ctx);
            }
            merge_base = std::fs::read_to_string(ctx.join("merge_base.txt"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            let open = entry.open_issues(&pr.base, &merge_base);
            // Only checkout can grant incremental coverage. Full reviews, including
            // same-head retries, must still account for every compatible open ID.
            let compatible = before.filter(|r| {
                (r.base_ref.is_empty() || r.base_ref == pr.base)
                    && (r.merge_base.is_empty() || r.merge_base == merge_base)
            });
            if ctx.join(review::INCREMENTAL_PATCH).exists() {
                let base = compatible
                    .filter(|r| !r.merge_base.is_empty() && r.base_ref == pr.base)
                    .ok_or_else(|| {
                        review::CoverageFailure("invalid incremental baseline".into())
                    })?;
                since = Some(base.sha.clone());
            }
            let history = review::Previous {
                sha: since.clone().unwrap_or_default(),
                summary: compatible.map(|r| r.summary.clone()).unwrap_or_default(),
                findings: open.findings,
                ..Default::default()
            };
            if (since.is_some() || !history.findings.is_empty()) && !history.write(&ctx) {
                return Err(review::CoverageFailure("cannot write review history".into()).into());
            }
            drop(entry);
            trace::emit(pr, "review.context", || {
                json!({
                    "elapsed_ms": checkout_started.elapsed().as_millis(),
                    "merge_base": merge_base, "since": since,
                    "previous_findings": history.findings.len(),
                    "diff_bytes": fs::metadata(ctx.join("diff.patch")).ok().map(|m| m.len()),
                    "incremental_bytes": fs::metadata(ctx.join(review::INCREMENTAL_PATCH)).ok().map(|m| m.len())
                })
            });
            if aborted() {
                anyhow::bail!("aborted");
            }
            let discussion = self.forge.discussion(pr).ok();
            let disc = discussion.as_deref().unwrap_or_default();
            // an engine picked by hand for this commit goes first
            let cfg = match self
                .store
                .get(&key)
                .and_then(|e| e.pick)
                .filter(|p| p.sha == pr.head)
            {
                Some(p) => {
                    info!("{key}: {} picked for this review", p.engine);
                    crate::reviewer::registry::with_pick(&repo_cfg, &p.engine, &p.model)
                }
                None => repo_cfg.clone(),
            };
            // the window shows which engine and model are at it
            let started = |name: &str, model: &str| {
                trace::emit(
                    pr,
                    "engine.start",
                    || json!({"engine": name, "model": model}),
                );
                self.store.with(&key, |e| {
                    if e.run_id == run_id {
                        e.running = Some((name.to_string(), model.to_string()));
                    }
                });
                self.store.save();
            };
            let mut v = {
                let phase = run
                    .prepare(pr, &ctx, &merge_base, &history, &cfg, discussion.as_deref())
                    .map_err(tasks::block)?;
                let mut ask = |phase: tasks::Phase, text: &str| {
                    run.execute(phase, text, &cfg, |limited| {
                        if aborted() {
                            anyhow::bail!("aborted");
                        }
                        let prior_failures = failed.len();
                        let asked = team::Pass {
                            engine: self,
                            run,
                            phase,
                            cfg: limited,
                            pr,
                            wt: &w,
                            ctx: &ctx,
                            discussion: text,
                            history: &history,
                        }
                        .ask(&mut failed, &started);
                        let running = self.store.with(&key, |e| {
                            (e.run_id == run_id).then(|| e.running.take()).flatten()
                        });
                        let mut v = asked?;
                        v.meta.partial_usage |= failed.len() > prior_failures;
                        if let Err(err) = review::reconcile(
                            &mut v,
                            &history.findings,
                            |id| open.published.contains(id),
                            self.lang() == "en",
                        ) {
                            // The router got a verdict, so only earlier failures are on record.
                            let coverage_gap = v.meta.has_coverage_gap();
                            let (engine, model) = running.unzip();
                            failed.push(crate::reviewer::Failed {
                                engine: engine.unwrap_or(v.meta.engine),
                                // An engine using its default may report the model only in the verdict.
                                model: model.filter(|m| !m.is_empty()).unwrap_or(v.meta.model),
                                error: format!("{err:#}"),
                            });
                            if coverage_gap {
                                return Err(review::CoverageFailure(format!("{err:#}")).into());
                            }
                            return Err(err);
                        }
                        if let Some(q) = limited
                            .review
                            .quality_for(&pr.repo)
                            .filter(|q| q.use_lessons && q.formal())
                        {
                            let files = crate::reviewer::load_patch(&ctx)
                                .map_err(review::CoverageFailure::from)?;
                            crate::feedback::stamp(&q.for_pr(pr.number), &files, &mut v);
                        }
                        Ok(v)
                    })
                };
                let mut v = ask(phase, disc)?;
                // A mandatory evidence gap already prevents publication.
                // Replaying the whole team on new comments cannot repair it.
                if !aborted() && !v.meta.has_coverage_gap() && !v.findings.is_empty() {
                    if let Ok(latest) = self.forge.discussion(pr) {
                        if latest != disc && !latest.is_empty() {
                            if phase == tasks::Phase::Discussion {
                                return Err(tasks::Stale(t(
                                    self.lang(),
                                    "review.snapshot_changed",
                                ))
                                .into());
                            }
                            trace::emit(
                                pr,
                                "review.discussion_changed",
                                || json!({"before_bytes":disc.len(),"after_bytes":latest.len()}),
                            );
                            // A budget hold can occur before the recheck starts.
                            // Keep the first pass for inspection only. Never
                            // publish it or treat its resolutions as current.
                            let retained = run.initial_findings_notice();
                            // Clean assignments are reused. Allow for a faster second
                            // pass over the others, but don't launch it with only a
                            // fraction of the time it needs.
                            let work = run
                                .recheck_work(cfg.review.orchestration.parallel_per_pr)
                                .map_err(tasks::block)?
                                .unwrap_or(std::time::Duration::from_secs(v.meta.duration_s));
                            let minimum = (work / 2).max(std::time::Duration::from_secs(15));
                            let recheck = run.time_left().and_then(|left| {
                                if left < minimum {
                                    let reason = if self.lang() == "en" {
                                        "Not enough time left to recheck the discussion."
                                    } else {
                                        "剩余时间不足，已跳过讨论复查。"
                                    };
                                    return Err(tasks::Hold(reason.into()).into());
                                }
                                ask(tasks::Phase::Discussion, &latest)
                            });
                            match recheck {
                                Ok(mut updated) => {
                                    if updated.partial() && updated.findings.is_empty() {
                                        updated.add_verification_notes(&v.verification_notes);
                                        updated.findings = v.findings;
                                        updated.summary = format!("{retained}\n{}", v.summary);
                                        updated.resolved.clear();
                                        updated.require_manual(retained.into());
                                    }
                                    updated.meta.duration_s =
                                        updated.meta.duration_s.saturating_add(v.meta.duration_s);
                                    v = updated;
                                }
                                Err(err) if err.is::<tasks::Hold>() => {
                                    v.require_manual(format!("{retained}\n{err}"));
                                    v.summary = format!("{retained}\n{}", v.summary);
                                    v.resolved.clear();
                                    v.meta.partial_usage = true;
                                }
                                Err(err) => return Err(err),
                            }
                        }
                    }
                }
                v
            };
            v.meta.since = since.clone().unwrap_or_default();
            v.meta.native_gemini_required = run.protocols.rejected();
            trace::emit(pr, "review.verdict", || trace::verdict(&v));
            if aborted() {
                anyhow::bail!("aborted");
            }
            Ok(v)
        })();
        if let Some(w) = &wt {
            self.reviewer.cleanup(pr, w);
        }
        match run.current() {
            Ok(true) => {}
            Ok(false) => {
                info!("{key}: ignoring a result from a retired review run");
                return;
            }
            Err(err) => {
                error!("{key}: cannot check ownership of the review: {err:#}");
                return;
            }
        }
        let result = run.enforce_deadline(result);
        match result {
            Ok(v) => {
                info!(
                    "{key}: {} finding(s), approve_recommended={}, {}s",
                    v.findings.len(),
                    v.approve_recommended,
                    v.meta.duration_s
                );
                // A list vote can accompany a disputed review. Keep the
                // round partial so it cannot close issues or confer coverage.
                let incomplete = v.meta.has_coverage_gap()
                    && !(v.allows_dispute_vote(&self.cfg, pr, &self.me)
                        && self.store.get(&key).is_some_and(|e| e.linked.is_none()));
                let manual = incomplete.then(|| {
                    if v.unable_reason.is_empty() {
                        t(self.lang(), "reason.unseen")
                    } else {
                        v.unable_reason.clone()
                    }
                });
                let kept = run.commit(&key, |e| {
                    if !e.matches_pr(pr) || e.run_id != run_id || e.aborted {
                        return false; // a newer commit was queued while we reviewed this one
                    }
                    for f in &failed {
                        e.record_failure(
                            &pr.head,
                            &f.engine,
                            &f.model,
                            &safe_persisted_error(&f.error),
                        );
                    }
                    e.push_round(Round {
                        run_id: run_id.into(),
                        sha: pr.head.clone(),
                        merge_base,
                        base_ref: pr.base.clone(),
                        at: now(),
                        engine: v.meta.engine.clone(),
                        model: v.meta.model.clone(),
                        summary: v.summary.clone(),
                        verification_notes: v.verification_notes.clone(),
                        findings: v.findings.clone(),
                        resolved: v.resolved.clone(),
                        unseen: v.meta.unseen.clone(),
                        unseen_minor: v.meta.unseen_minor.clone(),
                        unable: v.partial(),
                        since: v.meta.since.clone(),
                        duration_s: Some(v.meta.duration_s),
                        input_tokens: v.meta.input_tokens,
                        cached_tokens: v.meta.cached_tokens,
                        output_tokens: v.meta.output_tokens,
                        partial_usage: v.meta.partial_usage,
                        ..Default::default()
                    });
                    e.coverage_blocked = incomplete;
                    if let Some(g) = e.linked.as_mut() {
                        g.facts = linked_facts;
                        g.edges.clear();
                    }
                    e.verdict = Some(v);
                    e.verdict_sha = pr.head.clone();
                    e.waits = 0;
                    e.head_moved_retries = 0;
                    e.retry_at = 0.0;
                    e.error = manual.clone();
                    if e.note.as_ref().is_some_and(|n| n.kind == "wait") {
                        e.note = None;
                    }
                    e.status = if incomplete { "failed" } else { "reviewed" }.into();
                    e.reviewed_at = now();
                    true
                });
                let kept = match kept {
                    Ok(kept) => kept,
                    Err(err) => {
                        error!("{key}: could not persist the verdict: {err:#}");
                        return;
                    }
                };
                if !kept {
                    info!(
                        "{key}: superseded by a newer commit during review; verdict for {} dropped",
                        short(&pr.head)
                    );
                    return;
                }
                if let Some(msg) = manual {
                    // A second model would receive the same opaque patch. Keep
                    // the findings locally and request manual inspection once.
                    self.coverage_hold(pr, &msg);
                    return;
                }
            }
            Err(err) => {
                if self
                    .store
                    .get(&key)
                    .is_some_and(|e| !e.matches_pr(pr) || e.run_id != run_id)
                {
                    info!(
                        "{key}: review of {} ended ({err:#}) after a newer commit was queued",
                        short(&pr.head)
                    );
                    return;
                }
                if aborted() {
                    self.store.with(&key, |e| {
                        if e.status != "direct_approved" {
                            e.status = "aborted".into();
                        }
                    });
                    info!("{key}: review stopped (approved directly)");
                    self.store.save();
                    return;
                }
                if err.is::<crate::reviewer::HeadMoved>() {
                    // Check whether the host already moved on (or closed the PR)
                    // before retrying the same revision.
                    let refreshed = self.forge.fetch_pr(&pr.repo, pr.number).ok();
                    let closed = refreshed.as_ref().is_some_and(|p| p.state != "open");
                    let host_moved = refreshed
                        .as_ref()
                        .is_some_and(|p| p.head != pr.head || p.base != pr.base);
                    if closed {
                        let _ = run.commit(&key, |e| {
                            if e.matches_pr(pr) && e.run_id == run_id && !e.aborted {
                                e.mark_closed();
                            }
                        });
                        info!("{key}: PR closed while head changed during checkout");
                        return;
                    }
                    let repo_cfg = self.cfg.for_repo(&pr.repo, &self.me);
                    let primary = self.reviewer.primary(&repo_cfg, pr);
                    let msg = t(self.lang(), "review.head_moved");
                    let outcome = run.commit(&key, |e| {
                        if !e.matches_pr(pr) || e.run_id != run_id || e.aborted {
                            return None;
                        }
                        if host_moved {
                            e.head_moved_retries = 0;
                            e.attempts = e.attempts.saturating_sub(1);
                            e.status = "retry".into();
                            e.retry_at = (now() + RETRY_PAUSE_S).min(run.deadline);
                            e.error = None;
                            return Some((false, 0));
                        }
                        e.head_moved_retries = e.head_moved_retries.saturating_add(1);
                        let tries = e.head_moved_retries;
                        if tries < HEAD_MOVED_MAX_RETRIES && now() + RETRY_PAUSE_S < run.deadline {
                            e.attempts = e.attempts.saturating_sub(1);
                            e.status = "retry".into();
                            e.retry_at = now() + RETRY_PAUSE_S;
                            e.error = None;
                            Some((false, tries))
                        } else {
                            e.coverage_blocked = true;
                            e.status = "failed".into();
                            e.error = Some(msg.clone());
                            e.record_failure(&pr.head, &primary.engine, &primary.model, &msg);
                            Some((true, tries))
                        }
                    });
                    match outcome {
                        Ok(Some((true, tries))) => {
                            error!(
                                "{key}: PR head still disagrees after {tries} attempt(s): {msg}"
                            );
                            self.coverage_hold(pr, &msg);
                        }
                        Ok(Some((false, 0))) => {
                            info!("{key}: PR head changed during checkout, waiting for fresh metadata");
                        }
                        Ok(Some((false, tries))) => {
                            info!(
                                "{key}: PR head changed during checkout ({tries}/{HEAD_MOVED_MAX_RETRIES}), waiting for fresh metadata"
                            );
                        }
                        Ok(None) => {}
                        Err(err) => error!("{key}: could not persist head-moved retry: {err:#}"),
                    }
                    return;
                }
                let text = format!("{err:#}");
                // The model service is down. Finished tasks are kept, so wait and
                // resume this run without using up an attempt or adding a round.
                let service_retry_at = err
                    .downcast_ref::<crate::reviewer::TransientService>()
                    .and_then(|service| service.retry_at)
                    .filter(|at| *at > now());
                let pause = match service_retry_at {
                    Some(at) if at < run.deadline => Some((at - now()).max(0.)),
                    Some(_) => None,
                    None => err
                        .is::<crate::reviewer::TransientService>()
                        .then(|| run.outage_pause())
                        .flatten(),
                };
                // Saved work for other inputs is discarded with its run. A linked
                // group still needs a person.
                let restart = err.is::<tasks::Stale>()
                    && self.store.get(&key).is_some_and(|e| e.linked.is_none())
                    && run.may_restart().unwrap_or(false);
                if pause.is_some() || restart {
                    let kept = run.commit(&key, |e| {
                        if !e.matches_pr(pr) || e.aborted {
                            return;
                        }
                        e.status = "retry".into();
                        if let Some(pause) = pause {
                            // Never let a later failure approve this unfinished review.
                            e.coverage_blocked = true;
                            e.attempts = e.attempts.saturating_sub(1);
                            // Not a quota or sign-in wait.
                            e.waits = 0;
                            e.retry_at = service_retry_at
                                .filter(|at| *at < run.deadline)
                                .unwrap_or_else(|| now() + pause);
                            e.error = Some(safe_persisted_error(&text));
                        } else {
                            e.run_id.clear();
                            e.attempts = 0;
                            e.retry_at = 0.;
                            e.error = None;
                        }
                    });
                    match kept {
                        Ok(()) if restart => {
                            info!("{key}: review inputs changed, starting a new review")
                        }
                        Ok(()) => warn!("{key}: {text}; resuming the review later"),
                        Err(err) => error!("{key}: could not persist the retry: {err:#}"),
                    }
                    return;
                }
                error!("{key}: review failed: {text}");
                // A coverage error can contain arbitrary changed paths. A file
                // called quota.rs must not send this PR into unlimited backoff.
                let hold = err.is::<tasks::Hold>()
                    || err.is::<tasks::Stale>()
                    || err.is::<crate::reviewer::TransientService>();
                let coverage_failure = hold || err.is::<review::CoverageFailure>();
                let trouble = if coverage_failure {
                    crate::reviewer::Trouble::Other
                } else {
                    crate::reviewer::classify(&text, now())
                };
                trace::emit(pr, "review.error", || {
                    json!({
                        "category": format!("{trouble:?}"), "failed_engines": failed.len(),
                        "attempt": attempts
                    })
                });
                // Every failed review leaves a round: per engine that ran, or, when none got to run (the checkout
                // failed), one for the engine that would have.
                let repo_cfg = self.cfg.for_repo(&pr.repo, &self.me);
                if failed.is_empty() {
                    let primary = self.reviewer.primary(&repo_cfg, pr);
                    failed.push(crate::reviewer::Failed {
                        engine: primary.engine,
                        model: primary.model,
                        error: text.clone(),
                    });
                }
                let outcome = run.commit(&key, |e| {
                    if !e.matches_pr(pr) || e.run_id != run_id || e.aborted {
                        return None;
                    }
                    e.coverage_blocked |=
                        coverage_failure || repo_cfg.review.required_checks(&pr.repo, &self.me);
                    for f in &failed {
                        e.record_failure(
                            &pr.head,
                            &f.engine,
                            &f.model,
                            &safe_persisted_error(&f.error),
                        );
                    }
                    e.error = Some(safe_persisted_error(&text));
                    let (gave_up, first_wait) =
                        if let crate::reviewer::Trouble::Quota { until } = trouble {
                            // The engine will work again by itself: wait for it, without using up an attempt.
                            e.attempts = e.attempts.saturating_sub(1);
                            e.waits += 1;
                            e.retry_at = until.unwrap_or_else(|| now() + quota_backoff(e.waits));
                            e.status = "retry".into();
                            (false, e.waits == 1)
                        } else if trouble == crate::reviewer::Trouble::Unavailable {
                            // Signed out or not installed: nothing wrong with this PR, and every PR fails the same way
                            // until the user fixes the engine. Wait like for a quota, checking often enough that a fixed
                            // sign-in is picked up within half an hour.
                            e.attempts = e.attempts.saturating_sub(1);
                            e.waits += 1;
                            e.retry_at = now() + quota_backoff(e.waits).min(SIGNIN_RETRY_MAX_S);
                            e.status = "retry".into();
                            (false, e.waits == 1)
                        } else if hold || e.attempts >= self.cfg.review.max_attempts {
                            e.status = "failed".into();
                            (true, false)
                        } else {
                            e.retry_at = now() + RETRY_PAUSE_S;
                            e.status = "retry".into();
                            (false, false)
                        };
                    if e.status == "retry" {
                        e.retry_at = e.retry_at.min(run.deadline);
                    }
                    Some((
                        gave_up,
                        first_wait,
                        e.coverage_blocked,
                        self.stale_approve_note(e),
                    ))
                });
                let (gave_up, first_wait, coverage_blocked, note) = match outcome {
                    Ok(Some(outcome)) => outcome,
                    Ok(None) => return,
                    Err(err) => {
                        error!("{key}: could not persist review failure: {err:#}");
                        return;
                    }
                };
                if first_wait {
                    let id = &failed[0].engine;
                    let sep = if self.lang() == "en" { ", " } else { "、" };
                    let mut names: Vec<String> = failed
                        .iter()
                        .map(|f| crate::reviewer::registry::display_name(&f.engine))
                        .collect();
                    names.dedup();
                    let engine = names.join(sep);
                    let until = self.store.get(&key).map(|e| e.retry_at).unwrap_or_default();
                    let msg = if trouble == crate::reviewer::Trouble::Unavailable {
                        tf(
                            self.lang(),
                            "note.signin_wait",
                            &[
                                ("engine", &engine),
                                (
                                    "fix",
                                    &crate::reviewer::registry::signin_fix(self.lang(), id),
                                ),
                            ],
                        )
                    } else {
                        tf(
                            self.lang(),
                            "note.quota_wait",
                            &[("engine", &engine), ("at", &util::clock(until))],
                        )
                    };
                    self.note(&key, "wait", &msg, None);
                }
                if gave_up
                    && !coverage_blocked
                    && !self.cfg.dry_run
                    && self.store.get(&key).is_some_and(|e| e.linked.is_none())
                    && review::always_approve(&self.cfg, pr, &self.me)
                {
                    // on the always-approve list: approve even though the review did not finish
                    let safe_err = safe_persisted_error(&text);
                    match self.approve_without_review(pr, &safe_err, &merge_base) {
                        Ok(()) => return,
                        Err(e) => {
                            warn!("{key}: approving from the always-approve list failed: {e:#}")
                        }
                    }
                }
                if gave_up {
                    let msg = if self.delivery_uncertain(&key, &pr.head) {
                        t(self.lang(), "note.delivery_unknown")
                    } else {
                        tf(
                            self.lang(),
                            "note.review_failed",
                            &[
                                ("n", &attempts.to_string()),
                                ("err", &truncate(&safe_persisted_error(&text), 400)),
                            ],
                        )
                    };
                    if coverage_blocked {
                        self.coverage_hold(pr, &msg);
                    } else {
                        self.note(&key, "manual", &(msg + &note), None);
                    }
                }
                return;
            }
        }
        if self.store.get(&key).is_some_and(|e| {
            e.linked.is_none() && e.status == "reviewed" && e.run_id == run_id && !e.aborted
        }) {
            self.finish_safe(&key);
        }
    }

    /// Post the verdict. Failures keep the verdict for the next round; after max_attempts the user is told.
    pub fn finish_safe(&self, key: &str) {
        let lock = self.store.pr_lock(key);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let e = match self.store.get(key) {
            Some(e) => e,
            None => return,
        };
        if e.linked.as_ref().is_some_and(|g| g.state != "ready")
            || e.aborted
            || !["reviewed", "awaiting_ci"].contains(&e.status.as_str())
        {
            return; // approved directly, already posted by another thread, superseded, ...
        }
        // Legacy saved verdicts have no run identity. Bind the exact round before
        // taking the snapshot used for post-error and supersession checks.
        let e = if e.run_id.is_empty() && self.forge.review_endpoint().is_some() {
            self.store.with(key, |entry| {
                entry.ensure_run_id();
                entry.clone()
            })
        } else {
            e
        };
        match self.finish(key) {
            Ok(()) => self.store.with(key, |current| {
                if current.run_id == e.run_id && current.status != "failed" {
                    current.error = None;
                }
            }),
            Err(err) => {
                if self.store.get(key).is_none_or(|current| {
                    current.run_id != e.run_id
                        || !matches!(current.status.as_str(), "reviewed" | "awaiting_ci")
                }) {
                    self.store.save();
                    return;
                }
                let safe_err = safe_persisted_error(&format!("{err:#}"));
                let (n, give_up, note) = self.store.with(key, |e| {
                    e.post_attempts += 1;
                    e.error = Some(safe_err.clone());
                    let give_up = e.post_attempts >= self.cfg.review.max_attempts
                        || err
                            .downcast_ref::<crate::forge::Rejection>()
                            .is_some_and(|r| *r != crate::forge::Rejection::RetryLater)
                        || err.is::<delivery::AlreadySubmitted>();
                    if give_up {
                        e.status = "failed".into();
                    }
                    (e.post_attempts, give_up, self.stale_approve_note(e))
                });
                warn!("{key}: posting failed (attempt {n}): {err:#}");
                if give_up {
                    let msg = if err.is::<delivery::AlreadySubmitted>() {
                        t(self.lang(), "note.delivery_previous")
                    } else if self.delivery_uncertain(key, &e.sha) {
                        t(self.lang(), "note.delivery_unknown")
                    } else {
                        tf(
                            self.lang(),
                            "note.post_failed",
                            &[("n", &n.to_string()), ("err", &truncate(&safe_err, 400))],
                        )
                    };
                    self.note(key, "manual", &(msg + &note), None);
                }
            }
        }
        self.store.save();
    }

    fn discard_stale(&self, key: &str, e: &Entry) {
        self.store.with(key, |current| {
            if current.sha == e.sha
                && current.run_id == e.run_id
                && current.base_ref == e.base_ref
                && matches!(current.status.as_str(), "reviewed" | "awaiting_ci")
            {
                current.reset_for_rereview();
                current.status = "stale".into();
            }
        });
        info!(
            "{key}: head or target changed, discarding verdict for {}",
            short(&e.sha)
        );
    }

    /// CI and line lookups can each take several requests. Validate the
    /// target immediately before posting, including early and final comments.
    fn ready_to_post(&self, e: &Entry, pr: &Pr) -> Result<bool> {
        let latest = self.forge.fetch_pr(&pr.repo, pr.number)?;
        let key = pr.key();
        if self.store.get(&key).is_none_or(|current| {
            current.run_id != e.run_id || current.aborted || current.coverage_blocked
        }) {
            return Ok(false);
        }
        if latest.state != "open" {
            self.store.with(&key, |current| current.mark_closed());
            return Ok(false);
        }
        if latest.head != pr.head
            || latest.base != pr.base
            || latest.draft
            || latest.author != pr.author
            || !self.target_matches(e, &latest)?
        {
            self.discard_stale(&key, e);
            return Ok(false);
        }
        Ok(true)
    }

    // Recovery renders from the saved verdict and checks its digest before posting.
    fn review_body(
        &self,
        pr: &Pr,
        verdict: &Verdict,
        event: &str,
        reasons: &[String],
        commented: bool,
    ) -> Result<Value> {
        if verdict.dispute_only() {
            // Never turn unconfirmed evidence into public findings, even
            // when reconstructing an interrupted delivery.
            anyhow::ensure!(
                event == "APPROVE" && verdict.allows_dispute_vote(&self.cfg, pr, &self.me),
                "disputed review is local only"
            );
            return Ok(json!({"commit_id":pr.head,"event":event,
                "body":t(self.lang(), "review.always_disputed")}));
        }
        let projected = self
            .store
            .get(&pr.key())
            .and_then(|e| e.linked)
            .filter(|g| event == "COMMENT" && g.state == "ready")
            .map(|g| {
                let mut v = verdict.clone();
                linked::explain(&mut v, &g, &pr.key(), self.lang() == "en");
                v
            });
        let verdict = projected.as_ref().unwrap_or(verdict);
        let footer = review::footer_text(
            self.lang(),
            &self.cfg.review,
            &crate::reviewer::registry::display_name(&verdict.meta.engine),
        );
        let body = if commented {
            // the comments are already there: only the outcome
            let text = if event == "APPROVE" {
                t(self.lang(), "review.approve_after_ci")
            } else {
                let rs: Vec<String> = reasons
                    .iter()
                    .map(|r| crate::i18n::reason_text(self.lang(), r))
                    .collect();
                tf(
                    self.lang(),
                    "review.no_approve_after_ci",
                    &[("reasons", &rs.join("; "))],
                )
            };
            serde_json::json!({"commit_id": pr.head, "event": event, "body": text})
        } else {
            let mut b = review::build_review(
                self.lang(),
                pr,
                verdict,
                event,
                reasons,
                &self.forge.diff_lines(pr)?,
                footer.as_deref(),
            );
            if event == "APPROVE" {
                // say why it was approved, right under the verdict
                let why = if review::always_approve(&self.cfg, pr, &self.me) {
                    t(self.lang(), "review.always")
                } else {
                    t(self.lang(), "review.rules_passed")
                };
                let text = b["body"].as_str().unwrap_or_default().to_string();
                let (first, rest) = text.split_once('\n').unwrap_or((&text, ""));
                b["body"] = Value::String(format!("{first}\n{why}\n{rest}").trim_end().to_string());
            }
            b
        };
        Ok(body)
    }

    fn review_ci(&self, pr: &Pr, e: &Entry) -> Result<(String, f64)> {
        if e.verdict
            .as_ref()
            .is_some_and(|v| v.allows_dispute_vote(&self.cfg, pr, &self.me))
        {
            return Ok(("unknown".into(), 0.));
        }
        let mut ci = self.forge.ci_state(pr)?;
        // No checks yet may only mean they have not registered since the push: wait a little, counted from when Nod
        // first saw the commit, unless this repository's earlier PRs never had CI either.
        let seen = if e.queued_at > 0.0 {
            e.queued_at
        } else {
            now()
        };
        let grace_end = seen + self.cfg.review.ci_none_grace_min * 60.0;
        if ci == "none" && now() < grace_end && !self.repo_without_ci(&pr.repo, &pr.key()) {
            ci = "none_wait".into();
        }
        Ok((ci, grace_end))
    }

    fn fallback_body(&self, pr: &Pr, err: &str) -> Value {
        serde_json::json!({
            "commit_id": pr.head, "event": "APPROVE",
            "body": tf(self.lang(), "review.always_failed", &[("err", &truncate(err, 300))]),
        })
    }

    fn finish(&self, key: &str) -> Result<()> {
        let (r, n) = parse_key(key)?;
        let pr = self.forge.fetch_pr(&r, n)?;
        let head = self.store.get(key).unwrap_or_default().sha;
        if let Some(stage) = self.reconcile_delivery(&pr, &head)? {
            if stage != Stage::Early {
                self.notify_receipt(&pr);
                return Ok(());
            }
        }
        let e = self.store.get(key).unwrap_or_default();
        if e.aborted || !matches!(e.status.as_str(), "reviewed" | "awaiting_ci") {
            return Ok(());
        }
        if pr.state != "open" {
            self.store.with(key, |e| e.mark_closed());
            info!("{key} is {}, not posting", pr.state);
            return Ok(());
        }
        if !self.allowed(&pr.repo) {
            self.store.with(key, |e| e.status = "out_of_scope".into());
            info!("{key} is outside [scope] now; not posting");
            return Ok(());
        }
        let verdict_sha = if e.verdict_sha.is_empty() {
            &e.sha
        } else {
            &e.verdict_sha
        };
        // Avoid a Git fetch on every CI poll. ready_to_post always fetches
        // the refs again, even when this metadata looks unchanged.
        let same_target_hint = !e.base_ref.is_empty()
            && pr.base == e.base_ref
            && !pr.base_sha.is_empty()
            && pr.base_sha == e.base_sha;
        if pr.head != *verdict_sha
            || e.sha != *verdict_sha
            || (!same_target_hint && !self.target_matches(&e, &pr)?)
        {
            self.discard_stale(key, &e);
            return Ok(());
        }
        let Some(verdict) = e.verdict.clone() else {
            return Ok(());
        };
        let eligible = if verdict.meta.has_coverage_gap() {
            e.linked.is_none() && verdict.allows_dispute_vote(&self.cfg, &pr, &self.me)
        } else {
            verdict.satisfies_policy(&self.cfg, &pr.repo, &self.me)
        };
        if !eligible {
            self.store.with(key, |current| {
                if current.run_id == e.run_id {
                    current.coverage_blocked = true;
                    current.status = "failed".into();
                    current.error = Some(t(self.lang(), "review.snapshot_changed"));
                }
            });
            return Ok(());
        }
        // Linked comments never become votes. One unavailable CI endpoint
        // cannot prevent the other members from receiving their comments.
        let (ci, grace_end) = if e.linked.is_some() {
            (
                self.forge
                    .ci_state(&pr)
                    .unwrap_or_else(|_| "unknown".into()),
                0.,
            )
        } else {
            self.review_ci(&pr, &e)?
        };
        let waited = (now()
            - if e.reviewed_at > 0.0 {
                e.reviewed_at
            } else {
                now()
            })
            / 60.0;
        let (event, mut reasons) = if e.linked.is_some() {
            ("COMMENT", vec!["linked".to_string()])
        } else {
            review::decide(&self.cfg, &pr, &verdict, &ci, &self.me)
        };
        trace::emit(&pr, "review.decision", || {
            json!({
                "ci": ci, "event": event, "reasons": trace::reason_codes(&reasons),
                "always_approve": review::always_approve(&self.cfg, &pr, &self.me),
                "dry_run": self.cfg.dry_run
            })
        });
        let only_ci = reasons == ["ci_pending"] || reasons == ["ci_none_wait"];
        if (ci == "pending" || ci == "none_wait")
            && only_ci
            && waited >= self.cfg.review.ci_wait_max_min
        {
            reasons = vec!["ci_timeout".to_string()];
        }
        self.store.with(key, |e| e.reasons = reasons.clone());
        let commented = e.comment_sha == pr.head;
        if (ci == "pending" || ci == "none_wait")
            && only_ci
            && waited < self.cfg.review.ci_wait_max_min
        {
            // Nothing blocks but CI. Findings go up now, so the author can act on them; the approval follows as a
            // review of its own once CI passes. With nothing to say there is no early comment: one approval after CI.
            let deadline = if ci == "none_wait" {
                grace_end
            } else {
                e.reviewed_at + self.cfg.review.ci_wait_max_min * 60.0
            };
            // Only new issues of this PR are worth a review of their own now: ones raised before and pre-existing ones
            // go with the approval.
            let anything_new = verdict
                .findings
                .iter()
                .any(|f| f.introduced_by_pr && review::raised_before(&f.title).is_none());
            if !commented && !self.cfg.dry_run && anything_new {
                let body = self.review_body(&pr, &verdict, "COMMENT", &reasons, false)?;
                if self.holds_secrets(key, &body) {
                    return Ok(());
                }
                if !self.ready_to_post(&e, &pr)? {
                    return Ok(());
                }
                let receipt = self.deliver(&pr, &e, Stage::Early, body, e.review_base())?;
                info!(
                    "{key}: posted the review comments {}; approving after CI",
                    receipt.url
                );
            }
            self.store.with(key, |e| {
                e.status = "awaiting_ci".into();
                e.ci_deadline = deadline;
            });
            info!("{key}: clean, waiting for CI ({waited:.0} min so far)");
            if e.status != "awaiting_ci" {
                self.store.save();
                self.refresh(key, None, true);
            }
            return Ok(());
        }
        let body = self.review_body(&pr, &verdict, event, &reasons, commented)?;
        if self.holds_secrets(key, &body) {
            return Ok(());
        }
        if self.cfg.dry_run {
            let out = paths::data_dir().join("dry-run").join(format!(
                "{}-{}.json",
                key.replace('/', "__").replace('#', "-"),
                &pr.head[..8.min(pr.head.len())]
            ));
            fs::create_dir_all(out.parent().unwrap())?;
            fs::write(&out, serde_json::to_string_pretty(&body)?)?;
            self.store.with(key, |e| {
                e.status = "dry-run".into();
                e.event = Some(event.into());
                e.dry_run_file = Some(out.to_string_lossy().into());
            });
            info!("[dry-run] {key} would post {event}: {}", out.display());
            return Ok(());
        }
        if !self.ready_to_post(&e, &pr)? {
            return Ok(());
        }
        self.deliver(&pr, &e, Stage::Final, body, e.review_base())?;
        self.notify_receipt(&pr);
        Ok(())
    }

    fn notify_receipt(&self, pr: &Pr) {
        let key = pr.key();
        let Some(e) = self.store.get(&key) else {
            return;
        };
        let Some(event) = e.event.as_deref() else {
            return;
        };
        info!("{key}: posted {event} {:?}", e.review_url);
        let mut extra = String::new();
        if event == "APPROVE" && self.delivery_uncertain(&key, &pr.head) {
            extra = format!("\n\n{}", t(self.lang(), "note.delivery_partial"));
        }
        if event != "APPROVE" && e.matches_pr(pr) && !self.cfg.dry_run && self.allowed(&pr.repo) {
            extra = self.withdrawal_note(pr);
        }
        let summary = e
            .verdict
            .map(|v| {
                if event == "APPROVE" && v.dispute_only() {
                    t(self.lang(), "review.always_disputed")
                } else {
                    v.summary
                }
            })
            .unwrap_or_else(|| t(self.lang(), "review.always"));
        self.note(
            &key,
            card_kind(event, &e.reasons),
            &(summary + &extra),
            e.review_url.as_deref(),
        );
    }

    /// A PR on the always-approve list whose review failed: approve it with a note that the review did not finish.
    fn approve_without_review(&self, pr: &Pr, err: &str, merge_base: &str) -> Result<()> {
        let key = pr.key();
        let lock = self.store.pr_lock(&key);
        let _guard = lock.lock().unwrap_or_else(|err| err.into_inner());
        let current = self.forge.fetch_pr(&pr.repo, pr.number)?;
        if self.reconcile_delivery(&current, &pr.head)?.is_some() {
            return Ok(());
        }
        anyhow::ensure!(
            !self.cfg.dry_run
                && current.head == pr.head
                && current.base == pr.base
                && self.allowed(&current.repo)
                && review::always_approve(&self.cfg, &current, &self.me)
                && self
                    .store
                    .get(&key)
                    .is_some_and(|entry| entry.status == "failed"
                        && entry.linked.is_none()
                        && entry.matches_pr(&current)
                        && !entry.coverage_blocked
                        && !entry.aborted)
                && self.reviewer.current_merge_base(&current)? == merge_base,
            "PR no longer eligible for approval"
        );
        let pr = &current;
        let body = self.fallback_body(pr, err);
        if self.holds_secrets(&key, &body) {
            anyhow::bail!("the error text looks like it holds credentials");
        }
        let entry = self.store.get(&key).unwrap_or_default();
        let url = self
            .deliver(pr, &entry, Stage::Fallback, body, merge_base)?
            .url;
        info!("{key}: approved from the always-approve list without a review {url}");
        self.note(
            &key,
            "approve",
            &t(
                self.lang(),
                if self.delivery_uncertain(&key, &pr.head) {
                    "note.delivery_partial"
                } else {
                    "review.always"
                },
            ),
            Some(&url),
        );
        Ok(())
    }

    /// The review text looks like it holds credentials: never post it; tell the user instead.
    fn holds_secrets(&self, key: &str, body: &Value) -> bool {
        let leaked = review::find_secrets(body);
        if leaked.is_empty() {
            return false;
        }
        let note = self.store.with(key, |e| {
            e.status = "failed".into();
            self.stale_approve_note(e)
        });
        error!(
            "{key}: review text looks like it contains credentials ({}); not posting",
            leaked.join(", ")
        );
        let msg = tf(
            self.lang(),
            "note.secret_blocked",
            &[("kinds", &leaked.join(", "))],
        );
        self.note(key, "manual", &(msg + &note), None);
        true
    }

    /// Another PR of `repo` finished with no CI at all: the repository has none, so waiting for checks to appear
    /// only delays the approval.
    fn repo_without_ci(&self, repo: &str, key: &str) -> bool {
        let prefix = format!("{repo}#");
        self.store.lock().prs.iter().any(|(k, e)| {
            k != key
                && k.starts_with(&prefix)
                && ["posted", "direct_approved", "closed"].contains(&e.status.as_str())
                && e.last_pr_status.as_ref().is_some_and(|s| s.ci == "none")
        })
    }

    /// An incomplete round stays local, so there will be no posted comment to
    /// trigger the usual withdrawal of earlier automatic approvals.
    fn coverage_hold(&self, pr: &Pr, message: &str) {
        let key = pr.key();
        let lock = self.store.pr_lock(&key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = self.store.get(&key).filter(|e| {
            e.matches_pr(pr) && e.status == "failed" && e.coverage_blocked && !e.aborted
        }) else {
            return;
        };
        let mut extra = self.stale_approve_note(&entry);
        if !entry.approve_ids.is_empty() && !self.cfg.dry_run && self.allowed(&pr.repo) {
            match self.forge.fetch_pr(&pr.repo, pr.number) {
                Ok(current) if current.state == "open" && entry.matches_pr(&current) => {
                    extra = self.withdrawal_note(&current);
                }
                Err(err) => warn!("{key}: cannot verify PR before withdrawal: {err:#}"),
                _ => {}
            }
        }
        self.note(&key, "manual", &format!("{message}{extra}"), None);
    }

    fn withdrawal_note(&self, pr: &Pr) -> String {
        self.withdraw_old_approvals(pr).unwrap_or_else(|err| {
            warn!("{}: checking earlier approvals failed: {err:#}", pr.key());
            format!("\n{}", t(self.lang(), "note.withdraw_error"))
        })
    }

    /// This round did not approve, but Nod approved an earlier commit: dismiss those approvals so the new
    /// commits cannot be merged on the strength of them. Approvals you gave by hand are never touched.
    fn withdraw_old_approvals(&self, pr: &Pr) -> Result<String> {
        let key = pr.key();
        let ids = self
            .store
            .get(&key)
            .map(|e| e.approve_ids)
            .unwrap_or_default();
        if ids.is_empty() {
            return Ok(String::new());
        }
        let old: Vec<u64> = self
            .forge
            .list_reviews(pr)?
            .into_iter()
            .filter(|(id, st)| ids.contains(id) && st == "APPROVED")
            .map(|x| x.0)
            .collect();
        if old.is_empty() {
            return Ok(String::new());
        }
        let mut failed = false;
        for id in &old {
            match self
                .forge
                .dismiss_review(pr, *id, &t(self.lang(), "review.dismiss_msg"))
            {
                Ok(()) => info!("{key}: dismissed earlier approval {id}"),
                Err(e) => {
                    failed = true;
                    warn!("{key}: dismissing approval {id} failed: {e:#}");
                }
            }
        }
        if failed {
            return Ok(format!("\n{}", t(self.lang(), "note.withdraw_failed")));
        }
        self.store
            .with(&key, |e| e.approve_ids.retain(|i| !old.contains(i)));
        Ok(format!(
            "\n{}",
            tf(
                self.lang(),
                "note.withdrawn",
                &[("n", &old.len().to_string())]
            )
        ))
    }

    // ------------------------------------------------------------ direct approval from a notification

    /// "Withdraw approval" in the window: dismiss every approval Nod gave on this PR (its own and "Approve now"),
    /// so the PR can no longer be merged on them. Approvals given elsewhere (on GitHub itself) are not Nod's to undo.
    pub fn withdraw_approvals(&self, key: &str) {
        let lock = self.store.pr_lock(key);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let lang = self.lang().to_string();
        let res: Result<usize> = (|| {
            let e = self.store.get(key).unwrap_or_default();
            let mine: Vec<u64> = e
                .approve_ids
                .iter()
                .copied()
                .chain(e.direct_approve_id)
                .chain(e.prior_direct_ids.iter().copied())
                .collect();
            let (r, n) = parse_key(key)?;
            let pr = self.forge.fetch_pr(&r, n)?;
            let live: Vec<u64> = self
                .forge
                .list_reviews(&pr)?
                .into_iter()
                .filter(|(id, st)| mine.contains(id) && st == "APPROVED")
                .map(|x| x.0)
                .collect();
            for id in &live {
                self.forge
                    .dismiss_review(&pr, *id, &t(&lang, "review.withdrawn_msg"))?;
                info!("{key}: withdrew approval {id} on request");
            }
            Ok(live.len())
        })();
        let msg = match res {
            Ok(_) => {
                self.store.with(key, |e| {
                    e.approve_ids.clear();
                    e.direct_approve_id = None;
                    e.prior_direct_ids.clear();
                    for r in e
                        .rounds
                        .iter_mut()
                        .filter(|r| r.event.as_deref() == Some("APPROVE"))
                    {
                        r.withdrawn = true;
                    }
                    if e.event.as_deref() == Some("APPROVE") || e.status == "direct_approved" {
                        e.event = None;
                    }
                    if e.status != "closed" {
                        e.status = "withdrawn".into();
                    }
                    if let Some(st) = e.last_pr_status.as_mut() {
                        st.decision = String::new(); // until the next refresh says what the code host thinks now
                    }
                });
                String::new()
            }
            Err(err) => {
                error!("{key}: withdrawing approval failed: {err:#}");
                tf(
                    &lang,
                    "withdraw.failed",
                    &[(
                        "err",
                        &truncate(&safe_persisted_error(&format!("{err:#}")), 200),
                    )],
                )
            }
        };
        self.store.with(key, |e| {
            e.action_msg = msg;
            e.direct_busy = false;
        });
        self.store.save();
        drop(_g);
        self.refresh(key, None, true);
    }

    fn direct_body(&self, pr: &Pr, e0: &Entry) -> Value {
        let sha = pr.head.as_str();
        let lang = self.lang();
        let published = e0.comment_sha == sha
            || (e0.sha == sha && e0.status == "posted")
            || e0.rounds.iter().any(|round| {
                round.sha == sha
                    && (round.comment_url.is_some()
                        || (round.findings_posted && !round.comments_pending)
                        || round.event.as_deref() == Some("COMMENT"))
            });
        let full = e0
            .verdict
            .as_ref()
            .filter(|_| e0.verdict_sha == sha && e0.matches_pr(pr) && !published)
            .and_then(|v| self.forge.diff_lines(pr).ok().map(|d| (v, d)))
            .map(|(v, d)| {
                let footer = review::footer_text(
                    lang,
                    &self.cfg.review,
                    &crate::reviewer::registry::display_name(&v.meta.engine),
                );
                let mut b =
                    review::build_review(lang, pr, v, "APPROVE", &[], &d, footer.as_deref());
                b["body"] = Value::String(format!(
                    "{}\n\n{}",
                    t(lang, "review.direct_note"),
                    b["body"].as_str().unwrap_or_default()
                ));
                b
            })
            .filter(|b| review::find_secrets(b).is_empty());
        full.unwrap_or_else(
                    || serde_json::json!({"commit_id": sha, "event": "APPROVE", "body": t(lang, if published {"review.direct_note"} else {"review.direct"})}),
                )
    }

    /// Approve exactly `sha` as the user. Only after GitHub accepted it is the running review stopped.
    pub fn direct_approve(&self, key: &str, sha: &str) {
        {
            let lock = self.store.pr_lock(key);
            let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let lang = self.lang().to_string();
            let res: Result<Option<String>> = (|| {
                let (r, n) = parse_key(key)?;
                let pr = self.forge.fetch_pr(&r, n)?;
                if pr.draft || self.cfg.dry_run {
                    return Ok(Some(t(&lang, "direct.unavailable")));
                }
                if pr.state != "open" {
                    return Ok(Some(t(&lang, "direct.closed")));
                }
                if pr.author.eq_ignore_ascii_case(&self.me) {
                    return Ok(Some(t(&lang, "direct.own_pr")));
                }
                if pr.head != sha {
                    return Ok(Some(tf(
                        &lang,
                        "direct.moved",
                        &[("sha", &pr.head[..7.min(pr.head.len())])],
                    )));
                }
                self.reconcile_delivery(&pr, sha)?;
                let was_running = self
                    .store
                    .get(key)
                    .is_some_and(|e| ["queued", "reviewing", "retry"].contains(&e.status.as_str()));
                // A verdict for this commit whose comments are not on GitHub yet goes up with the approval, so
                // approving early does not throw the findings away.
                let e0 = self.store.get(key).unwrap_or_default();
                if e0.sha == sha
                    && (e0.status == "direct_approved"
                        || (e0.status == "posted" && e0.event.as_deref() == Some("APPROVE")))
                {
                    return Ok(Some(String::new()));
                }
                let body = self.direct_body(&pr, &e0);
                let latest = self.forge.fetch_pr(&r, n)?;
                anyhow::ensure!(
                    latest.head == sha
                        && latest.base == pr.base
                        && latest.author == pr.author
                        && latest.state == "open"
                        && !latest.draft
                        && self.allowed(&latest.repo),
                    "PR changed or is no longer eligible for direct approval"
                );
                let url = self
                    .deliver(&latest, &e0, Stage::Direct, body, e0.review_base())?
                    .url;
                let killed = util::abort(&self.store.run_key(key, sha));
                self.store
                    .with(key, |e| e.aborted_review = killed || was_running);
                info!("{key}: approved directly {url}");
                Ok(self
                    .delivery_uncertain(key, sha)
                    .then(|| t(&lang, "note.delivery_partial")))
            })();
            let msg = match res {
                Ok(m) => m,
                Err(err) => {
                    error!("{key}: direct approval failed: {err:#}");
                    Some(tf(
                        &lang,
                        "direct.failed",
                        &[(
                            "err",
                            &truncate(&safe_persisted_error(&format!("{err:#}")), 200),
                        )],
                    ))
                }
            };
            self.store.with(key, |e| {
                if let Some(m) = msg {
                    e.action_msg = m;
                }
                e.direct_busy = false;
            });
            self.store.save();
        }
        self.refresh(key, None, true);
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::safe_persisted_error;

    #[test]
    fn provider_bodies_are_reduced_to_safe_error_summaries() {
        assert_eq!(
            safe_persisted_error(
                r#"the API returned HTTP 429: {"error":{"message":"private upstream details"}}"#
            ),
            "HTTP 429"
        );
        let hint = crate::i18n::t("zh-CN", "api.native_gemini");
        assert_eq!(
            safe_persisted_error(&format!("HTTP 400 · {hint}: secret upstream body")),
            format!("HTTP 400 · {hint}")
        );
        let responses_hint = crate::i18n::t("zh-CN", "api.openai_responses");
        assert_eq!(
            safe_persisted_error(&format!(
                "HTTP 400 · {responses_hint}: secret upstream body"
            )),
            format!("HTTP 400 · {responses_hint}")
        );
        assert_eq!(
            safe_persisted_error("cannot reach the API: https://relay.example/v1/chat"),
            "Cannot reach the API"
        );
        assert_eq!(
            safe_persisted_error("API request timed out after 120s"),
            "API request timed out"
        );
        assert_eq!(
            safe_persisted_error("provider error: sk-abcdefghijklmnopqrstuvwxyz"),
            "Temporary model service failure"
        );
    }
}
