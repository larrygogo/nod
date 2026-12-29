//! Durable review submissions. A missing reply is never permission to repeat a write.
use super::{Engine, Store};
use crate::forge::{Pr, Rejection, ReviewReceipt};
use crate::i18n::t;
use crate::record::Entry;
use crate::{db, review, util::now, warn};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

mod multipart;

#[derive(Debug)]
pub(super) struct AlreadySubmitted(String);

impl std::fmt::Display for AlreadySubmitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AlreadySubmitted {}

fn endpoint_id(endpoint: &str) -> String {
    format!("{:x}", Sha256::digest(endpoint.as_bytes()))
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Stage {
    Early,
    Final,
    Fallback,
    Direct,
}

#[derive(Clone, Serialize, Deserialize)]
struct Intent {
    id: String,
    run_id: String,
    endpoint: String,
    login: String,
    head: String,
    branch: String,
    merge_base: String,
    stage: Stage,
    event: String,
    version: u32,
    #[serde(default)]
    findings_posted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parts: Option<crate::forge::parts::Progress>,
}

impl Intent {
    fn marker(&self) -> String {
        format!("<!-- nod-review v1 id={} -->", self.id)
    }

    fn scope(&self) -> String {
        // Automatic approval after an outage is the same vote as a normal approval.
        let phase = match self.stage {
            Stage::Early => "early",
            Stage::Direct => "direct",
            Stage::Final | Stage::Fallback if self.event == "APPROVE" => "approval",
            Stage::Final | Stage::Fallback => "final",
        };
        json!([self.endpoint, self.branch, self.merge_base, phase]).to_string()
    }

    fn apply(&self, e: &mut Entry, receipt: &ReviewReceipt, owns: bool) -> bool {
        let direct = self.stage == Stage::Direct;
        let current = e.run_id == self.run_id
            && (e.sha.is_empty() || e.sha == self.head)
            && (direct
                || (!e.aborted
                    && !matches!(e.status.as_str(), "closed" | "stale" | "aborted")
                    && e.base_ref == self.branch));
        if receipt.event == "APPROVE" && owns {
            if direct && !current {
                if e.direct_approve_id != Some(receipt.id)
                    && !e.prior_direct_ids.contains(&receipt.id)
                {
                    e.prior_direct_ids.push(receipt.id);
                }
            } else if direct {
                if let Some(old) = e.direct_approve_id.replace(receipt.id) {
                    if old != receipt.id && !e.prior_direct_ids.contains(&old) {
                        e.prior_direct_ids.push(old);
                    }
                }
            } else if !e.approve_ids.contains(&receipt.id) {
                e.approve_ids.push(receipt.id);
            }
        }
        // Never fall back to the latest same-SHA round. It may be a different run.
        if current && self.stage != Stage::Early {
            e.record_outcome(&self.head, &receipt.event, &receipt.url, direct);
        }
        if let Some(r) = e
            .rounds
            .iter_mut()
            .rev()
            .find(|r| r.run_id == self.run_id && r.sha == self.head && r.error.is_none())
        {
            if self.stage == Stage::Early {
                r.comment_url = Some(receipt.url.clone());
                r.comment_id = Some(receipt.id);
            } else {
                r.review_id = Some(receipt.id);
                if self.findings_posted {
                    r.findings_posted = true;
                }
                if let Some(parts) = &self.parts {
                    r.comments_pending = !parts.summary_confirmed();
                }
                if !current {
                    r.event = Some(receipt.event.clone());
                    r.url = Some(receipt.url.clone());
                    r.direct = direct;
                }
            }
        }
        if !current {
            return false;
        }
        e.review_url = Some(receipt.url.clone());
        e.post_attempts = 0;
        if self.stage != Stage::Fallback
            || self.parts.as_ref().is_none_or(|p| p.summary_confirmed())
        {
            e.error = None;
        }
        if self.stage == Stage::Early {
            e.comment_sha.clone_from(&self.head);
            if e.status == "failed" && !e.coverage_blocked {
                e.status = "reviewed".into();
            }
            return true;
        }
        e.event = Some(receipt.event.clone());
        // Completing a delayed summary does not change when the vote took effect.
        let completing_vote = self
            .parts
            .as_ref()
            .is_some_and(|p| p.vote_id().is_some() && p.summary_confirmed());
        if !completing_vote || e.posted_at == 0.0 {
            e.posted_at = now();
        }
        e.ci_deadline = 0.0;
        if direct {
            e.aborted = true;
            e.sha.clone_from(&self.head);
            e.direct_at = e.posted_at;
            e.status = "direct_approved".into();
            e.action_msg.clear();
        } else {
            e.status = "posted".into();
            if self.stage == Stage::Fallback {
                e.reasons.clear();
            }
        }
        true
    }
}

impl Store {
    fn pending_review(&self, key: &str, head: &str) -> Result<Option<Intent>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let text: Option<String> = conn
            .query_row(
                "SELECT intent FROM review_effects WHERE account=?1 AND key=?2 AND head=?3
             AND state IN ('sending', 'attention')",
                [&self.account, key, head],
                |row| row.get(0),
            )
            .optional()?;
        text.map(|t| serde_json::from_str(&t))
            .transpose()
            .map_err(Into::into)
    }

    fn due_receipts(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut q = conn.prepare(
            "SELECT key,head FROM review_effects
            WHERE account=?1 AND state='sending' AND check_at<=?2 ORDER BY check_at",
        )?;
        let rows = q.query_map(params![self.account, now()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

impl Engine {
    /// A direct vote, an outage fallback or a superseded run may no longer
    /// have a finish worker. Recover those receipts independently of the queue.
    pub(crate) fn recover_deliveries(&self) -> Result<()> {
        if self.cfg.dry_run || self.forge.review_endpoint().is_none() {
            return Ok(());
        }
        for (key, head) in self.store.due_receipts()? {
            let lock = self.store.pr_lock(&key);
            let Ok(_guard) = lock.try_lock() else {
                continue;
            };
            let Some(e) = self.store.get(&key) else {
                continue;
            };
            if e.sha == head
                && matches!(e.status.as_str(), "reviewed" | "awaiting_ci")
                && !e.aborted
            {
                continue; // finish_safe owns these, including its normal retry delay
            }
            let (repo, number) = crate::forge::split_key(&key)?;
            if !self.allowed(&repo) {
                continue;
            }
            let result = self
                .forge
                .fetch_pr(&repo, number)
                .and_then(|pr| self.reconcile_delivery(&pr, &head).map(|stage| (pr, stage)));
            match result {
                Ok((pr, Some(Stage::Final | Stage::Fallback))) => self.notify_receipt(&pr),
                Ok((_, Some(Stage::Direct))) => {
                    crate::util::abort(&self.store.run_key(&key, &head));
                    self.refresh(&key, None, true);
                }
                Ok(_) => {}
                Err(err) => {
                    warn!("{key}: review receipt not confirmed: {err:#}");
                    self.store.entry_tx(&key, |tx, _| {
                        tx.execute(
                            "UPDATE review_effects SET checks=checks+1,check_at=?4,
                        state=CASE WHEN checks+1>=?5 THEN 'attention' ELSE 'sending' END
                        WHERE account=?1 AND key=?2 AND head=?3 AND state='sending'",
                            params![
                                self.store.account,
                                key,
                                head,
                                now() + 300.0,
                                self.cfg.review.max_attempts
                            ],
                        )?;
                        Ok(())
                    })?;
                }
            }
        }
        Ok(())
    }

    /// Consume the exact window request with the effect update. A duplicate
    /// click or delayed queue item cannot settle another delivery on this PR.
    pub(crate) fn resolve_delivery(
        &self,
        queue_id: i64,
        key: &str,
        id: &str,
        resume: bool,
    ) -> Result<()> {
        let lock = self.store.pr_lock(key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.store.entry_tx(key, |tx, e| {
            let consumed = tx.execute(
                "DELETE FROM queue WHERE id=?1 AND account=?2 AND kind=?3",
                params![queue_id, self.store.account, db::kind::APPROVE],
            )?;
            if consumed == 0 {
                return Ok(());
            }
            let run: Option<String> = tx
                .query_row(
                    "UPDATE review_effects SET state=?4,checks=0,check_at=0
                 WHERE account=?1 AND key=?2 AND id=?3 AND state='attention'
                 RETURNING json_extract(intent,'$.run_id')",
                    params![
                        self.store.account,
                        key,
                        id,
                        if resume { "sending" } else { "manual" }
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            if run.as_deref() == Some(&e.run_id) {
                if resume {
                    e.action_msg.clear();
                } else {
                    // A manual acknowledgement is not a remote receipt.
                    // Keep the original effect key, ownership and posted flags.
                    e.action_msg = t(self.lang(), "note.delivery_handled");
                }
            }
            Ok(())
        })
    }

    pub(super) fn delivery_uncertain(&self, key: &str, head: &str) -> bool {
        self.store
            .pending_review(key, head)
            .map_or(true, |r| r.is_some())
    }

    fn commit_receipt(&self, key: &str, intent: &Intent, receipt: &ReviewReceipt) -> Result<bool> {
        ensure!(receipt.event == intent.event, "unexpected review event");
        let owns = receipt.event == "APPROVE" && self.forge.owns_approval(receipt.id);
        self.store.entry_tx(key, |tx, e| {
            ensure!(
                tx.execute(
                    "UPDATE review_effects SET state='sent', receipt=?2
                 WHERE id=?1 AND state IN ('sending', 'attention')",
                    params![intent.id, serde_json::to_string(receipt)?]
                )? == 1,
                "delivery already settled"
            );
            Ok(intent.apply(e, receipt, owns))
        })
    }

    /// Return the stage recovered for this execution. A receipt for a superseded
    /// execution only updates its original history and ownership of the vote.
    pub(super) fn reconcile_delivery(&self, pr: &Pr, head: &str) -> Result<Option<Stage>> {
        if self.cfg.dry_run {
            return Ok(None);
        }
        let key = pr.key();
        let Some(intent) = self.store.pending_review(&key, head)? else {
            return Ok(None);
        };
        let unknown = t(self.lang(), "note.delivery_unknown");
        ensure!(
            self.forge
                .review_endpoint()
                .is_some_and(|endpoint| endpoint_id(endpoint) == intent.endpoint)
                && !intent.login.is_empty()
                && self.me.eq_ignore_ascii_case(&intent.login)
                && self
                    .forge
                    .current_user()
                    .context(unknown.clone())?
                    .eq_ignore_ascii_case(&intent.login),
            "{unknown}"
        );
        if intent.parts.is_some() {
            return self.resume_parts(pr, intent);
        }
        let mut target = pr.clone();
        target.head.clone_from(&intent.head);
        let receipt = self
            .forge
            .lookup_review(&target, &intent.login, &intent.marker())
            .context(unknown.clone())?
            .context(unknown)?;
        let stale_vote = receipt.event == "APPROVE"
            && intent.stage != Stage::Direct
            && self.allowed(&pr.repo)
            && pr.state == "open"
            && (pr.head != intent.head
                || pr.base != intent.branch
                || (!intent.merge_base.is_empty()
                    && self.reviewer.current_merge_base(pr)? != intent.merge_base));
        let current = self.commit_receipt(&key, &intent, &receipt)?;
        if stale_vote && self.forge.owns_approval(receipt.id) {
            self.withdraw_delayed_vote(pr, &intent, &receipt, current)?;
            return Ok(None);
        }
        ensure!(
            current,
            AlreadySubmitted(t(self.lang(), "note.delivery_previous"))
        );
        Ok(Some(intent.stage))
    }

    fn withdraw_delayed_vote(
        &self,
        pr: &Pr,
        intent: &Intent,
        receipt: &ReviewReceipt,
        current: bool,
    ) -> Result<()> {
        let key = pr.key();
        // A newer approval may already exist. Withdraw only this delayed automatic vote.
        if let Err(err) =
            self.forge
                .dismiss_review(pr, receipt.id, &t(self.lang(), "review.dismiss_msg"))
        {
            self.note(
                &key,
                "manual",
                &t(self.lang(), "note.withdraw_failed"),
                Some(&receipt.url),
            );
            return Err(err);
        }
        self.store.with(&key, |e| {
            e.approve_ids.retain(|&id| id != receipt.id);
            for r in &mut e.rounds {
                if r.run_id == intent.run_id && r.review_id == Some(receipt.id) {
                    r.withdrawn = true;
                }
            }
            if current {
                e.status = "stale".into();
                e.event = None;
            }
        });
        self.store.try_save()?;
        Ok(())
    }

    pub(super) fn deliver(
        &self,
        pr: &Pr,
        entry: &Entry,
        stage: Stage,
        mut body: Value,
        base: &str,
    ) -> Result<ReviewReceipt> {
        let key = pr.key();
        let _group_write = entry.linked.as_ref().map(|_| {
            self.store
                .linked_delivery
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        });
        if stage != Stage::Direct {
            self.linked_write(entry, body["event"].as_str().unwrap_or_default())?;
        }
        let mut intent = Intent {
            id: uuid::Uuid::new_v4().simple().to_string(),
            run_id: entry.run_id.clone(),
            endpoint: self
                .forge
                .review_endpoint()
                .map(endpoint_id)
                .unwrap_or_default(),
            login: self.me.clone(),
            head: pr.head.clone(),
            branch: pr.base.clone(),
            merge_base: base.into(),
            stage,
            event: body["event"]
                .as_str()
                .context("missing review event")?
                .into(),
            version: 1,
            findings_posted: body.get("comments").is_some(),
            parts: self
                .forge
                .multipart()
                .then(|| crate::forge::parts::Progress::new(pr, &body)),
        };
        ensure!(
            !self.cfg.dry_run
                && (entry.sha.is_empty() || entry.sha == pr.head)
                && body["commit_id"] == pr.head
                && review::find_secrets(&body).is_empty(),
            "review blocked"
        );
        if intent.endpoint.is_empty() {
            let (url, id) = self.forge.post_review(pr, &body)?;
            let receipt = ReviewReceipt {
                id,
                url,
                event: intent.event.clone(),
            };
            let owns = receipt.event == "APPROVE" && self.forge.owns_approval(id);
            let current = self.store.with(&key, |e| intent.apply(e, &receipt, owns));
            self.store.save();
            ensure!(current, "{}", t(self.lang(), "note.delivery_previous"));
            return Ok(receipt);
        }
        self.store.entry_tx(&key, |tx, e| {
            ensure!(
                e.run_id == entry.run_id
                    && e.sha == entry.sha
                    && e.status == entry.status
                    && (e.sha.is_empty() || e.sha == pr.head)
                    && !self.cfg.dry_run
                    && (stage == Stage::Direct || (!e.aborted && !e.coverage_blocked)),
                "review superseded or blocked"
            );
            e.ensure_run_id();
            intent.run_id.clone_from(&e.run_id);
            let created = tx.execute(
                "INSERT INTO review_effects(id,account,key,head,scope,intent,state)
                 VALUES(?1,?2,?3,?4,?5,?6,'sending') ON CONFLICT DO NOTHING",
                params![
                    intent.id,
                    self.store.account,
                    key,
                    pr.head,
                    match &entry.linked {
                        Some(g) if stage == Stage::Final => format!("linked/{}", g.id),
                        _ => intent.scope(),
                    },
                    serde_json::to_string(&intent)?
                ],
            )?;
            ensure!(
                created == 1,
                AlreadySubmitted(t(self.lang(), "note.delivery_previous"))
            );
            Ok(())
        })?;
        if intent.parts.is_some() {
            return self.send_parts(pr, intent, &body);
        }
        loop {
            let mut marked = body.clone();
            if self.forge.supports_review_marker() {
                marked["body"] = format!(
                    "{}\n\n{}",
                    body["body"].as_str().unwrap_or_default(),
                    intent.marker()
                )
                .into();
            }
            match self.forge.post_review(pr, &marked) {
                Ok((url, id)) => {
                    let receipt = ReviewReceipt {
                        id,
                        url,
                        event: intent.event.clone(),
                    };
                    ensure!(
                        self.commit_receipt(&key, &intent, &receipt)?,
                        "{}",
                        t(self.lang(), "note.delivery_previous")
                    );
                    return Ok(receipt);
                }
                Err(err) => {
                    let Some(rejection) = err.downcast_ref::<Rejection>() else {
                        return Err(err.context(t(self.lang(), "note.delivery_unknown")));
                    };
                    // No request was accepted. Release the claim if rebuilding or
                    // revalidating the replacement fails before another send.
                    let retry = self.replacement(pr, entry, &mut intent, &mut body, *rejection);
                    if !matches!(retry, Ok(true)) {
                        self.store.entry_tx(&key, |tx, _| {
                            tx.execute(
                                "DELETE FROM review_effects WHERE id=?1 AND state='sending'",
                                [&intent.id],
                            )?;
                            Ok(())
                        })?;
                        retry?;
                        return Err(err);
                    }
                    intent.version += 1;
                    let renewed = self.store.entry_tx(&key, |tx, e| {
                        let eligible = e.run_id == intent.run_id
                            && e.matches_pr(pr)
                            && !e.aborted
                            && !e.coverage_blocked;
                        if !eligible
                            || tx.execute(
                                "UPDATE OR IGNORE review_effects SET intent=?2,scope=?3
                             WHERE id=?1 AND state='sending'",
                                params![intent.id, serde_json::to_string(&intent)?, intent.scope()],
                            )? != 1
                        {
                            // The replacement may already be confirmed under its
                            // own phase. The rejected request cannot be pending.
                            tx.execute(
                                "DELETE FROM review_effects WHERE id=?1 AND state='sending'",
                                [&intent.id],
                            )?;
                            return Ok(false);
                        }
                        if rejection == &Rejection::Approval {
                            e.reasons = vec!["approval_rejected".into()];
                        }
                        Ok(true)
                    })?;
                    ensure!(
                        renewed,
                        AlreadySubmitted(t(self.lang(), "note.delivery_previous"))
                    );
                }
            }
        }
    }

    fn replacement(
        &self,
        pr: &Pr,
        entry: &Entry,
        intent: &mut Intent,
        body: &mut Value,
        rejection: Rejection,
    ) -> Result<bool> {
        if !matches!(intent.stage, Stage::Final | Stage::Early) || intent.version >= 3 {
            return Ok(false);
        }
        match rejection {
            Rejection::InlineLocation
                if body["comments"].as_array().is_some_and(|a| !a.is_empty()) =>
            {
                let mut text = body["body"].as_str().unwrap_or_default().to_owned();
                for c in body["comments"].as_array().unwrap() {
                    text.push_str(&format!(
                        "\n\n`{}:{}`\n\n{}",
                        c["path"].as_str().unwrap_or_default(),
                        c["line"],
                        c["body"].as_str().unwrap_or_default()
                    ));
                }
                body["body"] = text.into();
                body["comments"] = json!([]);
            }
            Rejection::Approval if intent.event == "APPROVE" => {
                let v = entry.verdict.as_ref().context("missing review verdict")?;
                if v.dispute_only() {
                    return Ok(false);
                }
                intent.event = "COMMENT".into();
                let footer = review::footer_text(
                    self.lang(),
                    &self.cfg.review,
                    &crate::reviewer::registry::display_name(&v.meta.engine),
                );
                *body = if entry.comment_sha == pr.head {
                    json!({"commit_id":pr.head, "event":"COMMENT", "body":t(self.lang(),"reason.approval_rejected")})
                } else {
                    review::build_review(
                        self.lang(),
                        pr,
                        v,
                        "COMMENT",
                        &["approval_rejected".into()],
                        &Default::default(),
                        footer.as_deref(),
                    )
                };
            }
            _ => return Ok(false),
        }
        if !review::find_secrets(body).is_empty() || !self.allowed(&pr.repo) {
            bail!("replacement review blocked");
        }
        if intent.event == "APPROVE" {
            let ci = self.forge.ci_state(pr)?;
            let v = entry.verdict.as_ref().context("missing review verdict")?;
            ensure!(
                review::decide(&self.cfg, pr, v, &ci, &self.me).0 == "APPROVE",
                "approval conditions changed"
            );
        }
        self.linked_write(entry, &intent.event)?;
        self.ready_to_post(entry, pr)
    }
}
