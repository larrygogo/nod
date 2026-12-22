use super::*;
fn applicable(q: &Quality, files: &[&FileDiff], c: &Connection) -> Result<Vec<Lesson>> {
    Ok(super::applicable(
        q,
        files,
        lessons(c, &q.account, &q.repo, now())?,
    ))
}
use crate::config::Callers;
use crate::record::Round;
use crate::review::tests::{clean, finding};

fn setup() -> (Connection, FeedbackRequest, Quality, FileDiff) {
    let mut c = db::open_at(std::path::Path::new(":memory:")).unwrap();
    let q = Quality {
        account: "github".into(),
        repo: "o/r".into(),
        spec: Callers::On,
        use_lessons: true,
        ..Default::default()
    };
    let file = FileDiff {
        path: "a.py".into(),
        text: "@@ -0,0 +1 @@\n+x\n".into(),
    };
    let mut v = clean();
    let f = finding("medium", true, 1);
    let id = f.identity();
    v.findings.push(f);
    stamp(&q, std::slice::from_ref(&file), &mut v);
    assert!(v.meta.lesson_anchors.contains_key(&id));
    let mut e = Entry {
        sha: "abc".into(),
        verdict_sha: "abc".into(),
        run_id: "run".into(),
        status: "posted".into(),
        event: Some("COMMENT".into()),
        ..Default::default()
    };
    e.push_round(Round {
        run_id: "run".into(),
        sha: "abc".into(),
        findings: v.findings.clone(),
        ..Default::default()
    });
    e.verdict = Some(v);
    db::write_prs(
        &mut c,
        "github",
        &[("o/r#1", &serde_json::to_string(&e).unwrap())],
        &[],
    )
    .unwrap();
    let r = FeedbackRequest {
        account: "github".into(),
        key: "o/r#1".into(),
        head: "abc".into(),
        run: "run".into(),
        issue: id,
        prev: String::new(),
        event: uuid::Uuid::new_v4().to_string(),
        action: "false_positive".into(),
        note: "quantities are bounded".into(),
    };
    (c, r, q, file)
}
fn next(r: &mut FeedbackRequest, action: &str, note: &str) {
    r.prev = std::mem::replace(&mut r.event, uuid::Uuid::new_v4().to_string());
    r.action = action.into();
    r.note = note.into();
}

#[test]
fn repeated_false_positives_are_counted_by_distinct_pr_without_auto_approval() {
    let (mut db, mut req, q, file) = setup();
    let raw = crate::db::review(&db, &req.account, &req.key)
        .unwrap()
        .unwrap();
    crate::db::write_prs(&mut db, &req.account, &[("o/r#2", &raw)], &[]).unwrap();
    assert_eq!(record(&mut db, &req, now()).unwrap().similar_prs, 1);
    req.key = "o/r#2".into();
    req.event = uuid::Uuid::new_v4().to_string();
    let view = record(&mut db, &req, now()).unwrap();
    assert_eq!(view.similar_prs, 2);
    assert!(applicable(&q, &[&file], &db).unwrap().is_empty());
    next(&mut req, "undo", "");
    assert_eq!(record(&mut db, &req, now()).unwrap().similar_prs, 1);
}

#[test]
fn regression_requires_a_verified_fix_on_the_same_baseline() {
    let (db, req, ..) = setup();
    let raw = crate::db::review(&db, &req.account, &req.key)
        .unwrap()
        .unwrap();
    let mut entry = crate::record::parse_entry(&raw).unwrap();
    entry.rounds.insert(
        0,
        Round {
            run_id: "old".into(),
            sha: "old_sha".into(),
            resolved: vec![review::Resolution {
                issue_id: req.issue.clone(),
                status: "fixed".into(),
                evidence: "guard added".into(),
            }],
            ..Default::default()
        },
    );
    let regression = |e: &Entry| {
        view(&db, &req.account, &req.key, e, &req.issue)
            .unwrap()
            .unwrap()
            .regression
    };
    assert!(regression(&entry));
    entry.rounds[0].merge_base = "different".into();
    assert!(!regression(&entry));
}

#[test]
fn annotations_are_idempotent_never_change_votes_and_undo_is_append_only() {
    let (mut c, mut r, q, f) = setup();
    let before = db::review(&c, "github", "o/r#1").unwrap();
    let at = now();
    record(&mut c, &r, at).unwrap();
    record(&mut c, &r, at).unwrap();
    assert!(applicable(&q, &[&f], &c).unwrap().is_empty());
    let stale = r.clone();
    next(
        &mut r,
        "approve",
        "Check endpoint A only, verify the configured limit on each request.",
    );
    record(&mut c, &r, at).unwrap();
    assert_eq!(applicable(&q, &[&f], &c).unwrap().len(), 1);
    assert!(record(&mut c, &stale, at).is_err());
    next(&mut r, "undo", "");
    assert!(record(&mut c, &r, at).unwrap().label.is_empty());
    assert!(applicable(&q, &[&f], &c).unwrap().is_empty());
    assert_eq!(before, db::review(&c, "github", "o/r#1").unwrap());
    assert_eq!(
        c.query_row("SELECT count(*) FROM review_feedback", [], |x| x
            .get::<_, u32>(0))
            .unwrap(),
        3
    );
}

#[test]
fn stale_wrong_account_and_unsolicited_approval_are_rejected() {
    let (mut c, r, _, _) = setup();
    for field in ["account", "key", "head", "run", "issue", "prev", "action"] {
        let mut raw = serde_json::to_value(&r).unwrap();
        raw[field] = serde_json::json!(if field == "action" {
            "approve"
        } else {
            "wrong"
        });
        let input = serde_json::from_value(raw).unwrap();
        assert!(record(&mut c, &input, now()).is_err());
    }
    let mut bad = r;
    bad.note = "sk-aaaaaaaaaaaaaaaaaaaaaaaa".into();
    assert!(record(&mut c, &bad, now()).is_err());
}

#[test]
fn only_exact_active_scopes_can_supply_hints_and_revocation_survives_a_new_head() {
    let (mut c, mut r, mut q, mut f) = setup();
    let at = now();
    r.action = "allowed".into();
    record(&mut c, &r, at).unwrap();
    next(
        &mut r,
        "approve",
        "Only for the documented demo order path.",
    );
    record(&mut c, &r, at).unwrap();
    assert_eq!(applicable(&q, &[&f], &c).unwrap().len(), 1);
    assert!(lessons(&c, "other", "o/r", at).unwrap().is_empty());
    assert!(lessons(&c, "github", "o/other", at).unwrap().is_empty());
    assert!(lessons(&c, "github", "o/r", at + LIFETIME)
        .unwrap()
        .is_empty());
    q.spec = Callers::Required;
    assert!(applicable(&q, &[&f], &c).unwrap().is_empty());
    q.spec = Callers::On;
    f.text.push_str("+y\n");
    assert!(applicable(&q, &[&f], &c).unwrap().is_empty());
    c.execute("UPDATE prs SET entry=json_set(entry,'$.sha','new')", [])
        .unwrap();
    assert!(record(&mut c, &r, at).is_err());
    assert!(revoke(&mut c, "other", "o/r", &r.event).is_err());
    revoke(&mut c, "github", "o/r", &r.event).unwrap();
    assert!(lessons(&c, "github", "o/r", at).unwrap().is_empty());
    assert!(revoke(&mut c, "github", "o/r", &r.event).is_err());
}
