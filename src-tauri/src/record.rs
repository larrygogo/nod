//! A PR's review record: what was reviewed, what came of it, and the rounds so far. Plain data, stored by `db` and
//! moved along by `engine`.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::PrStatus;
use crate::review::{self, Verdict};
use crate::util::{now, truncate};

/// Notification channels' own records of a PR, by channel (see `Entry::channels`).
pub type Channels = BTreeMap<String, Value>;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub kind: String,
    pub text: String,
}

/// One review of one commit, as the window lists them: what was found and what went up to the code host.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Round {
    pub sha: String,
    /// The common ancestor used to generate diff.patch. Older reviews lack this checkpoint.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub merge_base: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_ref: String,
    /// When the verdict came (or the approval, for one given without a review).
    pub at: f64,
    pub engine: String,
    pub summary: String,
    pub findings: Vec<review::Finding>,
    pub resolved: Vec<review::Resolution>,
    /// The comments posted ahead of an approval that waited for CI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_url: Option<String>,
    /// What was posted as the outcome (APPROVE / COMMENT), and where; none = nothing went up for this round.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The approval was "Approve now" (you), not Nod's rules.
    pub direct: bool,
    /// The approval was withdrawn later.
    pub withdrawn: bool,
    /// The model the engine reviewed with; for a failed round, the one it was set to use (empty = its default).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// The review gave no verdict: why. Retries that fail the same way on the same commit and engine fold into one
    /// round, counted by `tries`, so failures do not push the reviews that worked out of the kept history.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub tries: u32,
    /// Changed files the engine never saw (see `review::Meta::unseen`): a later review of what changed since this one
    /// still has to look at them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unseen: Vec<String>,
    /// Low-value changed files the engine never saw. These also require coverage before a later incremental review
    /// may treat the unchanged part of the PR as already reviewed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unseen_minor: Vec<String>,
    /// The engine said it could not give a trustworthy verdict: a later review starts over instead of building on it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unable: bool,
    /// The review looked at what changed since this commit (the last one reviewed before), not at the whole PR.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub since: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<u64>,
    /// Input tokens of the review's requests, and how many of them the endpoint read from its prompt cache (see
    /// `review::Meta`); none = the engine did not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    pub partial_usage: bool,
}

/// An engine (and model) someone picked for reviewing one commit of a PR.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Pick {
    pub engine: String,
    /// Empty: the engine's own setting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// The commit it was picked for: a newer one goes back to the usual engines.
    pub sha: String,
}

/// Rounds kept per PR (the oldest go first).
const ROUNDS_KEPT: usize = 20;

/// Saved before the first write. A crash can lose the response even if the host created the comment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingProgress {
    pub sha: String,
    pub start_text: String,
}

/// One PR's record. Unknown fields are kept so older/newer versions can share a state file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    /// The engine (and its model, "" = the engine's own default) reviewing now, while the status is "reviewing".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<(String, String)>,
    /// The engine picked for reviewing `pick.sha` by hand, if one was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pick: Option<Pick>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha: String,
    /// Target of the queued review, retained while waiting for CI or recovering.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_ref: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    /// Sticky across retries and worker restarts. A later engine outage cannot
    /// authorize a fallback approval after coverage was known to be incomplete.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub coverage_blocked: bool,
    pub title: String,
    pub url: String,
    pub author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// The commit `verdict` was produced for. A verdict is only ever posted for exactly this commit.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub verdict_sha: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
    pub attempts: u32,
    pub post_attempts: u32,
    /// Times the engine said it is out of quota (or rate limited) for this commit. These do not use up attempts.
    #[serde(skip_serializing_if = "is_zero")]
    pub waits: u32,
    /// The commit whose review comments are already on the code host, posted while the approval waits for CI.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_progress: Option<PendingProgress>,
    /// While waiting for CI: when Nod stops waiting (unix seconds).
    #[serde(skip_serializing_if = "is_zero_f")]
    pub ci_deadline: f64,
    /// A retry waits until this time (unix seconds); 0 = may run now.
    #[serde(skip_serializing_if = "is_zero_f")]
    pub retry_at: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub queued_at: f64,
    pub started_at: f64,
    pub reviewed_at: f64,
    pub posted_at: f64,
    pub direct_at: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub approve_ids: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_approve_id: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prior_direct_ids: Vec<u64>,
    pub aborted: bool,
    pub aborted_review: bool,
    pub direct_busy: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub action_msg: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub draft_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_pr_status: Option<PrStatus>,
    // notification bookkeeping
    pub card_final: bool,
    /// What each notification channel keeps about this PR (the message it sent, what it last showed), by channel.
    /// Only the channels read and write it; to everything else it is opaque.
    #[serde(default, skip_serializing_if = "Channels::is_empty")]
    pub channels: Channels,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run_file: Option<String>,
    /// Every review of this PR, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<Round>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_zero_f(n: &f64) -> bool {
    *n == 0.0
}

