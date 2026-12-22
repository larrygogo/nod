//! A locally coordinated, comment-only group. The individual reviews reuse
//! normal work slots. Only the poller promotes a complete group to publication.
mod contracts;
use super::{Engine, Store};
use crate::{
    config::Config,
    db,
    forge::{self, Forge, Pr},
    record::{
        linked::{ContractEdge, ContractFact, LinkedMember, LinkedPlan, LinkedReview},
        Entry,
    },
    review_task::digest,
    util::now,
};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use ts_rs::TS;

#[derive(Clone, Debug, Default, Serialize, TS)]
pub(crate) struct LinkedPreview {
    pub plan: LinkedPlan,
    pub issues: Vec<String>,
    pub version: String,
    pub ticket: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Request {
    pub id: String,
    pub plan: LinkedPlan,
    pub release: bool,
}

pub(crate) fn policy(c: &Config, account: &str, me: &str) -> Result<String> {
    let a = c
        .accounts()
        .into_iter()
        .find(|a| a.enabled && a.id == account)
        .context("account unavailable")?;
    let mut policy = c.review.clone();
    // The window may see saved settings while the worker has already
    // resolved keychain entries. Credentials are not review policy.
    policy.api.key.clear();
    for api in &mut policy.apis {
        api.key.clear();
    }
    policy.quality.retain(|q| q.account == account);
    policy.quality = policy
        .quality
        .iter()
        .filter_map(|q| q.effective())
        .collect();
    Ok(digest(serde_json::to_vec(&(
        1, account, a.kind, a.url, me, policy, &c.scope, c.dry_run,
    ))?))
}

fn valid_fields(fields: &[String]) -> bool {
    (1..=12).contains(&fields.len())
        && fields.windows(2).all(|w| w[0] < w[1])
        && fields.iter().all(|v| {
            (1..=64).contains(&v.len())
                && v.bytes().enumerate().all(|(i, c)| {
                    c == b'_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
                })
                && crate::sensitive::detect(v).is_empty()
        })
}

fn available(e: &Entry, keys: &[String]) -> bool {
    !e.direct_busy
        && e.pending_progress.is_none()
        && !matches!(
            e.status.as_str(),
            "queued" | "reviewing" | "retry" | "reviewed" | "awaiting_ci"
        )
        && e.linked.as_ref().is_none_or(|l| {
            l.plan.members.len() == keys.len()
                && l.plan.members.iter().all(|m| keys.contains(&m.key))
        })
}

// A shared ID alone is not a shared requirement. Intersect only the clauses
// already required for each PR, with matching text, source and version.
fn shared_criteria(c: &Config, plan: &LinkedPlan) -> Vec<String> {
    let mut common = std::collections::BTreeMap::new();
    for (i, m) in plan.members.iter().enumerate() {
        let Ok((repo, n)) = forge::split_key(&m.key) else {
            return vec![];
        };
        let Some(q) = c.review.quality.iter().find(|q| {
            q.account == plan.account
                && q.repo == repo
                && q.spec == crate::config::Callers::Required
        }) else {
            return vec![];
        };
        let selected = q
            .requirements
            .iter()
            .filter(|item| item.pr == 0 || item.pr == n)
            .map(|item| {
                (
                    format!("{}@{}", item.id, item.version),
                    (&item.source, &item.text),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        if i == 0 {
            common = selected;
        } else {
            common.retain(|id, value| selected.get(id) == Some(value));
        }
    }
    common.into_keys().collect()
}

pub(crate) fn preview(
    c: &Config,
    account: &str,
    forge: &dyn Forge,
    db: &rusqlite::Connection,
    links: &[String],
    mut fields: Vec<String>,
) -> Result<LinkedPreview> {
    let me = forge.current_user()?;
    ensure!(!me.is_empty() && !c.dry_run, "unavailable");
    let en = c.language == "en";
    let mut result = LinkedPreview::default();
    let plan = &mut result.plan;
    plan.account = account.into();
    plan.policy = policy(c, account, &me)?;
    fields.sort();
    fields.dedup();
    plan.fields = fields;
    if !valid_fields(&plan.fields) {
        result.issues.push(
            if en {
                "Enter 1–12 field names using letters, digits and underscores."
            } else {
                "请指定 1–12 个由英文字母、数字和下划线组成的字段名。"
            }
            .into(),
        );
    }
    if !(2..=3).contains(&links.len()) {
        result.issues.push(
            if en {
                "Enter two or three distinct links."
            } else {
                "请填写 2–3 个不同的链接。"
            }
            .into(),
        );
        return Ok(result);
    }
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    let mut entries = Vec::new();
    for (index, link) in links.iter().enumerate() {
        let mut check = || -> std::result::Result<(LinkedMember, Entry), &'static str> {
            let (a, r, n) = forge::resolve(c, link).map_err(|_| {
                if en {
                    "Unrecognized link or instance"
                } else {
                    "无法识别链接或平台实例"
                }
            })?;
            if a.id != account {
                return Err(if en {
                    "Different account or instance"
                } else {
                    "账号或平台实例不同"
                });
            }
            if n == 0
                || !crate::config::selected(&c.scope.repos, &c.scope.exclude_repos, |p| {
                    crate::config::repo_matches(p, &r, &me)
                })
            {
                return Err(if en {
                    "Outside repository scope"
                } else {
                    "仓库不在审查范围内"
                });
            }
            let key = format!("{r}#{n}");
            if !seen.insert(key.to_lowercase()) {
                return Err(if en {
                    "Duplicate member"
                } else {
                    "重复成员"
                });
            }
            let pr = forge.fetch_pr(&r, n).map_err(|_| {
                if en {
                    "Unavailable or no read access"
                } else {
                    "无读取权限或无法获取 PR"
                }
            })?;
            if !valid_pr(&pr, &key) {
                return Err(if en {
                    "Draft, closed or revision unavailable"
                } else {
                    "草稿、已关闭或版本不可用"
                });
            }
            let entry = db::review(db, account, &key)
                .and_then(|v| v.map(|s| crate::record::parse_entry(&s)).transpose())
                .map_err(|_| "Read error")?
                .unwrap_or_default();
            if pending(db, account, &key).unwrap_or(true) {
                return Err(if en {
                    "Unresolved delivery"
                } else {
                    "存在待确认的投递"
                });
            }
            Ok((LinkedMember::from(&pr), entry))
        };
        match check() {
            Ok((m, e)) => {
                keys.push(m.key.clone());
                entries.push((index, e));
                plan.members.push(m);
            }
            Err(msg) => result.issues.push(format!("{} · {msg}", index + 1)),
        }
    }
    for (i, e) in entries {
        if !available(&e, &keys) {
            result.issues.push(format!(
                "{} · {}",
                i + 1,
                if en {
                    "Another review or group is active"
                } else {
                    "存在未结束的评审或其他联审组"
                }
            ));
        }
    }
    if result.issues.is_empty() {
        plan.members[1..].sort_by(|a, b| a.key.cmp(&b.key));
        plan.criteria = shared_criteria(c, plan);
        result.version = digest(serde_json::to_vec(&plan)?);
    }
    Ok(result)
}

fn pending(db: &rusqlite::Connection, account: &str, key: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM review_effects WHERE account=?1 AND key=?2 AND state IN ('sending','attention'))",params![account,key],|r|r.get(0))?)
}

fn valid_pr(pr: &Pr, key: &str) -> bool {
    pr.key() == key && pr.state == "open" && !pr.draft && !pr.head.is_empty() && !pr.base.is_empty()
}

pub(super) fn evidence(group: &LinkedReview, ctx: &std::path::Path) -> Vec<ContractFact> {
    crate::reviewer::load_patch(ctx)
        .map(|files| contracts::extract(&group.plan.fields, &files))
        .unwrap_or_default()
}

impl Store {
    // Acquire PR locks in canonical order. The short transaction persists
    // all member bindings together. No network or model call while locked.
    fn edit_group<T>(
        &self,
        plan: &LinkedPlan,
        edit: impl FnOnce(&rusqlite::Transaction<'_>, &mut [Entry]) -> Result<T>,
    ) -> Result<T> {
        let keys: Vec<_> = plan.members.iter().map(|m| m.key.as_str()).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted.dedup();
        ensure!(
            sorted.len() == keys.len()
                && (2..=3).contains(&keys.len())
                && plan.account == self.account,
            "invalid group"
        );
        let locks: Vec<_> = sorted.iter().map(|k| self.pr_lock(k)).collect();
        let _guards: Vec<_> = locks
            .iter()
            .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()))
            .collect();
        let mut data = self.lock();
        let mut saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        let mut db = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut entries = Vec::new();
        for key in &keys {
            ensure!(
                db::review(&tx, &self.account, key)?.as_ref() == saved.get(*key),
                "member changed"
            );
            entries.push(data.prs.get(*key).cloned().unwrap_or_default());
        }
        let result = edit(&tx, &mut entries)?;
        let raw = entries
            .iter()
            .map(serde_json::to_string)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let changes: Vec<_> = keys
            .iter()
            .copied()
            .zip(raw.iter().map(String::as_str))
            .filter(|(k, v)| saved.get(*k).map(String::as_str) != Some(*v))
            .collect();
        if !changes.is_empty() {
            db::write_prs_in(&tx, &self.account, &changes, &[])?;
        }
        tx.commit()?;
        for ((key, entry), text) in keys.into_iter().zip(entries).zip(raw) {
            saved.insert(key.into(), text);
            data.prs.insert(key.into(), entry);
        }
        Ok(result)
    }
}

impl Engine {
    fn linked_snapshot(&self, plan: &LinkedPlan) -> Result<Vec<Pr>> {
        ensure!(
            !self.cfg.dry_run
                && self.store.account == plan.account
                && (2..=3).contains(&plan.members.len())
                && valid_fields(&plan.fields)
                && shared_criteria(&self.cfg, plan) == plan.criteria
                && !self.me.is_empty()
                && self.forge.current_user()? == self.me
                && policy(&self.cfg, &plan.account, &self.me)? == plan.policy,
            "linked policy changed"
        );
        let mut seen = HashSet::new();
        let mut prs = Vec::new();
        for m in &plan.members {
            let (repo, n) = forge::split_key(&m.key)?;
            ensure!(
                n > 0 && seen.insert(m.key.to_lowercase()) && self.allowed(&repo),
                "member not authorized"
            );
            let pr = self.forge.fetch_pr(&repo, n)?;
            ensure!(
                valid_pr(&pr, &m.key) && LinkedMember::from(&pr) == *m,
                "linked revision changed"
            );
            prs.push(pr);
        }
        Ok(prs)
    }

