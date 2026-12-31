//! Merge by evidence. The lead can resolve a specific conflict between
//! existing conclusions, but cannot create findings or authorize approval.
use super::jobs::child_name;
use super::plan::{Outcome, Plan, Role};
use crate::review::{self, Verdict};
use std::collections::{BTreeSet, HashSet};

fn local_evidence(detail: &str, en: bool) -> String {
    if review::find_secrets(&serde_json::json!({"body": detail})).is_empty() {
        crate::util::truncate(detail, 500)
    } else if en {
        "Sensitive evidence omitted".to_string()
    } else {
        "已隐藏敏感证据".to_string()
    }
}

/// Preserve both sides locally before discarding unconfirmed resolutions.
fn accounts(plan: &Plan, results: &[Verdict], ids: &BTreeSet<String>, en: bool) -> Vec<String> {
    let mut checks = Vec::new();
    for (job, v) in plan.jobs.iter().zip(results) {
        let task = job.display(en);
        let mut record = |id: &str, status: &str, detail: &str| {
            let text = local_evidence(detail, en);
            checks.push(format!("{id} · {task} · {status} · {text}"));
        };
        for f in &v.findings {
            let id = f.identity();
            if !ids.contains(&id) {
                continue;
            }
            let status = match (en, f.introduced_by_pr) {
                (true, true) => "Open, introduced by PR",
                (true, false) => "Open, pre-existing",
                (false, true) => "仍存在，本次引入",
                (false, false) => "仍存在，原有问题",
            };
            let evidence = if f.verification.is_empty() {
                &f.body
            } else {
                &f.verification
            };
            record(
                &id,
                status,
                &format!("{}:{} · {} · {evidence}", f.path, f.line, f.title),
            );
        }
        for r in &v.resolved {
            if ids.contains(&r.issue_id) {
                let status = match (en, r.status.as_str()) {
                    (false, "fixed") => "已修复",
                    (false, "invalid") => "误报",
                    _ => &r.status,
                };
                record(&r.issue_id, status, &r.evidence);
            }
        }
    }
    checks
}

/// Provisional evidence stays inside the team until every conflicting ID
/// has either a validated decision or a manual hold.
pub(super) struct Assessment {
    pub verdict: Verdict,
    pub conflicts: BTreeSet<String>,
    pub accounts: Vec<String>,
    pub followups: Vec<String>,
}