impl Entry {
    pub fn matches_pr(&self, pr: &crate::forge::Pr) -> bool {
        self.sha == pr.head && (self.base_ref.is_empty() || self.base_ref == pr.base)
    }

    /// Select a revision without losing known gaps on a retry of the same PR diff.
    pub fn select_revision(&mut self, pr: &crate::forge::Pr) {
        if !self.matches_pr(pr) {
            self.coverage_blocked = false;
        }
        self.sha.clone_from(&pr.head);
        self.base_ref.clone_from(&pr.base);
        self.base_sha.clone_from(&pr.base_sha);
    }

    /// This commit was not approved, but an earlier approval of yours (Nod's, or "Approve now") still counts on the
    /// code host, so the PR can be merged on it. The window, the tray and the notification all call this "Approved".
    pub fn earlier_approval_counts(&self) -> bool {
        self.event.as_deref() != Some("APPROVE")
            && self.status != "direct_approved"
            && (!self.approve_ids.is_empty() || self.direct_approve_id.is_some())
            // what the code host says now: your own approval where it tells (GitHub; someone else's approval does not
            // make yours count), else the PR's decision, else (Gitea) Nod's own record
            && self.last_pr_status.as_ref().is_none_or(|s| match s.mine_approved {
                Some(m) => m,
                None => s.decision.is_empty() || s.decision == "APPROVED",
            })
    }

    /// The latest review that gave a verdict, when it was of an older commit than `head` and can be built on: the next
    /// review then looks at what changed since. None after a fresh start, a review that could not conclude, or when
    /// the latest verdict is for `head` itself (reviewing the same commit again starts over).
    pub fn reviewed_before(&self, head: &str) -> Option<&Round> {
        self.rounds
            .iter()
            .rev()
            // a round with neither is an approval that went up without a review
            .find(|r| r.error.is_none() && !(r.engine.is_empty() && r.summary.is_empty()))
            .filter(|r| r.sha != head && !r.unable)
    }

    /// The latest round for `sha` that is not a failed review, if there is one.
    pub fn round_mut(&mut self, sha: &str) -> Option<&mut Round> {
        self.rounds
            .iter_mut()
            .rev()
            .find(|r| r.sha == sha && r.error.is_none())
    }

    /// A review of `sha` by `engine` that gave no verdict. Folds into a failed round of the same commit and engine
    /// among the latest failures, so a retrying review leaves one round per engine, not one per attempt.
    pub fn record_failure(&mut self, sha: &str, engine: &str, model: &str, error: &str) {
        let error = truncate(error, 800);
        let same = self
            .rounds
            .iter_mut()
            .rev()
            .take_while(|r| r.sha == sha && r.error.is_some())
            .find(|r| r.engine == engine);
        if let Some(r) = same {
            r.at = now();
            r.model = model.into();
            r.error = Some(error);
            r.tries += 1;
            return;
        }
        self.push_round(Round {
            sha: sha.into(),
            at: now(),
            engine: engine.into(),
            model: model.into(),
            error: Some(error),
            tries: 1,
            ..Default::default()
        });
    }

    /// Start a round (a new verdict, or an approval without one).
    pub fn push_round(&mut self, r: Round) {
        self.rounds.push(r);
        if self.rounds.len() > ROUNDS_KEPT {
            let extra = self.rounds.len() - ROUNDS_KEPT;
            self.rounds.drain(..extra);
        }
    }

    /// The outcome posted for `sha`: into its round, or a round of its own when there was no verdict.
    pub fn record_outcome(&mut self, sha: &str, event: &str, url: &str, direct: bool) {
        if self.round_mut(sha).is_none() {
            self.push_round(Round {
                sha: sha.into(),
                at: now(),
                ..Default::default()
            });
        }
        let r = self.round_mut(sha).expect("just made");
        r.event = Some(event.into());
        r.url = Some(url.into());
        r.direct = direct;
        // A manual approval accepts the risk for this commit only. A new head must recheck it.
        if direct && event == "APPROVE" {
            for finding in &mut r.findings {
                if review::blocks_approval(finding) {
                    finding.status = "accepted_risk".into();
                }
            }
        }
    }