    pub(crate) fn start_linked(&self, request: &Request) -> Result<Vec<Pr>> {
        let plan = &request.plan;
        let prs = self.linked_snapshot(plan)?;
        let keys: Vec<_> = prs.iter().map(Pr::key).collect();
        self.store.edit_group(plan, |tx, entries| {
            if entries
                .iter()
                .all(|e| e.linked.as_ref().is_some_and(|l| l.id == request.id))
            {
                return Ok(vec![]);
            }
            for (entry, pr) in entries.iter_mut().zip(&prs) {
                ensure!(
                    available(entry, &keys) && !pending(tx, &plan.account, &pr.key())?,
                    "member busy"
                );
                entry.reset_for_rereview();
                entry.select_revision(pr);
                entry.status = "queued".into();
                entry.queued_at = now();
                entry.reviewed_at = 0.;
                entry.pick = None;
                entry.title.clone_from(&pr.title);
                entry.url.clone_from(&pr.url);
                entry.author.clone_from(&pr.author);
                entry.linked = Some(LinkedReview {
                    id: request.id.clone(),
                    plan: plan.clone(),
                    state: "reviewing".into(),
                    ..Default::default()
                });
            }
            Ok(prs)
        })
    }
}

fn belongs(e: &Entry, group: &LinkedReview, m: &LinkedMember) -> bool {
    e.linked
        .as_ref()
        .is_some_and(|l| l.id == group.id && l.plan == group.plan && l.active())
        && e.sha == m.head
        && e.base_ref == m.base
        && !e.aborted
        && !e.direct_busy
}

fn reviewed(e: &Entry) -> bool {
    matches!(e.status.as_str(), "reviewed" | "posted")
        && !e.coverage_blocked
        && e.verdict_sha == e.sha
        && e.verdict.as_ref().is_some_and(|v| !v.partial())
        && (e.status != "posted" || e.event.as_deref() == Some("COMMENT"))
}

impl Engine {
    pub(crate) fn release_linked(&self, request: &Request) -> Result<()> {
        let mut abort = vec![];
        self.store.edit_group(&request.plan, |tx, entries| {
            for (e, m) in entries.iter_mut().zip(&request.plan.members) {
                ensure!(
                    e.linked
                        .as_ref()
                        .is_some_and(|g| g.id == request.id && g.plan == request.plan)
                        && !e.direct_busy
                        && !pending(tx, &request.plan.account, &m.key)?,
                    "group changed or delivery pending"
                );
                if e.status == "reviewing" {
                    abort.push(self.store.run_key_for(&m.key, &e.sha, &e.run_id));
                }
                if matches!(
                    e.status.as_str(),
                    "queued" | "reviewing" | "retry" | "reviewed" | "awaiting_ci" | "stale"
                ) {
                    e.aborted = true;
                    e.status = "aborted".into();
                }
                e.linked = None;
            }
            Ok(())
        })?;
        for key in abort {
            crate::util::abort(&key);
        }
        Ok(())
    }

