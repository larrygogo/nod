//! Checkpoint approval and each comment separately on GitLab and Gitee.
use super::{AlreadySubmitted, Engine, Intent, Stage};
use crate::forge::parts::{Progress, Step, Write, Writer};
use crate::forge::{Pr, ReviewReceipt};
use crate::i18n::t;
use crate::record::Entry;
use crate::{review, warn};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde_json::Value;

impl Intent {
    fn still_current(&self, e: &Entry) -> bool {
        e.run_id == self.run_id
            && (e.sha == self.head || (self.stage == Stage::Direct && e.sha.is_empty()))
            && (self.stage == Stage::Direct
                || (e.base_ref == self.branch
                    && !e.aborted
                    && !e.coverage_blocked
                    && !matches!(e.status.as_str(), "closed" | "stale" | "aborted")))
    }

    fn vote_receipt(&self, pr: &Pr) -> Option<ReviewReceipt> {
        Some(ReviewReceipt {
            event: "APPROVE".into(),
            id: self.parts.as_ref()?.vote_id()?,
            url: pr.url.clone(),
        })
    }
}

impl Engine {
    fn checkpoint_part(&self, pr: &Pr, intent: &mut Intent, parts: &Progress) -> Result<()> {
        let mut next = intent.clone();
        next.parts = Some(parts.clone());
        self.store.entry_tx(&pr.key(), |tx, e| {
            ensure!(
                tx.execute(
                    "UPDATE review_effects SET intent=?2
                     WHERE id=?1 AND intent=?3 AND state IN ('sending','attention')",
                    params![
                        intent.id,
                        serde_json::to_string(&next)?,
                        serde_json::to_string(intent)?
                    ],
                )? == 1,
                "review delivery changed in another worker"
            );
            // Recording the vote cannot wait for the summary. A failed comment
            // must not hide the approval or lose its withdrawal identity.
            if let Some(receipt) = next
                .vote_receipt(pr)
                .filter(|_| intent.vote_receipt(pr).is_none())
            {
                next.apply(e, &receipt, self.forge.owns_approval(receipt.id));
            } else if parts.vote == Step::Sending
                || parts.notes.values().any(|s| *s == Step::Sending)
            {
                ensure!(intent.still_current(e), "review superseded before delivery");
            }
            Ok(())
        })?;
        *intent = next;
        Ok(())
    }

    fn check_part(&self, pr: &Pr, intent: &Intent, write: Write) -> Result<()> {
        let latest = self.forge.fetch_pr(&pr.repo, pr.number)?;
        let e = self.store.get(&pr.key()).context("missing review")?;
        if intent.stage != Stage::Direct {
            self.linked_write(&e, &intent.event)?;
            ensure!(
                e.linked.is_none() || write != Write::Vote,
                "linked votes disabled"
            );
        }
        ensure!(
            !self.cfg.dry_run
                && self.allowed(&pr.repo)
                && intent.still_current(&e)
                && latest.state == "open"
                && !latest.draft
                && latest.head == intent.head
                && latest.base == intent.branch
                && latest.author == pr.author
                // A batch already checked its merge base at entry. Avoid a
                // Git fetch per line unless the target tip itself changes.
                && (intent.merge_base.is_empty()
                    || (write == Write::Inline && pr.base_sha == latest.base_sha)
                    || self.reviewer.current_merge_base(&latest)? == intent.merge_base),
            "review target changed or blocked"
        );
        if write == Write::Vote {
            let eligible = match intent.stage {
                Stage::Early => false,
                Stage::Direct => !latest.author.eq_ignore_ascii_case(&self.me),
                Stage::Fallback => {
                    let repo_cfg = self.cfg.for_repo(&latest.repo, &self.me);
                    !repo_cfg.review.required_checks(&latest.repo, &self.me)
                        && review::always_approve(&repo_cfg, &latest, &self.me)
                }
                Stage::Final => {
                    let verdict = e.verdict.as_ref().context("missing review verdict")?;
                    let (ci, _) = self.review_ci(&latest, &e)?;
                    review::decide(&self.cfg, &latest, verdict, &ci, &self.me).0 == "APPROVE"
                }
            };
            ensure!(eligible, "approval conditions changed");
        }
        Ok(())
    }