    /// A retry that is still waiting (out of quota, or a pause after an error).
    pub fn waiting(&self) -> bool {
        self.status == "retry" && self.retry_at > now()
    }

    /// Start over on the same commit: the user asked for another review of a failed or waiting one.
    pub fn reset_for_retry(&mut self) {
        self.attempts = 0;
        self.post_attempts = 0;
        self.waits = 0;
        self.retry_at = 0.0;
        self.error = None;
        self.note = None;
        self.status = "retry".into();
    }

    /// "Review again" in the window: forget this commit's verdict and outcome and review it from scratch, whatever
    /// happened before. Approvals already given stay on record (they can still be withdrawn).
    pub fn reset_for_rereview(&mut self) {
        self.reset_for_retry();
        self.verdict = None;
        self.verdict_sha.clear();
        self.event = None;
        self.reasons.clear();
        self.comment_sha.clear();
        self.ci_deadline = 0.0;
        self.aborted = false;
        self.aborted_review = false;
        self.action_msg.clear();
        self.card_final = false;
    }

    /// The PR was merged or closed. Reasons computed for a review that was never posted (e.g. while waiting for
    /// CI) no longer explain anything, and would read as if Nod blocked an approval; replace or drop them.
    pub fn mark_closed(&mut self) {
        if self.event.is_none() {
            self.reasons = if self.status == "awaiting_ci" {
                vec!["closed_while_waiting".into()]
            } else if self.verdict.is_some() && self.verdict_sha == self.sha {
                // reviewed, but merged or closed before the verdict could go up
                vec!["closed_before_posting".into()]
            } else {
                vec![]
            };
        }
        self.status = "closed".into();
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct StateData {
    #[serde(default)]
    pub prs: HashMap<String, Entry>,
}

/// One PR's record as stored, ignoring null fields (written by other versions) instead of failing on them.
pub fn parse_entry(text: &str) -> Result<Entry> {
    let mut v: Value = serde_json::from_str(text)?;
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    let mut e: Entry = serde_json::from_value(v)?;
    e.adopt_old_channel_fields();
    Ok(e)
}

/// Fields that channels kept on the record itself before `Entry::channels` (Feishu's card), as they are named there.
const OLD_FEISHU: [(&str, &str); 4] = [
    ("message_id", "message_id"),
    ("chat_id", "chat_id"),
    ("card_sent_at", "sent_at"),
    ("card_sig", "sig"),
];

impl Entry {
    /// Records written before `channels` existed kept the Feishu card's ids at the top level and every other
    /// channel's "already sent" mark as `<slot>_sig` (now in `extra`): move them where the channels look for them,
    /// so an upgrade updates the card already sent instead of sending a new one.
    fn adopt_old_channel_fields(&mut self) {
        let mut card = serde_json::Map::new();
        for (old, new) in OLD_FEISHU {
            if let Some(v) = self.extra.remove(old) {
                let empty = v.as_str() == Some("") || v.as_f64() == Some(0.0);
                if !empty {
                    card.insert(new.into(), v);
                }
            }
        }
        if !card.is_empty() {
            self.channels
                .entry("feishu".into())
                .or_insert(Value::Object(card));
        }
        let marks: Vec<String> = self
            .extra
            .keys()
            .filter(|k| k.ends_with("_sig"))
            .cloned()
            .collect();
        for k in marks {
            if let Some(v) = self.extra.remove(&k) {
                self.channels.entry(k).or_insert(v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(sha: &str, engine: &str) -> Round {
        Round {
            sha: sha.into(),
            engine: engine.into(),
            ..Default::default()
        }
    }

    /// A newer commit builds on the latest review that gave a verdict: not on a failed run, an approval without a
    /// review, one that could not conclude, or a verdict for the same commit.
    #[test]
    fn what_a_newer_commit_builds_on() {
        let mut e = Entry::default();
        assert!(e.reviewed_before("c2").is_none());
        e.push_round(round("c1", "api"));
        e.record_failure("c2", "claude", "", "quota");
        assert_eq!(e.reviewed_before("c2").map(|r| r.sha.as_str()), Some("c1"));
        e.record_outcome("c2", "APPROVE", "u", true);
        assert_eq!(e.reviewed_before("c3").map(|r| r.sha.as_str()), Some("c1"));
        e.push_round(round("c3", "api"));
        assert!(
            e.reviewed_before("c3").is_none(),
            "the same commit again starts over"
        );
        e.push_round(Round {
            unable: true,
            ..round("c4", "api")
        });
        assert!(e.reviewed_before("c5").is_none());
    }
}