    pub(super) fn linked_checkout(&self, g: &LinkedReview) -> Result<()> {
        ensure!(
            g.state == "reviewing"
                && g.plan
                    .members
                    .iter()
                    .all(|m| self.store.get(&m.key).is_some_and(|e| belongs(&e, g, m)
                        && matches!(
                            e.status.as_str(),
                            "queued" | "reviewing" | "reviewed" | "retry"
                        ))),
            "linked review stopped"
        );
        self.linked_snapshot(&g.plan)?;
        Ok(())
    }

    pub(crate) fn advance_linked(&self, g: &LinkedReview) -> Result<Vec<Pr>> {
        if !g.active() {
            return Ok(vec![]);
        }
        let current = self.linked_snapshot(&g.plan);
        let mut abort = vec![];
        let queue = self.store.edit_group(&g.plan, |_, entries| {
            let members = &g.plan.members;
            ensure!(
                entries.iter().all(|e| e
                    .linked
                    .as_ref()
                    .is_some_and(|l| l.id == g.id && l.plan == g.plan)),
                "membership changed"
            );
            let mut edges = vec![];
            let state = if current.is_err()
                || entries.iter().zip(members).any(|(e, m)| !belongs(e, g, m))
            {
                "stale"
            } else if entries.iter().any(|e| {
                !reviewed(e) && !matches!(e.status.as_str(), "queued" | "reviewing" | "retry")
            }) {
                "failed"
            } else if entries.iter().all(reviewed) {
                let facts = entries
                    .iter()
                    .map(|e| e.linked.as_ref().unwrap().facts.clone())
                    .collect::<Vec<_>>();
                edges = contracts::compare(&g.plan, &facts);
                if edges.iter().any(|e| e.result == "unknown") {
                    "incomplete"
                } else if entries.iter().all(|e| e.status == "posted") {
                    "posted"
                } else {
                    "ready"
                }
            } else {
                "reviewing"
            };
            let mut retry = Vec::new();
            for (i, e) in entries.iter_mut().enumerate() {
                let link = e.linked.as_mut().unwrap();
                link.state = state.into();
                link.edges.clone_from(&edges);
                if !link.active()
                    && matches!(
                        e.status.as_str(),
                        "queued" | "reviewing" | "retry" | "reviewed" | "awaiting_ci"
                    )
                {
                    if e.status == "reviewing" {
                        abort.push(self.store.run_key_for(&members[i].key, &e.sha, &e.run_id));
                    }
                    e.aborted = true;
                    e.status = "stale".into();
                } else if state == "reviewing" && e.status == "retry" && !e.waiting() {
                    e.status = "queued".into();
                    retry.push(current.as_ref().unwrap()[i].clone());
                }
            }
            Ok(retry)
        })?;
        for key in abort {
            crate::util::abort(&key);
        }
        Ok(queue)
    }

