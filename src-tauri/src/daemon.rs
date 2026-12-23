//! The long-running process: for every code-host account, poll for review requests, notify first, review in a worker
//! thread and refresh notifications; one listener handles "Approve now" clicks for all of them.
//!
//! Threads per account: poll loop, `[review] concurrency` review workers, refresher. Shared: the long-connection listener (Feishu only).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::config::{Config, ForgeAccount};
use crate::engine::{Engine, Store};
use crate::forge::{split_key as parse_key, Forge, Pr};
use crate::i18n::t;
use crate::notify::{self, ClickIds};
use crate::reviewer::{platform, Router, Workspace};
use crate::util::now;
use crate::{error, info, paths, warn};

// ---------------------------------------------------------------- single instance

fn lock_path() -> std::path::PathBuf {
    paths::data_dir().join("daemon.lock")
}

/// Exclusive lock on daemon.lock; keep the returned file open. The OS releases it when the process exits, so a
/// crashed daemon never blocks a new one.
pub fn try_lock() -> Option<File> {
    let _ = fs::create_dir_all(paths::data_dir());
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path())
        .ok()?;
    match f.try_lock() {
        Ok(()) => Some(f),
        Err(_) => None,
    }
}

/// PID of the running daemon, 0 if none, -1 if one runs but its PID file is unreadable.
pub fn running_pid() -> i64 {
    if let Some(f) = try_lock() {
        let _ = f.unlock();
        return 0;
    }
    fs::read_to_string(paths::data_dir().join("daemon.pid"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(-1)
}

// ---------------------------------------------------------------- daemon

pub struct Daemon {
    /// Code-host account id.
    pub account: String,
    pub engine: Arc<Engine>,
    /// PRs added by hand ("Track" in the window), one key per line.
    /// The database the window hands this account's worker PRs and approvals through.
    db: std::path::PathBuf,
    tx: Sender<Pr>,
    rx: Mutex<Option<Receiver<Pr>>>,
    /// PRs a worker is reviewing right now. Two commits of one PR never run together: they share a worktree.
    busy: Mutex<HashSet<String>>,
    freed: Condvar,
}

/// Holds one PR's place in [`Daemon::busy`] until dropped.
struct Busy<'a>(&'a Daemon, String);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0
            .busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.1);
        self.0.freed.notify_all();
    }
}

impl Daemon {
    fn poll_linked(&self) -> Result<()> {
        use crate::db;
        let mut conn = db::connect(&self.db)?;
        for (id, raw) in db::pending(&conn, &self.account, db::kind::LINKED)? {
            let request: crate::engine::linked::Request = serde_json::from_str(&raw)?;
            let accepted = if request.release {
                self.engine.release_linked(&request).map(|()| vec![])
            } else {
                self.engine.start_linked(&request)
            };
            if let Ok(prs) = &accepted {
                for pr in prs {
                    let _ = self.tx.send(pr.clone());
                }
            }
            let tx = conn.transaction()?;
            db::set(
                &tx,
                &format!("linked/{}", request.id),
                if accepted.is_ok() {
                    "accepted"
                } else {
                    "changed"
                },
            )?;
            tx.execute("DELETE FROM queue WHERE id=?1", [id])?;
            tx.commit()?;
        }
        let mut active = HashSet::new();
        for key in self.store().keys() {
            let Some(g) = self.store().get(&key).and_then(|e| e.linked) else {
                continue;
            };
            if g.active() && active.insert(g.id.clone()) {
                match self.engine.advance_linked(&g) {
                    Ok(prs) => {
                        for pr in prs {
                            let _ = self.tx.send(pr);
                        }
                    }
                    Err(err) => warn!("linked review paused: {err:#}"),
                }
            }
        }
        Ok(())
    }

    pub fn for_account(account: &str, engine: Engine) -> Arc<Daemon> {
        Self::with_db(account, engine, crate::db::path())
    }

    pub fn with_db(account: &str, engine: Engine, db: std::path::PathBuf) -> Arc<Daemon> {
        let (tx, rx) = channel();
        Arc::new(Daemon {
            account: account.to_string(),
            engine: Arc::new(engine),
            db,
            tx,
            rx: Mutex::new(Some(rx)),
            busy: Mutex::new(HashSet::new()),
            freed: Condvar::new(),
        })
    }

    fn store(&self) -> &Store {
        &self.engine.store
    }

    /// Whether a worker of this process is reviewing `key` right now.
    fn running(&self, key: &str) -> bool {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }

