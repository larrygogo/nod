use super::*;
use crate::review::tests::{clean, finding};
use serde_json::json;

fn proposal(id: &str, file: &str, after: &[&str]) -> serde_json::Value {
    json!({"ref":id,"member":"p1","role":"module","files":[file],"focus":"inspect","depends_on":after})
}

#[test]
fn invalid_dags_or_permissions_are_rejected_as_a_whole() {
    let a = proposal("a", "f1", &["b"]);
    let b = proposal("b", "f2", &[]);
    let apply = |tasks: serde_json::Value, cap| {
        Plan::default().apply(
            &json!({"action":"plan","version":1,"tasks":tasks}).to_string(),
            3,
            true,
            cap,
            false,
            0,
        )
    };
    let p = apply(json!([a, b]), 3).unwrap();
    assert_eq!(p.repaired, 1);
    assert_eq!(p.jobs[0].files, [0, 2]);
    assert_eq!(p.jobs[2].role, Role::Second);
    assert_eq!(p.jobs[2].files, [0, 1, 2]);
    assert!(apply(json!([a, b]), 2).is_err());
    for invalid in [
        proposal("b", "f2", &["a"]),
        proposal("b", "f1", &[]),
        proposal("b", "f0", &[]),
        proposal("c", "f2", &[]),
        proposal("b", "f4", &[]),
        proposal("b", "f2", &["host_second"]),
    ] {
        assert!(apply(json!([a, invalid]), 6).is_err());
    }
    for (key, value) in [
        ("member", "p2"),
        ("engine", "api"),
        ("role", "second"),
        ("role", "publish"),
        ("ref", "host_x"),
    ] {
        let mut invalid = b.clone();
        invalid[key] = json!(value);
        assert!(apply(json!([a, invalid]), 6).is_err());
    }
    let extend =
        json!({"version":1,"action":"extend","tasks":[proposal("v","f3",&["a"])]}).to_string();
    assert!(p.apply(&extend, 3, true, 4, false, 0).is_err());
    let p = p.apply(&extend, 3, true, 4, true, 0).unwrap();
    assert_eq!(p.jobs.len(), 4);
    assert_eq!(p.jobs[3].role, Role::Verify);
    assert!(p.apply(&extend, 3, true, 6, true, 0).is_err());
    for refs in [
        json!(["i1"]),
        json!(["i1", "i1"]),
        json!(["i1", "i3"]),
        json!(["i1", "i2"]),
    ] {
        let text =
            json!({"version":1,"action":"summarize","refs":refs,"summary":"done"}).to_string();
        assert_eq!(
            p.apply(&text, 3, true, 4, false, 2).is_ok(),
            refs == json!(["i1", "i2"])
        );
    }
}

#[test]
fn smart_thresholds_and_ordered_repo_rules() {
    let mut cfg = Config::default();
    let file = |path: &str, n| FileDiff {
        path: path.into(),
        text: format!("@@ -0,0 +1 @@\n{}", "+a\n".repeat(n)),
    };
    let trigger = |files: &[FileDiff]| plan::trigger(files, &cfg).is_some();
    assert!(!trigger(&[file("a/b", 799), file("Cargo.lock", 901)]));
    assert!(trigger(&[file("a/b", 800)]));
    assert!(!trigger(&vec![file("a/b", 1); 19]));
    assert!(trigger(&vec![file("a/b", 1); 20]));
    assert!(trigger(&[file("a/x", 1), file("b/x", 1), file("c/x", 1)]));
    assert!(trigger(&[file("migrations/001.sql", 1)]));
    let mut f = file("src/file.rs", 1);
    f.text.push_str("-pub fn read() {}\n");
    assert!(trigger(&[f]));
    cfg.review.orchestration.per_repo = serde_json::from_value(json!([
        {"repo":"@me/nod","mode":"single"},{"repo":"owner/*","mode":"multi"}
    ]))
    .unwrap();
    assert_eq!(
        cfg.review.mode_for("owner/nod", "owner"),
        ReviewMode::Single
    );
    assert_eq!(
        cfg.review.mode_for("owner/nod2", "owner"),
        ReviewMode::Multi
    );
    assert!(!cfg.review.required_checks("owner/nod", "owner"));
    assert!(cfg.review.required_checks("owner/nod2", "owner"));
}

#[test]
fn lead_summary_preserves_optional_checks_from_both_lanes_without_granting_coverage() {
    let mut plan = Plan::fixed(1, true);
    plan.summary = Some("Static review complete".into());
    let mut a = clean();
    let mut b = clean();
    a.meta.actual_models.push("alpha".into());
    b.meta.actual_models.push("beta".into());
    a.verification_notes = vec!["Check SDK behavior".into()];
    b.verification_notes = vec!["Check SDK behavior".into(), "Try a release build".into()];
    let v = merge::combine(&plan, &[a.clone(), b.clone()], true, true);
    assert!(v.approve_recommended && !v.partial() && v.findings.is_empty());
    assert_eq!(
        v.verification_notes,
        ["Check SDK behavior", "Try a release build"]
    );
    assert_eq!(v.summary, "Static review complete");

    b.meta.unseen.push("missing.rs".into());
    let held = merge::combine(&plan, &[a, b], true, true);
    assert!(held.partial() && !held.approve_recommended);
    assert_eq!(held.verification_notes, v.verification_notes);
}