    // A restart, handoff, retarget, or sibling update cannot promote a
    // previous group decision. Recheck all heads again at the write boundary.
    pub(super) fn linked_write(&self, entry: &Entry, event: &str) -> Result<()> {
        let Some(g) = &entry.linked else {
            return Ok(());
        };
        ensure!(
            g.state == "ready" && event == "COMMENT",
            "linked review is comment-only"
        );
        let prs = self.linked_snapshot(&g.plan)?;
        let mut facts = Vec::new();
        for (m, pr) in g.plan.members.iter().zip(&prs) {
            let e = self.store.get(&m.key).context("missing group member")?;
            ensure!(
                belongs(&e, g, m) && reviewed(&e) && self.target_matches(&e, pr)?,
                "linked evidence changed"
            );
            let linked = e.linked.as_ref().unwrap();
            ensure!(
                linked.state == "ready" && linked.edges == g.edges,
                "linked result changed"
            );
            facts.push(linked.facts.clone());
        }
        ensure!(
            !g.edges.is_empty()
                && g.edges == contracts::compare(&g.plan, &facts)
                && g.edges.iter().all(|edge| edge.result != "unknown"),
            "incomplete linked evidence"
        );
        Ok(())
    }
}

pub(super) fn explain(v: &mut crate::review::Verdict, g: &LinkedReview, key: &str, en: bool) {
    // Public projection contains only the field already visible at a
    // verified line of this repository, never another PR's identity or code.
    if g.conflicts(key) == 0 {
        return;
    }
    let provider = g.plan.members[0].key == key;
    for f in &g.facts {
        if !g.edges.iter().any(|edge| {
            edge.field == f.field && edge.conflict() && (provider || edge.consumer == key)
        }) {
            continue;
        }
        let text = match (en, provider) {
            (true, true) => {
                "Check the output range and support both versions before switching the producer."
            }
            (true, false) => "Check accepted input types before deploying the consumer.",
            (false, true) => "请核对输出类型范围，切换前确保新旧版本兼容。",
            (false, false) => "请在发布前核对消费端可接受的输入类型。",
        };
        let title = if en {
            "Potential contract mismatch"
        } else {
            "字段契约可能不兼容"
        };
        v.summary
            .push_str(&format!("\n\n{title} · `{}` · {text}", f.field));
    }
}