    /// Wait until no other worker reviews `key`, then hold it.
    fn hold(&self, key: &str) -> Busy<'_> {
        let mut b = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        while b.contains(key) {
            b = self.freed.wait(b).unwrap_or_else(|e| e.into_inner());
        }
        b.insert(key.to_string());
        Busy(self, key.to_string())
    }

    /// The poll must skip active PRs, even when the worker is between posting and its last edit.
    fn try_hold(&self, key: &str) -> Option<Busy<'_>> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        busy.insert(key.to_string())
            .then(|| Busy(self, key.to_string()))
    }

    pub fn enqueue(&self, pr: Pr) {
        self.enqueue_if(pr, false, |_| true);
    }

    /// A PR found by the poll. What it saw may be seconds old (it reads every PR from the code host first): a review
    /// of this very commit that finished meanwhile is not started again.
    pub(crate) fn enqueue_new(&self, pr: Pr) -> bool {
        self.enqueue_polled(pr, true)
    }

    fn enqueue_polled(&self, pr: Pr, automatic: bool) -> bool {
        let key = pr.key();
        self.enqueue_if(pr.clone(), automatic, |e| {
            let same = e.matches_pr(&pr);
            if same && e.status == "queued" && e.debounce_until > 0. {
                return !automatic || now() >= e.debounce_until;
            }
            !(same
                && (crate::engine::DONE_FOR_SHA.contains(&e.status.as_str())
                    || e.waiting()
                    || (e.status == "reviewing" && self.running(&key))))
        })
    }

    /// Queue `pr` unless `ok` says no, checked under the store's lock so that nothing changes in between.
    fn enqueue_if(
        &self,
        pr: Pr,
        automatic: bool,
        ok: impl Fn(&mut crate::record::Entry) -> bool,
    ) -> bool {
        let key = pr.key();
        // A receipt for the old head must be recorded before the new head is
        // queued. Otherwise it can overwrite the new entry's status and verdict.
        let lock = self.store().pr_lock(&key);
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (queued, superseded, defer) = self.store().with(&key, |e| {
            if e.linked.is_some() || !ok(e) {
                return (false, None, false);
            }
            // Coalesce pushes to an active PR without occupying a worker.
            // An explicit review and the first head start immediately.
            let defer = automatic
                && !e.sha.is_empty()
                && e.sha != pr.head
                && matches!(e.status.as_str(), "queued" | "reviewing");
            // A review of an older commit still running would be thrown away when it ends: stop it now.
            let superseded = (e.status == "reviewing" && !e.matches_pr(&pr))
                .then(|| self.store().run_key_for(&key, &e.sha, &e.run_id));
            if !e.matches_pr(&pr) || e.status == "stale" {
                e.reset_for_rereview();
                e.reviewed_at = 0.0;
                e.direct_busy = false;
            }
            e.select_revision(&pr);
            e.status = "queued".into();
            e.retry_at = 0.0;
            e.queued_at = now();
            e.debounce_until = if defer { e.queued_at + 60. } else { 0. };
            e.title = pr.title.clone();
            e.url = pr.url.clone();
            e.author = pr.author.clone();
            (true, superseded, defer)
        });
        drop(guard);
        if !queued {
            return false;
        }
        self.store().save();
        if superseded.is_some_and(|old| crate::util::abort(&old)) {
            info!("{key}: stopped the review of the previous commit");
        }
        if defer {
            info!("{key}: waiting for a stable head after a new push");
            return true;
        }
        self.engine.refresh(&key, None, true); // notify first, then review
        let _ = self.tx.send(pr);
        true
    }

    pub fn work_one(&self, pr: &Pr) {
        let key = pr.key();
        let _busy = self.hold(&key);
        if let Some(g) = self.store().get(&key).and_then(|e| e.linked) {
            if g.state != "reviewing"
                || !g
                    .plan
                    .members
                    .contains(&crate::record::linked::LinkedMember::from(pr))
            {
                return;
            }
        }
        if !self.engine.start_review(pr, true) {
            return;
        }
        // A retry that has to wait (out of quota, or a pause after an error) is left as "retry"; the poll picks it
        // up once its time comes.
        let retry = self.store().with(&key, |e| {
            if e.status == "retry" && !e.waiting() && e.matches_pr(pr) {
                e.status = "queued".into();
                true
            } else {
                false
            }
        });
        if retry {
            let _ = self.tx.send(pr.clone());
        }
        self.engine.refresh(&key, None, true);
        if self.store().get(&key).is_some_and(|e| e.linked.is_some()) {
            if let Ok(c) = crate::db::connect(&self.db) {
                let _ = crate::db::push(&c, &self.account, crate::db::kind::WAKE, &[String::new()]);
            }
        }
    }

    pub fn start_worker(self: &Arc<Self>) {
        let rx = self
            .rx
            .lock()
            .unwrap()
            .take()
            .expect("worker started twice");
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..self.engine.cfg.review.concurrency.max(1) {
            let (me, rx) = (self.clone(), rx.clone());
            thread::Builder::new()
                .name(format!("worker-{i}"))
                .spawn(move || loop {
                    // the lock is held only while waiting for the next PR, never while reviewing
                    let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    match next {
                        Ok(pr) => me.work_one(&pr),
                        Err(_) => return,
                    }
                })
                .unwrap();
        }
    }

    fn process_approvals(&self) -> Result<()> {
        let conn = crate::db::connect(&self.db)?;
        for (id, line) in crate::db::pending(&conn, &self.account, crate::db::kind::APPROVE)? {
            if let Some(args) = line.strip_prefix("delivery ") {
                let mut args = args.split_whitespace();
                if let (Some(key), Some(effect), Some(action @ ("resume" | "handled")), None) =
                    (args.next(), args.next(), args.next(), args.next())
                {
                    if self.store().get(key).is_some() {
                        self.engine
                            .resolve_delivery(id, key, effect, action == "resume")?;
                        continue;
                    }
                }
                conn.execute("DELETE FROM queue WHERE id=?1", [id])?;
                continue;
            }
            if let Some(original) = line.strip_prefix("inflight ") {
                if let Some(key) = original
                    .trim_start_matches("withdraw ")
                    .split_whitespace()
                    .next()
                {
                    self.store().with(key, |entry| {
                        entry.direct_busy = false;
                        entry.action_msg = t(&self.engine.cfg.language, "direct.interrupted");
                    });
                }
            } else {
                if conn.execute(
                    "UPDATE queue SET line = 'inflight ' || line WHERE id = ?1 AND line = ?2",
                    rusqlite::params![id, line],
                )? == 0
                {
                    continue;
                }
                self.apply_approval(&line);
            }
            self.store().try_save()?;
            conn.execute("DELETE FROM queue WHERE id = ?1", [id])?;
        }
        Ok(())
    }

    /// "Approve" in the window: `repo#n sha` lines the window queues. Each is approved like the
    /// Feishu card's button, for exactly that commit (a newer push, your own PR or a closed one is refused, and the
    /// reason shows on the record).
    pub fn take_approvals(&self) {
        if let Err(err) = self.process_approvals() {
            warn!("{}: processing approvals failed: {err:#}", self.account);
        }
    }

    fn apply_approval(&self, line: &str) {
        let mut it = line.split_whitespace();
        if line.starts_with("withdraw ") {
            // "withdraw repo#n": dismiss the approvals Nod gave on it
            if let Some(key) = it.nth(1).filter(|k| self.store().get(k).is_some()) {
                self.store().with(key, |e| e.direct_busy = true);
                self.engine.withdraw_approvals(key);
            }
            return;
        }
        let (Some(key), Some(sha)) = (it.next(), it.next()) else {
            return;
        };
        if self.store().get(key).is_none() {
            warn!("{key}: approve from the window for an unknown PR; ignored");
            return;
        }
        info!(
            "{key}: approve from the window @{}",
            &sha[..8.min(sha.len())]
        );
        self.store().with(key, |e| {
            e.direct_busy = true;
            e.action_msg = t(&self.engine.cfg.language, "direct.working");
        });
        self.engine.direct_approve(key, sha);
    }

    pub fn poll_once(&self) -> Result<()> {
        self.take_approvals();
        self.poll_linked()?;
        self.engine.recover_deliveries()?;
        for key in self.store().keys() {
            let (due, pending) = self.store().with(&key, |e| {
                // The worker holds the PR through posting. After a restart the saved verdict has
                // no worker, so resume it on the first poll. Keep the delay after a posting error.
                let resume = e.status == "reviewed"
                    && !self.running(&key)
                    && (e.post_attempts == 0 || now() - e.reviewed_at > 300.0);
                let due =
                    (e.status == "awaiting_ci" || resume) && e.verdict.is_some() && !e.aborted;
                (due, e.pending_progress.is_some() && e.status != "queued")
            });
            if due {
                self.engine.finish_safe(&key);
            }
            if pending {
                if let Some(_busy) = self.try_hold(&key) {
                    if let Err(err) = self.engine.recover_progress(&key) {
                        warn!("{key}: could not restore progress comment: {err}");
                    }
                }
            }
        }
        let mut todo = self.engine.collect_todo()?;
        let mut immediate = HashSet::new();
        let mut conn = crate::db::connect(&self.db)?;
        let tracked = crate::db::pending(&conn, &self.account, crate::db::kind::TRACK)?;
        let text = tracked
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if !tracked.is_empty() {
            let mut keep = vec![];
            for line in text.split_whitespace() {
                let original = line;
                // "o/r#1!~kimi~<model in hex>": reviewed with that engine (and model) first
                let (line, pick) = match line.split_once('~') {
                    Some((l, p)) => (l, parse_pick(p)),
                    None => (line, None),
                };
                // "o/r#1!" = the user asked for a review just now (the "Review" dialog): a failed or waiting review of
                // the same commit starts over. "o/r#1!!" = "Review again": start over whatever happened before. The
                // line is kept without the mark, so it happens once.
                let (line, again, mut force) = if let Some(l) = line.strip_suffix("!!") {
                    (l, true, true)
                } else if let Some(l) = line.strip_suffix('!') {
                    (l, true, false)
                } else {
                    (line, false, false)
                };
                let Ok((r, n)) = parse_key(line) else {
                    continue;
                };
                if !self.engine.allowed(&r) {
                    warn!("{line}: tracked but outside [scope]; ignoring");
                    continue;
                }
                let pr = match self.engine.forge.fetch_pr(&r, n) {
                    Ok(p) => p,
                    Err(err) => {
                        warn!("{line}: could not read tracked PR: {err:#}");
                        keep.push(original.to_string());
                        continue;
                    }
                };
                if pr.state != "open" {
                    continue; // merged or closed: stop tracking
                }
                let mut e = self.store().get(&pr.key()).unwrap_or_default();
                if e.linked.is_some() {
                    keep.push(line.to_owned());
                    continue;
                }
                let delayed = e.status == "queued" && e.debounce_until > 0.;
                let busy = !delayed && ["queued", "reviewing"].contains(&e.status.as_str());
                if (force || pick.is_some()) && (pr.draft || (busy && e.sha == pr.head)) {
                    keep.push(original.to_string());
                    continue;
                }
                keep.push(line.to_string());
                if let Some((engine, model)) = pick.clone() {
                    // asked for by name: reviewed again with it even when this commit was reviewed already
                    force = true;
                    let p = crate::record::Pick {
                        engine,
                        model,
                        sha: pr.head.clone(),
                    };
                    self.store().with(&pr.key(), |x| x.pick = Some(p.clone()));
                    e.pick = Some(p);
                }
                if force && e.sha == pr.head && !busy {
                    info!("{line}: reviewing again from scratch on request");
                    self.store().with(&pr.key(), |e| e.reset_for_rereview());
                    e.reset_for_rereview();
                } else if again
                    && e.sha == pr.head
                    && ["failed", "retry"].contains(&e.status.as_str())
                {
                    info!("{line}: reviewing again on request");
                    self.store().with(&pr.key(), |e| e.reset_for_retry());
                    e.reset_for_retry();
                }
                if again || force {
                    immediate.insert(pr.key());
                }
                if !pr.draft
                    && (!(e.matches_pr(&pr)
                        && e.status != "stale"
                        && (e.status != "retry" || e.waiting()))
                        || (delayed && (again || force)))
                {
                    todo.push(pr);
                }
            }
            // the same PR twice (handed over again meanwhile) is kept once
            let mut once = HashSet::new();
            keep.retain(|l| once.insert(l.clone()));
            if !tracked.iter().map(|(_, line)| line).eq(keep.iter()) {
                self.store().try_save()?;
                let tx = conn.transaction()?;
                for (id, _) in tracked {
                    tx.execute("DELETE FROM queue WHERE id = ?1", [id])?;
                }
                crate::db::push(&tx, &self.account, crate::db::kind::TRACK, &keep)?;
                tx.commit()?;
            }
        }
        let mut seen = std::collections::HashSet::new();
        for pr in todo {
            if seen.insert(pr.key()) {
                let (key, short) = (pr.key(), pr.head[..8.min(pr.head.len())].to_string());
                let queued = if immediate.contains(&key) {
                    self.enqueue_polled(pr, false)
                } else {
                    self.enqueue_new(pr)
                };
                if queued {
                    info!("{key}: new review task @{short}");
                } else {
                    info!("{key}: @{short} was reviewed meanwhile; not again");
                }
            }
        }
        Ok(())
    }

    pub fn refresh_all(&self) {
        let horizon = now() - self.engine.cfg.review.rereview_days * 86400.0;
        for key in self.store().keys() {
            let Some(e) = self.store().get(&key) else {
                continue;
            };
            // Keep tracking open unapproved/failed PRs even past rereview_days so merging or closing them
            // clears them from "waiting on you" instead of staying stuck as open forever.
            let still_open = e
                .last_pr_status
                .as_ref()
                .is_none_or(|s| s.state != "merged" && s.state != "closed");
            let waiting_on_user = still_open
                && (e.status == "failed"
                    || (e.status == "posted" && e.event.as_deref() == Some("COMMENT")));
            let sent_at = self.engine.notifier.sent_at(&e.channels);
            if e.card_final || (!waiting_on_user && sent_at.max(e.queued_at) < horizon) {
                continue;
            }
            let st = match parse_key(&key).and_then(|(r, n)| self.engine.forge.pr_status(&r, n)) {
                Ok(s) => s,
                Err(err) => {
                    warn!("{key}: refresh failed: {err:#}");
                    continue;
                }
            };
            let fin = st.state == "merged" || st.state == "closed";
            let sent = self.engine.refresh(&key, Some(st), false);
            if fin && (sent || self.engine.cfg.notify.active().is_empty()) {
                self.store().with(&key, |e| e.card_final = true); // one last update after merge/close, then stop
                self.store().save();
            }
        }
    }

    pub fn requeue_unfinished(&self) {
        // A direct approval cannot survive a restart; never leave its "busy" flag (which hides the button) behind.
        for key in self.store().keys() {
            self.store().with(&key, |e| e.direct_busy = false);
        }
        for key in self.store().keys() {
            let Some(e) = self.store().get(&key) else {
                continue;
            };
            if e.status == "queued" && e.debounce_until > 0. {
                continue; // collect_todo fetches the current head after restart.
            }
            if !["queued", "reviewing", "retry"].contains(&e.status.as_str()) || e.waiting() {
                continue; // a waiting retry keeps its time; the poll picks it up then
            }
            if e.linked.is_some() {
                self.store().with(&key, |item| {
                    if item.status == "reviewing" {
                        item.attempts = item.attempts.saturating_sub(1);
                    }
                    item.status = "retry".into();
                });
                continue;
            }
            if e.status == "reviewing" {
                // The review was cut off by the restart (quitting Nod, saving settings), not by the engine: it does
                // not use up an attempt, or a later real error would give up without a retry.
                self.store()
                    .with(&key, |e| e.attempts = e.attempts.saturating_sub(1));
            }
            if parse_key(&key).is_ok_and(|(r, _)| !self.engine.allowed(&r)) {
                self.store()
                    .with(&key, |e| e.status = "out_of_scope".into());
                continue;
            }
            match parse_key(&key).and_then(|(r, n)| self.engine.forge.fetch_pr(&r, n)) {
                Ok(pr) if pr.state == "open" && !pr.draft => {
                    info!("{key}: re-queued after restart");
                    self.enqueue(pr);
                }
                Ok(pr) if pr.state != "open" => self.store().with(&key, |e| e.mark_closed()),
                // A draft, or the code host could not be reached (often the case right after sign-in): leave it to a
                // later poll. "queued" would count as handled for this commit, and the PR would wait for a new push.
                // "retry" is picked up again by every path: still requested, reviewed before (recalled), tracked.
                Ok(_) => self.store().with(&key, |e| e.status = "retry".into()),
                Err(err) => {
                    warn!("{key}: could not read PR on restart: {err:#}");
                    self.store().with(&key, |e| e.status = "retry".into());
                }
            }
        }
    }

    // ------------------------------------------------------------ "Approve now"

    pub fn on_action(self: &Arc<Self>, value: Value, ids: ClickIds) -> Result<Option<Value>> {
        let lang = self.engine.cfg.language.clone();
        let key = value["key"].as_str().unwrap_or_default().to_string();
        info!("button {} on {key}", value["action"]);
        let action = value["action"].as_str().unwrap_or_default();
        if !matches!(action, "approve" | "feedback" | "review_again") {
            return Ok(None);
        }
        let e = self
            .store()
            .get(&key)
            .ok_or_else(|| anyhow!(t(&lang, "direct.unknown_pr")))?;
        if !self.engine.notifier.may_act(&ids, &e) {
            warn!(
                "{key}: rejected click (message {}, chat {})",
                ids.message_id, ids.chat_id
            );
            return Err(anyhow!(t(&lang, "direct.not_you")));
        }
        let sha = value["sha"].as_str().unwrap_or_default().to_string();
        if action != "approve" {
            let (repo, number) = parse_key(&key)?;
            let run = value["run"].as_str().unwrap_or_default();
            let stale = || {
                anyhow!(if lang == "en" {
                    "This card is no longer current."
                } else {
                    "此卡片已过期。"
                })
            };
            let current = |e: &crate::record::Entry| {
                e.status == "posted"
                    && !e.direct_busy
                    && !e.aborted
                    && !run.is_empty()
                    && e.run_id == run
                    && e.verdict_sha == sha
                    && e.sha == sha
                    && e.verdict.as_ref().is_some_and(|v| v.meta.feishu_feedback)
                    && e.last_pr_status.as_ref().is_none_or(|s| {
                        (s.head.is_empty() || s.head == sha)
                            && (s.state.is_empty() || s.state == "open")
                    })
                    && !ids.message_id.is_empty()
                    && self
                        .engine
                        .notifier
                        .sent_message(&e.channels, &ids.message_id)
            };
            if !current(&e)
                || !self
                    .engine
                    .cfg
                    .review
                    .quality_for(&repo)
                    .is_some_and(|q| q.account == self.account && q.feishu_feedback)
            {
                return Err(stale());
            }
            if action == "review_again" {
                if e.linked.is_some() || !self.engine.allowed(&repo) {
                    return Err(stale());
                }
                let pr = self.engine.forge.fetch_pr(&repo, number)?;
                if pr.head != sha
                    || pr.key() != key
                    || pr.state != "open"
                    || pr.draft
                    || !pr.base.eq(&e.base_ref)
                {
                    return Err(stale());
                }
                if !self.enqueue_if(pr, false, |entry| {
                    if !current(entry) {
                        return false;
                    }
                    entry.reset_for_rereview();
                    true
                }) {
                    return Err(stale());
                }
                return Ok(None);
            }
            let label = value["label"].as_str().unwrap_or_default();
            let issue = value["issue"].as_str().unwrap_or_default();
            if !matches!(label, "false_positive" | "fixed")
                || issue.is_empty()
                || !e.verdict.as_ref().is_some_and(|v| {
                    crate::notify::feishu::feedback_targets(v)
                        .iter()
                        .any(|f| f.identity() == issue)
                })
            {
                return Err(stale());
            }
            // Same button on the same card is one event, even if the
            // transport delivers it twice. No card action can approve a hint.
            let actor = crate::review_task::digest(serde_json::to_vec(&(
                &ids.open_id,
                &ids.union_id,
                &ids.user_id,
            ))?);
            let id = crate::review_task::digest(serde_json::to_vec(&(
                &self.account,
                &ids.message_id,
                run,
                issue,
                label,
                &actor,
            ))?);
            let request = crate::feedback::FeedbackRequest {
                account: self.account.clone(),
                key,
                head: sha,
                run: run.into(),
                issue: issue.into(),
                prev: String::new(),
                event: id[..32].into(),
                action: label.into(),
                note: String::new(),
            };
            let mut db = crate::db::connect(&self.db)?;
            crate::feedback::record_from(
                &mut db,
                &request,
                now(),
                &format!("feishu:{}", &actor[..16]),
            )
            .map_err(|_| stale())?;
            return Ok(None);
        }
        let start = self.store().with(&key, |e| {
            if e.direct_busy {
                return false; // double click: ignore
            }
            e.direct_busy = true;
            e.action_msg = t(&lang, "direct.working");
            true
        });
        if start {
            let me = self.clone();
            let k = key.clone();
            thread::spawn(move || me.engine.direct_approve(&k, &sha));
        }
        let mut e = self.store().get(&key).unwrap_or_default();
        self.engine.prepare_notification(&mut e);
        Ok(self
            .engine
            .notifier
            .render_for(&key, &e, e.last_pr_status.as_ref()))
    }

    /// Whether a click on message `message_id` belongs to this account's PR `key`.
    fn owns(&self, key: &str, message_id: &str) -> bool {
        self.store().get(key).is_some_and(|e| {
            message_id.is_empty() || self.engine.notifier.sent_message(&e.channels, message_id)
        })
    }

    pub fn start_refresher(self: &Arc<Self>) {
        let me = self.clone();
        let every = Duration::from_secs_f64(self.engine.cfg.daemon.refresh_seconds);
        thread::Builder::new()
            .name("refresher".into())
            .spawn(move || loop {
                me.refresh_all();
                thread::sleep(every);
            })
            .unwrap();
    }

    pub fn run_forever(self: &Arc<Self>) -> ! {
        self.start_worker();
        self.start_refresher();
        self.requeue_unfinished();
        let every = Duration::from_secs_f64(self.engine.cfg.daemon.poll_seconds);
        // when the current run of network failures began: one dropped connection is not worth a notification
        let mut offline_since: Option<f64> = None;
        let mut delay = every;
        loop {
            match self.poll_once() {
                Ok(()) => {
                    offline_since = None;
                    delay = every;
                    write_health(&self.account, None);
                }
                Err(e) => {
                    let raw = format!("{e:#}");
                    error!("{}: poll failed: {raw}", self.account);
                    write_health(&self.account, Some(&raw));
                    delay = if crate::forge::is_rate_limited(&raw) || crate::forge::is_network(&raw)
                    {
                        delay
                            .saturating_mul(2)
                            .min(Duration::from_secs(300))
                            .max(every)
                    } else {
                        every
                    };
                    match alert_for(&raw, &mut offline_since, now()) {
                        Some(Outage::Other) => self.engine.alert(&raw),
                        Some(Outage::Offline(min)) => self.engine.alert_offline(min, &raw),
                        Some(Outage::RateLimited(min)) => self.engine.alert_rate_limited(min, &raw),
                        None => {}
                    }
                }
            }
            wait_for_work(&self.db, &self.account, delay);
        }
    }
}

