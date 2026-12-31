use super::{raised_before, Finding, Verdict};
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

impl Finding {
    pub(crate) fn subject(&self) -> (&str, &str) {
        (
            &self.path,
            raised_before(&self.title).unwrap_or(&self.title).trim(),
        )
    }

    /// Keep severity and evidence together, retaining the earlier issue's identity.
    /// Return true if a pre-existing finding displaced a PR blocker, so the caller
    /// can withhold approval even though the surviving finding alone would allow it.
    #[must_use]
    pub(crate) fn merge_duplicate(&mut self, mut other: Finding) -> bool {
        let rank = |x: &Finding| {
            let severity = super::SEVERITIES
                .iter()
                .position(|s| *s == x.severity)
                .unwrap_or(usize::MAX);
            (
                severity,
                !x.introduced_by_pr,
                x.verification.trim().is_empty(),
            )
        };
        if rank(&other) < rank(self) {
            std::mem::swap(self, &mut other);
        }
        for name in std::mem::take(&mut other.found_by) {
            if !self.found_by.contains(&name) {
                self.found_by.push(name);
            }
        }
        let status_rank = |s: &str| match s {
            "partially_fixed" | "disputed" => 2,
            "still_open" => 1,
            _ => 0,
        };
        if self.issue_id.is_empty() && !other.issue_id.is_empty() {
            self.issue_id.clone_from(&other.issue_id);
            self.status.clone_from(&other.status);
        } else if !self.issue_id.is_empty()
            && self.issue_id == other.issue_id
            && status_rank(&other.status) > status_rank(&self.status)
        {
            self.status.clone_from(&other.status);
        }
        !self.introduced_by_pr && super::blocks_approval(&other)
    }

    pub(crate) fn identity(&self) -> String {
        if !self.issue_id.is_empty() {
            return self.issue_id.clone();
        }
        let (path, title) = self.subject();
        let digest = Sha256::digest(format!("{path}\0{title}\0{}", self.line));
        format!("{digest:x}")[..16].to_owned()
    }

    /// Only IDs from the supplied history can identify a finding across reviews
    /// or batches. Models sometimes number new findings or copy discussion IDs.
    pub(crate) fn normalize_open_id(&mut self, ids: &HashSet<String>) {
        if !ids.contains(self.issue_id.trim()) {
            self.issue_id.clear();
        } else if self.issue_id.trim() != self.issue_id {
            self.issue_id = self.issue_id.trim().to_owned();
        }
        if ids.is_empty()
            && matches!(
                self.status.as_str(),
                "still_open" | "partially_fixed" | "disputed"
            )
        {
            self.status = "new".into();
        }
    }
}