#[test]
fn lead_cannot_delete_downgrade_or_override_a_reviewer() {
    let mut p = Plan::fixed(1, true);
    p.summary = Some("Everything fine".into());
    let mut a = clean();
    let mut b = clean();
    a.meta.actual_models.push("a".into());
    b.meta.actual_models.push("b".into());
    b.approve_recommended = false;
    let v = merge::combine(&p, &[a.clone(), b.clone()], true, true);
    assert!(!v.approve_recommended && !v.partial());
    a.findings.push(finding("low", true, 1));
    b.findings.push(finding("high", true, 1));
    b.findings[0].verification = "additional evidence".into();
    let v = merge::combine(&p, &[a.clone(), b.clone()], true, true);
    assert_eq!(v.findings.len(), 1);
    assert_eq!(v.findings[0].severity, "high");
    assert!(v.findings[0].verification.contains("checked"));
    assert!(v.findings[0].verification.contains("additional"));
    assert!(v.meta.checks.iter().any(|s| s.contains("A + B")));
    b.meta.no_approve = true;
    assert!(merge::combine(&p, &[a.clone(), b], true, true).partial());
    assert!(merge::combine(&p, &[a], true, true).partial());
}

#[test]
fn disagreements_keep_their_evidence_local_and_never_override_coverage() {
    let plan = Plan::fixed(1, true);
    let mut a = clean();
    let mut b = clean();
    a.meta.actual_models.push("alpha".into());
    b.meta.actual_models.push("beta".into());
    let mut issue = finding("medium", true, 1);
    issue.issue_id = "issue-1".into();
    a.findings.push(issue.clone());
    for different_file in [true, false] {
        let mut other = issue.clone();
        if different_file {
            other.path = "b.py".into();
        } else {
            other.introduced_by_pr = false;
        }
        b.findings = vec![other];
        let v = merge::combine(&plan, &[a.clone(), b.clone()], true, true);
        assert!(v.meta.disputed && v.partial() && !v.approve_recommended);
    }
    a.findings.clear();
    b.findings.clear();
    let resolution = |status: &str, evidence: String| crate::review::Resolution {
        issue_id: "issue-1".into(),
        status: status.into(),
        evidence,
    };
    a.resolved.push(resolution("fixed", "Guard added".into()));
    b.resolved
        .push(resolution("invalid", format!("ghp_{}", "x".repeat(40))));
    for pair in [[a.clone(), b.clone()], [b.clone(), a.clone()]] {
        let v = merge::combine(&plan, &pair, true, false);
        assert!(!v.meta.disputed && !v.partial() && v.approve_recommended);
        assert_eq!(v.resolved.len(), 1);
        assert_eq!(v.resolved[0].status, "fixed");
        assert_eq!(v.resolved[0].evidence, "Guard added");
        let checks = v.meta.checks.join("\n");
        assert!(checks.contains("Guard added") && checks.contains("已隐藏敏感证据"));
        assert!(!checks.contains("ghp_") && !v.unable_reason.contains("Guard added"));
    }
    b.meta.unseen.push("missed.rs".into());
    let v = merge::combine(&plan, &[a, b], true, false);
    assert!(v.partial() && !v.meta.disputed && v.resolved.is_empty());
}

#[test]
fn dual_reviews_cannot_share_coverage_or_change_models_between_batches() {
    let p = Plan::fixed(2, true);
    let mut a = clean();
    let mut b = clean();
    a.meta.actual_models.push("alpha".into());
    b.meta.actual_models.push("beta".into());
    a.meta.unseen.push("a.py".into());
    b.meta.unseen.push("b.py".into());
    let split = merge::combine(&p, &[a.clone(), b.clone()], true, true);
    assert!(split.partial() && !split.approve_recommended);
    assert_eq!(split.meta.unseen, ["a.py", "b.py"]);
    assert_eq!(split.meta.actual_models, ["alpha", "beta"]);
    assert_eq!(split.meta.required_gaps.len(), 2);
    assert!(!split.unable_reason.contains("model"));
    a.meta.unseen.clear();
    b.meta.unseen.clear();
    a.meta.actual_models.push("gamma".into());
    let mixed = merge::combine(&p, &[a, b], true, true);
    assert!(mixed.partial() && mixed.unable_reason.contains("multiple model IDs"));
}

#[test]
fn slot_waiters_cannot_be_overtaken_by_new_jobs_or_a_stream_of_leads() {
    let mut q = Queue::default();
    let first = q.join("same", false);
    let abandoned = q.join("same", false);
    let second = q.join("same", false);
    let lead = q.join("lead", true);
    let another = q.join("lead", true);
    assert!(!q.grant(second, 2));
    assert!(q.grant(lead, 2));
    assert!(!q.grant(another, 2));
    assert!(q.grant(first, 2));
    assert!(!q.grant(another, 2));
    q.cancel(abandoned);
    q.used -= 1;
    assert!(q.grant(another, 2));
    let newcomer = q.join("same", false);
    q.used -= 1;
    assert!(!q.grant(newcomer, 2));
    assert!(q.grant(second, 2));
}

#[test]
fn partitions_of_one_review_rotate_behind_other_waiting_prs() {
    let mut q = Queue::default();
    let a = q.join("a", false);
    let b = q.join("a", false);
    let c = q.join("b", false);
    let d = q.join("c", false);
    assert!(q.grant(a, 4));
    assert!(!q.grant(b, 4));
    assert!(q.grant(c, 4));
    assert!(q.grant(d, 4));
    assert!(q.grant(b, 4));
}