/// The engine and model of a hand-over line's `~engine~model-in-hex` part.
fn parse_pick(p: &str) -> Option<(String, String)> {
    let (engine, hex) = p.split_once('~').unwrap_or((p, ""));
    if engine.is_empty() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect();
    Some((engine.to_string(), String::from_utf8(bytes?).ok()?))
}

/// The `~engine~model-in-hex` part that asks for an engine (and model) on a hand-over line: hex, so a model name
/// with spaces or slashes survives the whitespace-separated queue.
pub fn pick_suffix(engine: &str, model: &str) -> String {
    let hex: String = model.bytes().map(|b| format!("{b:02x}")).collect();
    format!("~{engine}~{hex}")
}

/// Network failures in a row this long before anyone is told: a dropped TLS handshake usually heals by the next poll.
const OFFLINE_ALERT_MIN: f64 = 10.0;

#[derive(Debug, PartialEq)]
enum Outage {
    /// Not a network hiccup (signed out, no access, …): tell at once.
    Other,
    /// The code host has been unreachable for this many minutes.
    Offline(u64),
    /// GitHub has been rate limiting this account for this many minutes.
    RateLimited(u64),
}

/// Whether a failed poll is worth a notification now, keeping track of how long the network has been failing.
fn alert_for(raw: &str, offline_since: &mut Option<f64>, at: f64) -> Option<Outage> {
    let limited = crate::forge::is_rate_limited(raw);
    if !limited && !crate::forge::is_network(raw) {
        *offline_since = None;
        return Some(Outage::Other);
    }
    let since = *offline_since.get_or_insert(at);
    let min = (at - since) / 60.0;
    (min >= OFFLINE_ALERT_MIN).then_some(if limited {
        Outage::RateLimited(min as u64)
    } else {
        Outage::Offline(min as u64)
    })
}

