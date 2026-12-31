//! Append-only local annotations. There is no forge, approval or delivery
//! handle here. Only an explicit second decision creates a time-limited hint.
use crate::{
    config::quality::Quality,
    db, forge,
    record::Entry,
    review,
    reviewer::api_tools::FileDiff,
    util::{digest, now},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use ts_rs::TS;
#[cfg(test)]
mod tests;

const LIFETIME: f64 = 90. * 86400.;

#[derive(Serialize, Deserialize, Clone, TS)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeedbackRequest {
    pub account: String,
    pub key: String,
    pub run: String,
    pub head: String,
    pub issue: String,
    pub prev: String,
    pub event: String,
    pub action: String,
    pub note: String,
}

#[derive(Serialize, TS, Default, Debug)]
pub(crate) struct FeedbackView {
    pub account: String,
    pub key: String,
    pub run: String,
    pub head: String,
    pub issue: String,
    pub event: String,
    pub label: String,
    pub evidence: String,
    pub guidance: String,
    pub expires: f64,
    pub eligible: bool,
    pub similar_prs: u32,
    pub regression: bool,
}

pub(crate) fn view(
    c: &Connection,
    account: &str,
    key: &str,
    entry: &Entry,
    issue: &str,
) -> Result<Option<FeedbackView>> {
    if entry.run_id.is_empty()
        || entry.sha.is_empty()
        || entry.sha != entry.verdict_sha
        || entry.aborted
        || matches!(
            entry.status.as_str(),
            "queued" | "reviewing" | "retry" | "aborted" | "stale" | "closed"
        )
        || !entry.rounds.iter().any(|r| {
            r.run_id == entry.run_id
                && r.sha == entry.sha
                && r.error.is_none()
                && r.findings.iter().any(|f| f.identity() == issue)
        })
    {
        return Ok(None);
    }
    let Some(v) = &entry.verdict else {
        return Ok(None);
    };
    if !v.findings.iter().any(|f| f.identity() == issue) {
        return Ok(None);
    }
    let base = entry.review_base();
    let mut result = FeedbackView {
        regression: entry
            .rounds
            .iter()
            .rev()
            .filter(|r| {
                r.run_id != entry.run_id
                    && !r.unable
                    && r.error.is_none()
                    && r.base_ref == entry.base_ref
                    && r.merge_base == base
            })
            .find_map(|r| {
                if r.findings.iter().any(|f| f.identity() == issue) {
                    return Some(false);
                }
                r.resolved
                    .iter()
                    .find(|x| x.issue_id == issue)
                    .map(|x| x.status == "fixed")
            })
            .unwrap_or_default(),
        account: account.into(),
        key: key.into(),
        issue: issue.into(),
        head: entry.sha.clone(),
        run: entry.run_id.clone(),
        eligible: !v.partial() && v.meta.lesson_anchors.contains_key(issue),
        ..Default::default()
    };
    c.query_row(
        "SELECT event,label,evidence,guidance,expires FROM review_feedback
        WHERE account=?1 AND key=?2 AND run_id=?3 AND issue=?4 ORDER BY rowid DESC LIMIT 1",
        params![account, key, entry.run_id, issue],
        |r| {
            result.event = r.get(0)?;
            result.label = r.get(1)?;
            result.evidence = r.get(2)?;
            result.guidance = r.get(3)?;
            result.expires = r.get(4)?;
            Ok(())
        },
    )
    .optional()?;
    if let Some(anchor) = v.meta.lesson_anchors.get(issue).filter(|a| !a.is_empty()) {
        let (repo, _) = forge::split_key(key)?;
        result.similar_prs=c.query_row(
            "SELECT count(DISTINCT f.key) FROM review_feedback f WHERE f.account=?1 AND f.repo=?2
             AND f.issue=?3 AND f.anchor=?4 AND f.label='false_positive'
             AND NOT EXISTS(SELECT 1 FROM review_feedback later WHERE later.account=f.account
                AND later.key=f.key AND later.run_id=f.run_id AND later.issue=f.issue AND later.rowid>f.rowid)",
            params![account,repo,issue,anchor],|r|r.get(0))?;
    }
    Ok(Some(result))
}

pub(crate) fn save(request: FeedbackRequest) -> Result<FeedbackView> {
    let mut c = db::open()?;
    record(&mut c, &request, now())
}

fn record(c: &mut Connection, r: &FeedbackRequest, at: f64) -> Result<FeedbackView> {
    record_from(c, r, at, "local-desktop")
}