pub(super) fn assess(plan: &Plan, results: &[Verdict], dual: bool, en: bool) -> Assessment {
    let mut out = Verdict {
        approve_recommended: true,
        ..Default::default()
    };
    let mut sources: Vec<BTreeSet<usize>> = Vec::new();
    let mut identities = [BTreeSet::new(), BTreeSet::new()];
    let mut uncertain = false;
    let mut conflicts = BTreeSet::new();
    let mut different_reasons = BTreeSet::new();
    let mut summaries = vec![];
    for (i, (job, v)) in plan.jobs.iter().zip(results).enumerate() {
        let lane = usize::from(job.role == Role::Second);
        if dual {
            uncertain |= v.meta.actual_models.is_empty();
            identities[lane].extend(v.meta.actual_models.iter().cloned());
        }
        if i == 0 {
            out.meta = v.meta.clone();
            out.meta.checks.clear();
            out.meta.required_gaps.clear();
            out.meta.unseen.clear();
            out.meta.unseen_minor.clear();
        } else {
            out.meta.add_usage(&v.meta);
        }
        out.meta.task_failed |= v.meta.task_failed;
        out.meta.no_approve |= v.meta.no_approve;
        out.meta.unseen.extend(v.meta.unseen.clone());
        out.meta.unseen_minor.extend(v.meta.unseen_minor.clone());
        out.add_verification_notes(&v.verification_notes);
        out.approve_recommended &= v.approve_recommended
            && !v.meta.no_approve
            && !v.findings.iter().any(review::blocks_approval);
        out.meta.checks.extend(v.meta.checks.clone());
        if v.partial() {
            let reason = if v.unable_reason.is_empty() {
                if en {
                    "Incomplete coverage"
                } else {
                    "覆盖不完整"
                }
            } else {
                &v.unable_reason
            };
            out.require_manual(format!("{} · {reason}", job.display(en)));
        }
        if !v.summary.is_empty() && (plan.summary.is_none() || !v.approve_recommended) {
            summaries.push(format!(
                "{} · {}",
                job.display(en),
                crate::util::truncate(&v.summary, 600)
            ));
        }
        for finding in &v.findings {
            let mut finding = finding.clone();
            finding.found_by = vec![child_name(i, job)];
            let same = out.findings.iter().position(|old| {
                old.identity() == finding.identity()
                    || (old.subject() == finding.subject()
                        && !old.verification.is_empty()
                        && old.verification == finding.verification
                        && old.body == finding.body
                        && old.line.abs_diff(finding.line) <= 3
                        && (old.issue_id.is_empty() || finding.issue_id.is_empty()))
            });
            if let Some(slot) = same {
                let old = &mut out.findings[slot];
                let descriptions =
                    (old.body != finding.body).then(|| [old.body.clone(), finding.body.clone()]);
                let other_evidence = if old.verification != finding.verification {
                    Some((old.verification.clone(), finding.verification.clone()))
                } else {
                    None
                };
                // Both lanes may rephrase an existing issue or point to
                // different lines of the same file. Only IDs validated
                // against the assigned history survive the child checks.
                let disagreement =
                    old.introduced_by_pr != finding.introduced_by_pr || old.path != finding.path;
                if old.merge_duplicate(finding.clone()) || disagreement {
                    conflicts.insert(old.identity());
                }
                if let Some(bodies) = descriptions {
                    old.body = bodies.join("\n\n");
                }
                if let Some((a, b)) = other_evidence {
                    old.verification = [a, b]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                }
                sources[slot].insert(lane);
            } else {
                out.findings.push(finding);
                sources.push(BTreeSet::from([lane]));
            }
        }
        for resolution in &v.resolved {
            if let Some(old) = out
                .resolved
                .iter_mut()
                .find(|r| r.issue_id == resolution.issue_id)
            {
                if old.status != resolution.status {
                    if matches!(
                        (old.status.as_str(), resolution.status.as_str()),
                        ("fixed", "invalid") | ("invalid", "fixed")
                    ) {
                        // Both reviewers agree there is no remaining defect.
                        // Count it once as fixed, without declaring the
                        // earlier report invalid on one reviewer's say-so.
                        different_reasons.insert(old.issue_id.clone());
                        if resolution.status == "fixed" {
                            old.clone_from(resolution);
                        }
                        old.evidence = local_evidence(&old.evidence, en);
                        continue;
                    } else {
                        conflicts.insert(old.issue_id.clone());
                    }
                }
                if old.evidence != resolution.evidence {
                    old.evidence.push('\n');
                    old.evidence.push_str(&resolution.evidence);
                }
            } else {
                out.resolved.push(resolution.clone());
            }
        }
    }
    let open: HashSet<_> = out.findings.iter().map(|x| x.identity()).collect();
    for r in &out.resolved {
        if open.contains(&r.issue_id) {
            conflicts.insert(r.issue_id.clone());
        }
    }
    different_reasons.retain(|id| !conflicts.contains(id));
    if !different_reasons.is_empty() {
        out.meta
            .checks
            .extend(accounts(plan, results, &different_reasons, en));
    }
    if dual {
        // Missing coverage and missing identity are separate gates. A job
        // that never returned a verdict cannot establish a model conflict.
        let partial = results.iter().any(Verdict::partial) || results.len() != plan.jobs.len();
        let missing = uncertain || identities.iter().any(BTreeSet::is_empty);
        let mixed = identities.iter().any(|ids| ids.len() > 1);
        let overlap = !identities[0].is_disjoint(&identities[1]);
        out.meta.actual_models.clear();
        if mixed || overlap || (missing && !partial) {
            out.require_manual(
                match (mixed, overlap, en) {
                    (true, _, true) => "A review lane reported multiple model IDs.",
                    (true, _, false) => "同一路审查返回了多个模型 ID。",
                    (_, true, true) => "Both reviews reported the same model ID.",
                    (_, true, false) => "两路审查返回了相同的模型 ID。",
                    (_, _, true) => "A reviewer did not report a verifiable model ID.",
                    (_, _, false) => "审查引擎未返回可验证的模型 ID。",
                }
                .into(),
            );
        } else if !missing {
            let models = identities.map(|ids| ids.into_iter().collect::<Vec<_>>().join(", "));
            out.meta.actual_models = models.to_vec();
            let label = match (partial, en) {
                (true, true) => "Reported models",
                (true, false) => "实际审查模型",
                (false, true) => "Full reviews",
                (false, false) => "双模型全量审查",
            };
            out.meta
                .checks
                .push(format!("{label} · A {} · B {}", models[0], models[1]));
            for (i, set) in sources.iter().enumerate() {
                let source = match (set.len(), set.contains(&0)) {
                    (2, _) => "A + B",
                    (_, true) => "A",
                    _ => "B",
                };
                let f = &out.findings[i];
                out.meta
                    .checks
                    .push(format!("{}:{} · {} · {source}", f.path, f.line, f.title));
            }
        }
    }
    if out.meta.no_approve || results.len() != plan.jobs.len() {
        out.require_manual(
            if en {
                "A required reviewer could not authorize automatic approval."
            } else {
                "必需任务未完成或引擎隔离条件不足，已暂停批准。"
            }
            .into(),
        );
    }
    if let Some(s) = &plan.summary {
        // Conflicting child summaries may claim opposite outcomes.
        // Keep their evidence in the checks, not in the public conclusion.
        if !conflicts.is_empty() {
            summaries.clear();
        }
        summaries.insert(0, s.clone());
    }
    out.summary = summaries.join("\n");
    Assessment {
        verdict: out,
        accounts: accounts(plan, results, &conflicts, en),
        followups: plan
            .jobs
            .iter()
            .zip(results)
            .filter(|(j, _)| matches!(j.role, Role::Contract | Role::Verify))
            .map(|(j, v)| format!("{} · {}", j.label, crate::util::truncate(&v.summary, 600)))
            .collect(),
        conflicts,
    }
}