/// Sleep until the next poll, but start at once when the window hands over a PR to review: someone who pastes a
/// link should not wait for the next round.
pub fn wait_for_work(db: &std::path::Path, account: &str, every: Duration) {
    let until = std::time::Instant::now() + every;
    let tick = Duration::from_millis(500).min(every);
    let mut conn = crate::db::connect(db).ok();
    while std::time::Instant::now() < until {
        if let Some(c) = conn.as_mut() {
            if crate::db::take(c, account, crate::db::kind::WAKE).is_ok_and(|w| !w.is_empty()) {
                return;
            }
        }
        thread::sleep(tick);
    }
}

/// The heartbeat (a database value): when the last poll ended and whether it worked, overall and per account. The desktop app shows it
/// in the tray and window.
///
/// `fails` counts consecutive failures, so the app can ride out one flaky request without turning red.
pub fn write_health(account: &str, error: Option<&str>) {
    static STATE: Mutex<Option<serde_json::Map<String, Value>>> = Mutex::new(None);
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let accounts = g.get_or_insert_with(serde_json::Map::new);
    let prev = accounts
        .get(account)
        .and_then(|v| v["fails"].as_u64())
        .unwrap_or(0);
    let fails = if error.is_some() { prev + 1 } else { 0 };
    accounts.insert(
        account.to_string(),
        json!({"at": now(), "ok": error.is_none(), "error": error, "fails": fails}),
    );
    // overall: the worst account (most consecutive failures)
    let worst = accounts
        .iter()
        .filter(|(_, v)| v["ok"] == false)
        .max_by_key(|(_, v)| v["fails"].as_u64().unwrap_or(0));
    let many = accounts.len() > 1;
    let worst_id = worst.map(|(id, _)| id.clone());
    let (ok, err, worst_fails) = match worst {
        Some((id, v)) => (
            false,
            v["error"].as_str().map(|e| {
                if many {
                    format!("{id}: {e}")
                } else {
                    e.to_string()
                }
            }),
            v["fails"].as_u64().unwrap_or(1),
        ),
        None => (true, None, 0),
    };
    let v = json!({"at": now(), "pid": std::process::id(), "ok": ok, "error": err, "fails": worst_fails,
                   "account": worst_id, "accounts": accounts});
    if let Err(e) = crate::db::set_value("heartbeat", &v.to_string()) {
        warn!("writing the heartbeat failed: {e:#}");
    }
}