pub(crate) fn record_from(
    c: &mut Connection,
    r: &FeedbackRequest,
    at: f64,
    actor: &str,
) -> Result<FeedbackView> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let raw = db::review(&tx, &r.account, &r.key)?.context("review no longer available")?;
    let e = crate::record::parse_entry(&raw)?;
    ensure!(e.sha == r.head && e.run_id == r.run, "review changed");
    let mut current =
        view(&tx, &r.account, &r.key, &e, &r.issue)?.context("stale feedback target")?;
    ensure!(
        uuid::Uuid::parse_str(&r.event).is_ok()
            && r.note.len() <= 2000
            && r.note.chars().count() <= 500
            && review::find_secrets(&serde_json::json!({"body":r.note})).is_empty(),
        "invalid event or sensitive evidence"
    );
    if current.event == r.event {
        ensure!(tx.query_row("SELECT action=?2 AND prev=?3 AND ?4=CASE WHEN action='approve' THEN guidance WHEN action='undo' THEN '' ELSE evidence END
        FROM review_feedback WHERE event=?1",params![r.event,r.action,r.prev,r.note.trim()],|row|row.get::<_,bool>(0))?,"event reused");
        return Ok(current);
    }
    ensure!(current.event == r.prev, "feedback changed, refresh first");
    let (repo, _) = forge::split_key(&r.key)?;
    let note = r.note.trim();
    match r.action.as_str() {
        "real" | "false_positive" | "fixed" | "allowed" | "unsure" => {
            ensure!(
                current.label.is_empty(),
                "undo the existing annotation first"
            );
            current.label = r.action.clone();
            current.evidence = note.into();
        }
        "undo" => {
            ensure!(
                !current.label.is_empty() && note.is_empty(),
                "nothing to undo"
            );
            current.label.clear();
            current.evidence.clear();
            current.guidance.clear();
            current.expires = 0.;
        }
        "approve" => {
            ensure!(
                current.eligible
                    && matches!(current.label.as_str(), "false_positive" | "allowed")
                    && !current.evidence.is_empty()
                    && current.guidance.is_empty()
                    && !note.is_empty()
                    && note != current.evidence,
                "a separate, scoped explanation and evidence are required"
            );
            current.guidance = note.into();
            current.expires = at + LIFETIME;
        }
        _ => anyhow::bail!("unsupported feedback action"),
    }
    let anchor = e
        .verdict
        .as_ref()
        .and_then(|v| v.meta.lesson_anchors.get(&r.issue))
        .map_or("", String::as_str);
    tx.execute("INSERT INTO review_feedback(event,account,key,repo,head,run_id,issue,prev,actor,action,label,evidence,guidance,anchor,created,expires)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?16,?9,?10,?11,?12,?13,?14,?15)",
        params![r.event,r.account,r.key,repo,r.head,r.run,r.issue,r.prev,r.action,current.label,current.evidence,current.guidance,anchor,at,current.expires,actor])?;
    let updated =
        view(&tx, &r.account, &r.key, &e, &r.issue)?.context("feedback target changed")?;
    tx.commit()?;
    Ok(updated)
}

#[derive(Serialize, TS)]
pub(crate) struct Lesson {
    pub event: String,
    pub key: String,
    pub guidance: String,
    pub expires: f64,
    #[serde(skip)]
    pub anchor: String,
}

pub(crate) fn lessons(c: &Connection, account: &str, repo: &str, at: f64) -> Result<Vec<Lesson>> {
    let mut st=c.prepare("SELECT event,key,guidance,expires,anchor FROM review_feedback f
        WHERE account=?1 AND repo=?2 AND action='approve' AND expires>?3
        AND NOT EXISTS (SELECT 1 FROM review_feedback later WHERE later.account=f.account AND later.key=f.key
        AND later.run_id=f.run_id AND later.issue=f.issue AND later.rowid>f.rowid)
        ORDER BY rowid DESC")?;
    let rows = st.query_map(params![account, repo, at], |r| {
        Ok(Lesson {
            event: r.get(0)?,
            key: r.get(1)?,
            guidance: r.get(2)?,
            expires: r.get(3)?,
            anchor: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Revoking a lesson must remain possible after a newer review displaced the
// original verdict. This path can only remove permission, never create it.
pub(crate) fn revoke(c: &mut Connection, account: &str, repo: &str, event: &str) -> Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(tx.execute("INSERT INTO review_feedback(event,account,key,repo,head,run_id,issue,prev,actor,action,label,evidence,guidance,anchor,created,expires)
        SELECT ?4,account,key,repo,head,run_id,issue,event,'local-desktop','revoke',label,evidence,'',anchor,?5,0
        FROM review_feedback f WHERE account=?1 AND repo=?2 AND event=?3 AND action='approve'
        AND NOT EXISTS (SELECT 1 FROM review_feedback later WHERE later.account=f.account AND later.key=f.key
        AND later.run_id=f.run_id AND later.issue=f.issue AND later.rowid>f.rowid)",
        params![account,repo,event,uuid::Uuid::new_v4().to_string(),now()])?==1,"lesson changed");
    tx.commit()?;
    Ok(())
}

/// Bind an approved hint to the exact reviewed right-side hunk text, path,
/// clause versions and rule configuration. No source is stored in the ledger.
fn anchors<'a>(q: &Quality, file: &'a FileDiff) -> impl Iterator<Item = (u64, String)> + 'a {
    let version = q.fingerprint();
    let bytes = digest(&file.text);
    forge::right_side_lines(&file.text)
        .filter(|(_, s)| s.starts_with('+'))
        .map(move |(n, _)| {
            (
                n,
                digest(format!("{}\0{}\0{bytes}\0{n}", version, file.path)),
            )
        })
}

pub(crate) fn stamp(q: &Quality, files: &[FileDiff], v: &mut review::Verdict) {
    if !q.use_lessons || !q.formal() || v.partial() {
        return;
    }
    let mut ids = BTreeMap::new();
    for f in &v.findings {
        if let Some(file) = files.iter().find(|file| file.path == f.path) {
            if let Some((_, id)) = anchors(q, file).find(|(n, _)| *n == f.line) {
                ids.insert(f.identity(), id);
            }
        }
    }
    v.meta.lesson_anchors = ids;
}

pub(crate) fn applicable(q: &Quality, files: &[&FileDiff], entries: Vec<Lesson>) -> Vec<Lesson> {
    if !q.use_lessons {
        return vec![];
    }
    if entries.is_empty() {
        return entries;
    }
    let hashes: HashSet<_> = files
        .iter()
        .flat_map(|f| anchors(q, f).map(|(_, hash)| hash))
        .collect();
    entries
        .into_iter()
        .filter(|l| hashes.contains(&l.anchor))
        .take(5)
        .collect()
}