pub(super) fn combine(plan: &Plan, results: &[Verdict], dual: bool, en: bool) -> Verdict {
    let Assessment {
        verdict: mut out,
        mut conflicts,
        accounts,
        ..
    } = assess(plan, results, dual, en);
    out.meta.checks.splice(0..0, accounts);
    // A decision may only select an existing, scoped conclusion. It can
    // never grant approval or change a reviewer's recommendation.
    let mut closed = BTreeSet::new();
    for (index, f) in out.findings.iter().enumerate() {
        let id = f.identity();
        if !conflicts.contains(&id) || out.partial() {
            continue;
        }
        let label = format!("i{}", index + 1);
        let Some(r) = plan.rulings.iter().find(|r| r.id == label) else {
            continue;
        };
        let status = match r.outcome {
            Outcome::Open => {
                out.resolved.retain(|item| item.issue_id != id);
                conflicts.remove(&id);
                if en {
                    "Lead confirmed open"
                } else {
                    "主 Agent 复核仍存在"
                }
            }
            Outcome::Closed if out.resolved.iter().any(|item| item.issue_id == id) => {
                closed.insert(id.clone());
                conflicts.remove(&id);
                if en {
                    "Lead supports closure"
                } else {
                    "主 Agent 复核支持关闭"
                }
            }
            _ => {
                if en {
                    "Lead inconclusive"
                } else {
                    "主 Agent 暂无法确认"
                }
            }
        };
        out.meta.checks.push(format!(
            "{id} · {status} · {}:{} · {}",
            f.path, r.line, r.reason
        ));
    }
    if !conflicts.is_empty() {
        out.meta.disputed = true;
        let count = conflicts.len();
        out.require_manual(if en {
            format!("Reviewers disagree on {count} issue(s). Compare their evidence in review details. No issue was closed.")
        } else {
            format!("有 {count} 条问题的审查结论不一致，请在审查详情中核对双方依据。本轮未关闭任何问题。")
        });
    }
    if out.partial() {
        out.resolved.clear();
    } else if !closed.is_empty() {
        out.findings.retain(|f| !closed.contains(&f.identity()));
    }
    out
}