/// Check the entire transition before the verdict can reach approval or publication.
pub fn reconcile(
    v: &mut Verdict,
    previous: &[Finding],
    published: impl Fn(&str) -> bool,
    en: bool,
) -> Result<()> {
    // Only earlier Nod findings can be closed. A first review may mention resolved
    // discussion threads here, which have no bearing on the current findings.
    let partial = v.partial();
    if previous.is_empty() || partial {
        v.resolved.clear();
    }
    let ids: HashSet<_> = previous.iter().map(Finding::identity).collect();
    let mut accounted = HashSet::new();
    // Repeating identical evidence is harmless. Conflicting resolutions still fail.
    let mut seen = HashSet::new();
    v.resolved
        .retain(|r| seen.insert((r.issue_id.clone(), r.status.clone(), r.evidence.clone())));
    for r in &v.resolved {
        let id = crate::util::truncate(r.issue_id.trim(), 64);
        ensure!(
            ids.contains(&r.issue_id),
            "invalid or repeated resolution (unknown issue_id: {id})"
        );
        ensure!(
            accounted.insert(r.issue_id.clone()),
            "invalid or repeated resolution (duplicate issue_id: {id})"
        );
        ensure!(
            matches!(r.status.as_str(), "fixed" | "invalid"),
            "invalid or repeated resolution (invalid status: {} for issue_id: {id})",
            crate::util::truncate(r.status.trim(), 32)
        );
        ensure!(
            !r.evidence.trim().is_empty(),
            "invalid or repeated resolution (empty evidence for issue_id: {id})"
        );
    }
    let mut active = HashSet::new();
    for f in &mut v.findings {
        f.normalize_open_id(&ids);
        let mut matches = previous.iter().filter(|old| old.subject() == f.subject());
        let first = matches.next();
        let exact = first.filter(|_| matches.next().is_none());
        if f.issue_id.is_empty() {
            if let Some(old) = exact {
                f.issue_id = old.identity();
            }
        } else if let Some(old) = exact {
            ensure!(
                old.identity() == f.issue_id,
                "conflicting issue IDs (got: {}, expected: {})",
                crate::util::truncate(f.issue_id.trim(), 64),
                old.identity()
            );
        }
        let id = f.identity();
        ensure!(active.insert(id.clone()), "duplicate finding");
        if ids.contains(&id) {
            ensure!(
                accounted.insert(id.clone()),
                "finding both resolved and open"
            );
            if f.status.is_empty() || f.status == "new" {
                f.status = "still_open".into();
            }
            ensure!(
                matches!(
                    f.status.as_str(),
                    "still_open" | "partially_fixed" | "disputed"
                ),
                "invalid open status"
            );
            if published(&id) && raised_before(&f.title).is_none() {
                f.title.push_str(if en {
                    " (raised in discussion)"
                } else {
                    "（已有评论提过）"
                });
            }
        } else {
            ensure!(
                f.status.is_empty() || f.status == "new",
                "missing previous issue ID"
            );
            f.status = "new".into();
        }
        f.issue_id = id;
        if matches!(f.severity.as_str(), "medium" | "high") {
            ensure!(
                !f.verification.trim().is_empty(),
                "missing counterexample check"
            );
        }
    }
    if partial {
        return Ok(());
    }
    ensure!(accounted == ids, "previous finding missing from review");
    if !previous.is_empty() {
        let new = v.findings.iter().filter(|f| f.status == "new").count();
        let open = v.findings.len() - new;
        let fixed = v.resolved.iter().filter(|r| r.status == "fixed").count();
        let invalid = v.resolved.len() - fixed;
        let counts = if en {
            format!("{new} new, {open} still open, {fixed} fixed, {invalid} withdrawn.")
        } else {
            format!("新增 {new} 条，仍需关注 {open} 条，已修复 {fixed} 条，撤回误报 {invalid} 条。")
        };
        // Keep the reviewer's explanation, including any unresolved business rule.
        if !v.summary.starts_with(&counts) {
            v.summary = format!("{counts}\n{}", v.summary.trim())
                .trim_end()
                .to_owned();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::{
        tests::{clean, finding},
        Resolution,
    };

    fn reconcile(v: &mut Verdict, previous: &[Finding], published: bool, en: bool) -> Result<()> {
        super::reconcile(v, previous, |_| published, en)
    }

    #[test]
    fn without_history_open_findings_get_local_ids_and_still_block_approval() {
        for status in ["new", "", "still_open", "partially_fixed", "disputed"] {
            let mut v = clean();
            let mut f = finding("high", true, 8);
            let id = f.identity();
            f.issue_id = "discussion-123".into();
            f.status = status.into();
            v.findings.push(f);
            reconcile(&mut v, &[], false, true).unwrap();
            assert_eq!(v.findings[0].issue_id, id);
            assert_eq!(v.findings[0].status, "new");
            assert!(crate::review::blocks_approval(&v.findings[0]));
        }
    }

    #[test]
    fn corrects_a_stray_id_only_when_the_previous_issue_is_unambiguous() {
        let old = [finding("medium", true, 12)];
        let mut v = clean();
        let mut open = finding("medium", true, 20);
        open.issue_id = "mistyped".into();
        open.status = "partially_fixed".into();
        let mut new = finding("high", true, 30);
        new.title = "another problem".into();
        let new_id = new.identity();
        new.issue_id = "model-generated".into();
        new.status = "new".into();
        v.findings = vec![open, new];
        reconcile(&mut v, &old, false, true).unwrap();
        assert_eq!(v.findings[0].issue_id, old[0].identity());
        assert_eq!(v.findings[0].status, "partially_fixed");
        assert_eq!(v.findings[1].issue_id, new_id);
        assert_eq!(v.findings[1].status, "new");
        v.findings[0].issue_id = "mistyped".into();
        v.findings[0].title = "unrelated".into();
        assert!(reconcile(&mut v, &old, false, true).is_err());
        v.findings[0].status = "new".into();
        assert!(reconcile(&mut v, &old, false, true).is_err());
    }

    #[test]
    fn a_recognized_id_cannot_override_a_different_unique_match() {
        let mut old = [finding("medium", true, 12), finding("medium", true, 20)];
        old[1].title = "another problem".into();
        let mut v = clean();
        v.findings = old.to_vec();
        v.findings[0].issue_id = old[1].identity();
        v.findings[1].issue_id = old[0].identity();
        let err = reconcile(&mut v, &old, false, true)
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("conflicting issue IDs"));
        assert!(err.contains(&old[0].identity()) && err.contains(&old[1].identity()));
    }

    #[test]
    fn moved_issue_keeps_identity_and_cannot_also_be_fixed() {
        let old = [finding("medium", true, 180)];
        let mut v = clean();
        v.findings.push(finding("medium", true, 201));
        reconcile(&mut v, &old, true, true).unwrap();
        assert_eq!(v.findings[0].issue_id, old[0].identity());
        assert!(raised_before(&v.findings[0].title).is_some());
        v.resolved.push(Resolution {
            issue_id: old[0].identity(),
            status: "fixed".into(),
            evidence: "counted before returning".into(),
        });
        assert!(reconcile(&mut v, &old, true, true).is_err());
        v.findings.clear();
        v.resolved.push(v.resolved[0].clone());
        let mut conflict = v.clone();
        conflict.resolved[1].status = "invalid".into();
        assert!(reconcile(&mut conflict, &old, true, true).is_err());
        reconcile(&mut v, &old, true, true).unwrap();
        assert!(v.summary.contains("1 fixed"));
    }

    #[test]
    fn followup_rejects_an_unrelated_resolution_even_when_all_findings_are_present() {
        let old = [finding("medium", true, 1)];
        let mut v = clean();
        v.findings = old.to_vec();
        v.resolved.push(Resolution {
            issue_id: "discussion-123".into(),
            status: "fixed".into(),
            evidence: "The author replied.".into(),
        });
        let err = reconcile(&mut v, &old, true, true).unwrap_err().to_string();
        assert!(err.starts_with("invalid or repeated resolution"));
        assert!(err.contains("discussion-123"));
    }

    #[test]
    fn followup_keeps_the_open_question_alongside_counts() {
        let old = [finding("medium", true, 1)];
        let mut v = clean();
        v.summary = "Confirm whether the chart counts withdrawn approvals.".into();
        v.findings = old.to_vec();
        reconcile(&mut v, &old, true, true).unwrap();
        assert!(v.summary.contains("1 still open"));
        assert!(v.summary.contains("withdrawn approvals"));
    }

    #[test]
    fn rejects_missing_history_or_unverified_blocker() {
        let old = [finding("medium", true, 1)];
        let mut v = clean();
        assert!(reconcile(&mut v, &old, true, false).is_err());
        v.findings = old.to_vec();
        v.findings[0].verification.clear();
        assert!(reconcile(&mut v, &[], false, false).is_err());
    }

    #[test]
    fn merge_duplicate_preserves_followup_status_over_still_open() {
        let mut winner = finding("high", true, 1);
        winner.issue_id = "same-id".into();
        winner.status = "still_open".into();
        let mut loser = finding("medium", true, 1);
        loser.issue_id = "same-id".into();
        loser.status = "partially_fixed".into();
        let _ = winner.merge_duplicate(loser);
        assert_eq!(winner.status, "partially_fixed");
    }
}