/// Where this account's checkouts go: a dry run from the window keeps apart from the worker's.
pub fn workspace(cfg: &Config, account: &str, forge: Arc<dyn Forge>) -> Workspace {
    Workspace {
        forge,
        account: account.to_string(),
        root: crate::reviewer::workspace_root(cfg.dry_run),
    }
}

/// Background accounts retry on startup. A one-off review reports the error to its caller
/// immediately and never publishes a heartbeat on behalf of the background process.
pub fn build_engine(
    mut cfg: Config,
    acc: &ForgeAccount,
    store: Store,
    retry_login: bool,
) -> Result<Engine> {
    cfg.review.quality.retain(|q| q.account == acc.id);
    let forge: Arc<dyn Forge> = crate::forge::make(acc, &cfg)?;
    // The network may be down when the app starts (boot, resume, flaky link): keep trying instead of exiting.
    let mut delay = 10;
    let me = loop {
        let err = match forge.current_user() {
            Ok(me) if !me.is_empty() => break me,
            Ok(_) => anyhow!("the code host returned an empty login"),
            Err(e) => e,
        };
        if !retry_login {
            return Err(err);
        }
        warn!(
            "{}: cannot reach the code host yet ({err:#}); retrying in {delay}s",
            acc.id
        );
        write_health(&acc.id, Some(&format!("{err:#}")));
        std::thread::sleep(Duration::from_secs(delay));
        delay = (delay * 2).min(300);
    };
    let notifier = notify::make(&cfg, &me);
    let reviewer = Arc::new(Router {
        ws: Arc::new(workspace(&cfg, &acc.id, forge.clone())),
        platform: platform(&acc.kind),
        me: me.clone(),
    });
    Ok(Engine {
        cfg,
        store: Arc::new(store),
        me,
        forge,
        reviewer,
        notifier,
    })
}