    pub(super) fn send_parts(
        &self,
        pr: &Pr,
        mut intent: Intent,
        body: &Value,
    ) -> Result<ReviewReceipt> {
        let progress = intent.parts.clone().context("missing review progress")?;
        ensure!(
            self.forge.multipart()
                && !intent.login.is_empty()
                && self
                    .forge
                    .current_user()?
                    .eq_ignore_ascii_case(&intent.login)
                && progress.author == pr.author
                && progress.digest == Progress::digest(body)
                && review::find_secrets(body).is_empty(),
            "review content changed or blocked"
        );
        let before = intent.clone();
        let result = self.forge.post_parts(
            pr,
            body,
            &mut Writer {
                id: &before.id,
                progress,
                save: &mut |p| self.checkpoint_part(pr, &mut intent, p),
                check: &|write| self.check_part(pr, &before, write),
            },
        );
        let (url, id) = match result {
            Ok(receipt) => receipt,
            Err(err) => {
                if let Some(vote) = intent
                    .vote_receipt(pr)
                    .filter(|_| before.vote_receipt(pr).is_none())
                {
                    // Let the caller stop a running review and report approval.
                    // The pending effect remains on the daemon's recovery queue.
                    warn!("{}: approved, comments pending: {err:#}", pr.key());
                    return Ok(vote);
                }
                return Err(err);
            }
        };
        let receipt = ReviewReceipt {
            url,
            id,
            event: intent.event.clone(),
        };
        ensure!(
            self.commit_receipt(&pr.key(), &intent, &receipt)?,
            AlreadySubmitted(t(self.lang(), "note.delivery_previous"))
        );
        Ok(receipt)
    }

    pub(super) fn resume_parts(&self, pr: &Pr, intent: Intent) -> Result<Option<Stage>> {
        let key = pr.key();
        let e = self.store.get(&key).context("missing review")?;
        let parts = intent.parts.as_ref().context("missing review progress")?;
        ensure!(
            self.allowed(&pr.repo) && self.forge.multipart(),
            "delivery disabled"
        );
        let changed = pr.head != intent.head
            || pr.base != intent.branch
            || (!intent.merge_base.is_empty()
                && self.reviewer.current_merge_base(pr)? != intent.merge_base);
        if changed || !intent.still_current(&e) || pr.state != "open" || pr.author != parts.author {
            // A missing response to a vote cannot be resolved from the new
            // revision's approval state. Keep that case for manual inspection.
            ensure!(
                parts.vote != Step::Sending,
                "{}",
                t(self.lang(), "note.delivery_unknown")
            );
            // Withdraw any delayed approval before retiring the effect so a
            // transient dismiss failure stays retryable on recovery.
            if changed && pr.state == "open" && intent.stage != Stage::Direct {
                if let Some(vote) = intent
                    .vote_receipt(pr)
                    .filter(|v| e.approve_ids.contains(&v.id))
                {
                    self.withdraw_delayed_vote(pr, &intent, &vote, intent.still_current(&e))?;
                }
            }
            self.store.entry_tx(&key, |tx, _| {
                ensure!(
                    tx.execute(
                        "UPDATE review_effects SET state='superseded'
                     WHERE id=?1 AND intent=?2 AND state IN ('sending','attention')",
                        params![intent.id, serde_json::to_string(&intent)?]
                    )? == 1,
                    "delivery changed during recovery"
                );
                Ok(())
            })?;
            return Ok(None);
        }
        ensure!(!pr.draft, "review is now a draft");
        // Reconstruct from the original run. No prompt, patch or second copy
        // of the submitted review text is needed in the delivery journal.
        let stage = intent.stage;
        let body = match stage {
            Stage::Direct => self.direct_body(pr, &e),
            Stage::Fallback => {
                self.fallback_body(pr, e.error.as_deref().context("missing failure details")?)
            }
            Stage::Early | Stage::Final => self.review_body(
                pr,
                e.verdict.as_ref().context("missing review verdict")?,
                &intent.event,
                &e.reasons,
                stage == Stage::Final && e.comment_sha == pr.head,
            )?,
        };
        self.send_parts(pr, intent, &body)?;
        Ok(Some(stage))
    }
}
