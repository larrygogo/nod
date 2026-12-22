//! Merge by evidence, never by vote. A lead sees the resulting index and
//! can request more checks but cannot replace findings or authorize approval.
use super::plan::{Plan, Role};
use crate::review::{self, Verdict};
use std::collections::{BTreeSet, HashSet};

pub(super) fn combine(plan: &Plan, results: &[Verdict], dual: bool, en: bool) -> Verdict {
    let mut out = Verdict {
        approve_recommended: true,
        ..Default::default()
    };
    let mut sources: Vec<BTreeSet<usize>> = Vec::new();
    let mut identities = [BTreeSet::new(), BTreeSet::new()];
    let mut uncertain = false;
    let mut conflict = false;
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
        out.meta.no_approve |= v.meta.no_approve;
        out.meta.unseen.extend(v.meta.unseen.clone());
        out.meta.unseen_minor.extend(v.meta.unseen_minor.clone());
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
            out.require_manual(format!("{} · {reason}", job.label));
        }
        if !v.summary.is_empty() && (plan.summary.is_none() || !v.approve_recommended) {
            summaries.push(format!(
                "{} · {}",
                job.label,
                crate::util::truncate(&v.summary, 600)
            ));
        }
        for finding in &v.findings {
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
                conflict |= old.introduced_by_pr != finding.introduced_by_pr
                    || (!old.issue_id.is_empty()
                        && !finding.issue_id.is_empty()
                        && old.subject() != finding.subject());
                conflict |= old.merge_duplicate(finding.clone());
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
                out.findings.push(finding.clone());
                sources.push(BTreeSet::from([lane]));
            }
        }
        for resolution in &v.resolved {
            if let Some(old) = out
                .resolved
                .iter_mut()
                .find(|r| r.issue_id == resolution.issue_id)
            {
                conflict |= old.status != resolution.status;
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
    conflict |= out.resolved.iter().any(|r| open.contains(&r.issue_id));
    if conflict {
        out.require_manual(
            if en {
                "Conflicting issue evidence. Check the original findings."
            } else {
                "问题归属或处理状态存在冲突，请核对原始证据。"
            }
            .into(),
        );
    }
    if dual {
        if uncertain
            || identities.iter().any(|ids| ids.len() != 1)
            || results.iter().any(Verdict::partial)
            || !identities[0].is_disjoint(&identities[1])
        {
            out.require_manual(
                if en {
                    "The two complete reviews did not establish distinct model identities."
                } else {
                    "两路全量审查未能确认模型身份不同。"
                }
                .into(),
            );
        } else {
            let models = identities.map(|ids| ids.into_iter().collect::<Vec<_>>().join(", "));
            out.meta.actual_models = models.to_vec();
            let label = if en {
                "Full reviews"
            } else {
                "双模型全量审查"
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
        summaries.insert(0, s.clone());
    }
    out.summary = summaries.join("\n");
    if out.partial() {
        out.resolved.clear();
    }
    out
}