/// One listener for "Approve now" clicks, handing each click to the account whose card was clicked.
fn start_shared_listener(
    daemons: Arc<Mutex<Vec<Arc<Daemon>>>>,
    notifier: Arc<dyn notify::Notifier>,
    lang: String,
) {
    thread::Builder::new()
        .name("listener".into())
        .spawn(move || loop {
            let cb = |v: Value, ids: ClickIds| {
                let key = v["key"].as_str().unwrap_or_default().to_string();
                let owner = daemons
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|d| d.owns(&key, &ids.message_id))
                    .cloned();
                match owner {
                    Some(d) => d.on_action(v, ids),
                    None => Err(anyhow!(t(&lang, "direct.unknown_pr"))),
                }
            };
            match notifier.listen(&cb) {
                Ok(()) => warn!("notification listener returned; reconnecting in 15s"),
                Err(e) => error!("notification listener: {e:#}; reconnecting in 15s"),
            }
            thread::sleep(Duration::from_secs(15));
        })
        .unwrap();
}

/// Check each enabled account before opening its store. Never turn a rejected explicit
/// account list into an empty config, which would silently select the legacy GitHub account.
fn poll_accounts(cfg: &Config) -> Result<Vec<ForgeAccount>> {
    let mut accounts = Vec::new();
    let mut errors = Vec::new();
    for acc in cfg.accounts().into_iter().filter(|a| a.enabled) {
        match cfg.validate_account(&acc) {
            Ok(()) => accounts.push(acc),
            Err(e) => {
                warn!("skipping code host account: {e}");
                errors.push(e.to_string());
            }
        }
    }
    if accounts.is_empty() {
        return Err(anyhow!(
            "invalid configuration: no usable code host account\n  - {}",
            errors.join("\n  - ")
        ));
    }
    Ok(accounts)
}

pub fn run(cfg: Config) -> Result<()> {
    let accounts = poll_accounts(&cfg)?;
    let Some(_lock) = try_lock() else {
        return Err(anyhow!(
            "another Nod process is already reviewing (pid {})",
            running_pid()
        ));
    };
    fs::write(
        paths::data_dir().join("daemon.pid"),
        std::process::id().to_string(),
    )?;
    let daemons: Arc<Mutex<Vec<Arc<Daemon>>>> = Arc::new(Mutex::new(vec![]));
    let listener = notify::make(&cfg, "");
    if listener.supports_actions() {
        start_shared_listener(daemons.clone(), listener, cfg.language.clone());
    }
    for acc in accounts {
        let cfg = cfg.clone();
        let daemons = daemons.clone();
        thread::Builder::new()
            .name(format!("account-{}", acc.id))
            .spawn(move || {
                let started = (|| -> Result<Arc<Daemon>> {
                    let engine = build_engine(cfg, &acc, Store::open(None, &acc.id)?, true)?;
                    info!(
                        "daemon started pid={} account={} ({}) user={} channels={:?}",
                        std::process::id(),
                        acc.id,
                        acc.kind,
                        engine.me,
                        engine.cfg.notify.active()
                    );
                    Ok(Daemon::for_account(&acc.id, engine))
                })();
                match started {
                    Ok(d) => {
                        daemons.lock().unwrap().push(d.clone());
                        d.run_forever()
                    }
                    // a bad account (unknown plugin, unreadable state) is reported; the others keep going
                    Err(e) => {
                        error!("{}: {e:#}", acc.id);
                        write_health(&acc.id, Some(&format!("{e:#}")));
                    }
                }
            })?;
    }
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, kind: &str) -> ForgeAccount {
        ForgeAccount {
            id: id.into(),
            kind: kind.into(),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn invalid_or_unsupported_hosts_do_not_block_github() {
        let github = account("github", "github");
        let mut bad_url = account("work", "gitlab");
        bad_url.url = "https://host/api/v4".into();
        let mut disabled = account("off", "unknown");
        disabled.enabled = false;
        let cfg = Config {
            forges: vec![
                bad_url,
                github.clone(),
                account("other", "future"),
                disabled,
            ],
            ..Default::default()
        };
        let saved = crate::config::dumps(&cfg);
        let errors = cfg.clone().validate().unwrap_err().to_string();
        assert!(errors.contains("forges.work") && errors.contains("forges.other"));
        let runtime = crate::config::parse(&saved)
            .unwrap()
            .validate_shared()
            .unwrap();
        assert_eq!(poll_accounts(&runtime).unwrap(), [github]);
        assert_eq!(runtime.forges, cfg.forges);
        assert!(crate::forge::make(&runtime.forges[0], &runtime).is_err());
    }

    #[test]
    fn invalid_github_and_colliding_ids_do_not_block_gitlab() {
        let gitlab = account("work", "gitlab");
        let mut cfg = Config {
            forges: vec![
                account("bad id", "github"),
                account("shared", "github"),
                account("shared", "gitlab"),
                gitlab.clone(),
            ],
            ..Default::default()
        };
        assert_eq!(poll_accounts(&cfg).unwrap(), [gitlab]);
        cfg.approve.mode = "invalid".into();
        assert!(cfg
            .validate_shared()
            .unwrap_err()
            .to_string()
            .contains("approve.mode"));
    }

    #[test]
    fn only_legacy_configs_default_to_github() {
        let mut cfg = Config::default();
        assert_eq!(poll_accounts(&cfg).unwrap(), [account("github", "github")]);
        cfg.forges = vec![account("unsupported", "future")];
        let e = poll_accounts(&cfg).unwrap_err().to_string();
        assert!(e.contains("forges.unsupported") && e.contains("unknown kind"));
        cfg.forges[0].enabled = false;
        assert!(cfg.validate_shared().is_err());
    }

    #[test]
    fn a_handed_over_pr_wakes_the_poll_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("nod.db");
        let c = crate::db::open_at(&db).unwrap();
        // a PR that is still tracked must not keep waking the loop
        crate::db::push(&c, "github", crate::db::kind::TRACK, &["o/r#1".into()]).unwrap();
        let t = std::time::Instant::now();
        wait_for_work(&db, "github", Duration::from_millis(300));
        assert!(t.elapsed() >= Duration::from_millis(300));
        crate::db::hand_over(&db, "work", crate::db::kind::TRACK, &["o/r#2".into()]).unwrap();
        let t = std::time::Instant::now();
        wait_for_work(&db, "github", Duration::from_millis(800));
        assert!(
            t.elapsed() >= Duration::from_millis(800),
            "another account's hand-over"
        );
        crate::db::hand_over(&db, "github", crate::db::kind::TRACK, &["o/r#3".into()]).unwrap();
        let t = std::time::Instant::now();
        wait_for_work(&db, "github", Duration::from_secs(30));
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}

#[cfg(test)]
mod alert_tests {
    use super::*;

    const TLS: &str =
        "GET /search/issues: Connection Failed: tls connection init failed: unexpected end of file";

    #[test]
    fn a_dropped_connection_is_told_only_when_it_lasts() {
        let mut since = None;
        assert_eq!(alert_for(TLS, &mut since, 1000.0), None);
        assert_eq!(alert_for(TLS, &mut since, 1000.0 + 9.0 * 60.0), None);
        assert_eq!(
            alert_for(TLS, &mut since, 1000.0 + 12.0 * 60.0),
            Some(Outage::Offline(12))
        );
        // anything else is told at once, and ends the outage
        assert_eq!(
            alert_for("401 Bad credentials", &mut since, 2000.0),
            Some(Outage::Other)
        );
        assert_eq!(since, None);
    }

    #[test]
    fn a_picked_engine_and_model_survive_the_queue() {
        let line = format!("o/r#1!{}", pick_suffix("kimi", "cc relay/claude opus"));
        assert!(!line.contains(' '), "{line}");
        let (key, p) = line.split_once('~').unwrap();
        assert_eq!(key, "o/r#1!");
        assert_eq!(
            parse_pick(p),
            Some(("kimi".into(), "cc relay/claude opus".into()))
        );
        assert_eq!(
            parse_pick(&pick_suffix("api:ds", "")[1..]),
            Some(("api:ds".into(), String::new()))
        );
        assert_eq!(parse_pick("~zz"), None);
    }

    #[test]
    fn a_rate_limit_is_waited_out_before_anyone_is_told() {
        // what a poll during the limit reports, as it was logged
        let limited = "GET /search/issues?q=x: HTTP 403: { \"message\": \"You have exceeded a secondary rate limit. Please wait a few minutes before you try again.\" }";
        let paused = "GitHub rate limit: paused until 03:12 (GitHub asked Nod to slow down)";
        let mut since = None;
        assert_eq!(alert_for(limited, &mut since, 1000.0), None);
        assert_eq!(alert_for(paused, &mut since, 1000.0 + 9.0 * 60.0), None);
        assert_eq!(
            alert_for(paused, &mut since, 1000.0 + 11.0 * 60.0),
            Some(Outage::RateLimited(11))
        );
    }
}
