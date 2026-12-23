use super::*;
use crate::config::quality::Quality;
use crate::config::Callers;

fn setup_quality(mode: &str) -> Quality {
    serde_json::from_value(json!({
        "repo":"o/r","account":"github","spec":mode,
        "requirements":[{"id":"R1","version":"v3","source":"approved local source","text":"private criterion for the list and detail screen"},
            {"id":"R2","version":"v3","source":"unrelated","text":"another ticket must not be sent","pr":2}]
    })).unwrap()
}

fn report() -> Value {
    json!({"version":1,"results":[{"id":"q1","file":"f1","side":"new","line":1,"status":"missing",
        "trace":"The only retry handler is registered on details.","assertion":"assert True cannot verify the list",
        "counterexample":"Cancelled order has no retry handler on the list.",
        "issues":[{"severity":"medium","title":"List does not offer retry","impact":"Retry is unreachable after cancellation. Register the list handler."}]
    }]})
}

#[test]
fn only_confirmed_hints_reach_a_matching_static_review_and_never_the_primary() {
    let (f, engine, dir) = setup();
    let mut replies = vec![];
    for _ in 0..3 {
        replies.extend([("model-a", good()), ("model-a", report())]);
    }
    let s = serve(replies);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.mode = ReviewMode::Single;
    let mut q = setup_quality("required");
    q.use_lessons = true;
    en.cfg.review.quality = vec![q];
    en.review_one(&f.pr());
    let entry = e(&en);
    let issue = entry.verdict.unwrap().findings[0].identity();
    let mut db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let mut request = crate::feedback::FeedbackRequest {
        account: "github".into(),
        key: f.pr().key(),
        run: entry.run_id,
        head: entry.sha,
        issue,
        prev: String::new(),
        event: uuid::Uuid::new_v4().to_string(),
        action: "allowed".into(),
        note: "private business evidence".into(),
    };
    let annotate = |db: &mut rusqlite::Connection, r: &crate::feedback::FeedbackRequest| {
        crate::feedback::record_from(db, r, util::now(), "local-desktop").unwrap()
    };
    annotate(&mut db, &request);
    request.prev = request.event;
    request.event = uuid::Uuid::new_v4().to_string();
    request.action = "approve".into();
    request.note = "Only check demo orders against documentedLimit42.".into();
    annotate(&mut db, &request);
    // A second PR on the same account and repository with the same applicable clause.
    let mut next = f.pr();
    next.number = 2;
    let mut q = en.cfg.review.quality[0].clone();
    q.requirements.retain(|c| c.pr == 0);
    en.cfg.review.quality = vec![q];
    en.review_one(&next);
    let sent = generations(&s);
    assert_eq!(sent.len(), 4);
    assert!(!sent[2].body.contains("documentedLimit42"));
    assert!(sent[3].body.contains("documentedLimit42"));
    assert!(sent
        .iter()
        .all(|r| !r.body.contains("private business evidence")));
    crate::feedback::revoke(&mut db, "github", "o/r", &request.event).unwrap();
    next.number = 3;
    en.review_one(&next);
    assert!(!generations(&s)[5].body.contains("documentedLimit42"));
}

#[test]
fn feishu_feedback_is_bound_to_the_recipient_message_issue_and_revision() {
    let (f, engine, dir) = setup();
    let mut q = setup_quality("off");
    q.feishu_feedback = true;
    let en = with_cfg(&engine, |c| c.review.quality = vec![q]);
    let key = "o/r#1";
    let db = dir.path().join("nod.db");
    en.review_one(&f.pr());
    let entry = e(&en);
    let v = entry.verdict.as_ref().unwrap();
    assert_eq!(entry.status, "posted");
    let card = crate::notify::feishu::render(
        "en",
        key,
        &entry,
        entry.last_pr_status.as_ref(),
        "me",
        false,
    );
    let text = card.to_string();
    let issue = v.findings[0].identity();
    assert!(
        text.contains("false_positive") && text.contains("review_again") && text.contains(&issue)
    );
    let d = Daemon::with_db("github", en, db.clone());
    let req = json!({"action":"feedback","label":"false_positive","key":key,"sha":HEAD,"run":entry.run_id,"issue":issue});
    let ids = ClickIds {
        message_id: "om_1".into(),
        open_id: "me-id".into(),
        ..Default::default()
    };
    assert!(d
        .on_action(
            req.clone(),
            ClickIds {
                open_id: "other".into(),
                ..ids.clone()
            }
        )
        .is_err());
    assert!(d
        .on_action(
            req.clone(),
            ClickIds {
                message_id: "old".into(),
                ..ids.clone()
            }
        )
        .is_err());
    for field in ["sha", "run", "issue", "label"] {
        let mut other = req.clone();
        other[field] = json!("old");
        assert!(d.on_action(other, ids.clone()).is_err());
    }
    for _ in 0..2 {
        d.on_action(req.clone(), ids.clone()).unwrap();
    }
    let c = crate::db::connect(&db).unwrap();
    let (n, actor): (i64, String) = c
        .query_row("SELECT count(*),actor FROM review_feedback", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(n, 1);
    assert!(actor.starts_with("feishu:") && !actor.contains("me-id"));
    assert_eq!(f.w().posts, ["COMMENT"]);
    let again = json!({"action":"review_again","key":key,"sha":HEAD,"run":entry.run_id});
    f.w().pr_head = "new-head".into();
    assert!(d.on_action(again.clone(), ids.clone()).is_err());
    f.w().pr_head = HEAD.into();
    d.on_action(again.clone(), ids.clone()).unwrap();
    assert_eq!(e(&d.engine).status, "queued");
    assert!(d.on_action(again, ids).is_err());
}

#[test]
fn mixed_checks_retain_a_valid_blocker_while_repairing_the_other_result() {
    for (required, other_id) in [(false, "q2"), (true, "q2"), (false, "q999"), (true, "q999")] {
        let (f, engine, dir) = setup();
        let mut response = report();
        response["results"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":other_id,"waiver":"approved by PR"}));
        let mut retry = response.clone();
        // Rewriting the first answer on a correction must not erase evidence.
        retry["results"][0]["issues"] = json!([]);
        retry["results"][0]["status"] = json!("met");
        let s = serve(vec![
            ("model-a", good()),
            ("model-a", response),
            ("model-a", retry),
        ]);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.mode = ReviewMode::Single;
        let mut q = setup_quality("required");
        q.standards = if required {
            Callers::Required
        } else {
            Callers::On
        };
        q.guidelines.push(serde_json::from_value(json!({"id":"S1","source":"team","version":"1","text":"Apply documented accessibility rules."})).unwrap());
        en.cfg.review.quality = vec![q];
        en.review_one(&f.pr());
        let entry = e(&en);
        let v = entry.verdict.unwrap();
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.partial(), required);
        assert_eq!(requests(dir.path()), 3);
        assert_ne!(entry.event.as_deref(), Some("APPROVE"));
        assert!(v
            .meta
            .checks
            .iter()
            .any(|s| s.contains("S1") && s.contains("invalid")));
    }
}

#[test]
fn requirement_is_independent_scoped_and_writes_only_the_public_finding() {
    for multi in [true, false] {
        let (f, engine, dir) = setup();
        let mut replies = if multi {
            vec![
                ("model-a", plan()),
                ("model-a", good()),
                ("model-a", good()),
                ("model-a", summary()),
            ]
        } else {
            vec![("model-a", good())]
        };
        let index = replies.len();
        replies.push(("model-a", report()));
        let s = serve(replies);
        let mut en = configured(&f, &engine, &s);
        if !multi {
            en.cfg.review.orchestration.mode = ReviewMode::Single;
        }
        en.cfg.review.quality = vec![setup_quality("required")];
        en.review_one(&f.pr());
        let entry = e(&en);
        assert_eq!(entry.event.as_deref(), Some("COMMENT"), "{:?}", entry.error);
        let v = entry.verdict.unwrap();
        assert!(!v.partial() && !v.approve_recommended);
        assert_eq!(v.findings.len(), 1);
        assert!(v
            .meta
            .checks
            .iter()
            .any(|s| s.contains("R1@v3") && s.contains("assert True")));
        let seen = generations(&s);
        assert_eq!(seen.len(), index + 1);
        assert_eq!(requests(dir.path()), seen.len() as u32);
        assert_eq!(v.meta.input_tokens, Some(10 * seen.len() as u64));
        assert!(seen[..index]
            .iter()
            .all(|r| !r.body.contains("private criterion")));
        assert!(
            seen[index].body.contains("private criterion")
                && !seen[index].body.contains("another ticket")
        );
        let body = f.w().bodies.last().unwrap().to_string();
        assert!(
            !body.contains("approved local source")
                && !body.contains("private criterion")
                && !body.contains("assert True")
        );
        let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
        let ranges: String = db
            .query_row(
                "SELECT ranges FROM review_evidence WHERE task_id='base/quality'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ranges.contains("a.py") && ranges.contains("b.py"));
    }
}

#[test]
fn observation_never_sends_data_changes_approval_or_spends_a_task() {
    for mode in ["off", "observe"] {
        let (f, engine, dir) = setup();
        let s = serve(vec![("model-a", good())]);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.mode = ReviewMode::Single;
        en.cfg.review.quality = vec![setup_quality(mode)];
        en.cfg.review.max_requests = 1;
        en.review_one(&f.pr());
        let v = e(&en).verdict.unwrap();
        assert_eq!(requests(dir.path()), 1);
        assert_eq!(e(&en).event.as_deref(), Some("APPROVE"));
        assert_eq!(
            v.meta
                .checks
                .iter()
                .any(|s| s.contains("Local observation")),
            mode == "observe"
        );
        assert!(!generations(&s)[0].body.contains("private criterion"));
        assert!(!f.w().bodies[0].to_string().contains("Local observation"));
        assert!(v.meta.required_policy.is_empty());
    }
}

#[test]
fn invalid_or_missing_evidence_holds_required_check_even_for_always_approval() {
    for scenario in [
        "invalid", "optional", "missing", "unknown", "budget", "capacity",
    ] {
        let (f, engine, dir) = setup();
        let mut bad = report();
        if scenario == "unknown" {
            bad["results"][0]["status"] = json!("uncertain");
            bad["results"][0]["issues"] = json!([]);
        } else {
            bad["results"][0]["file"] = json!("f404");
        }
        let s = serve(vec![("model-a", good()), ("model-a", bad)]);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.mode = ReviewMode::Single;
        let mut q = setup_quality(if scenario == "optional" {
            "on"
        } else {
            "required"
        });
        if scenario == "missing" {
            q.requirements.clear();
        }
        if scenario == "capacity" {
            en.cfg.review.orchestration.max_children = 1;
            en.cfg.review.orchestration.parallel_per_pr = 1;
        }
        if scenario == "budget" {
            en.cfg.review.max_requests = 1;
        }
        en.cfg.review.quality = vec![q];
        en.cfg.approve.always = vec![AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        }];
        en.review_one(&f.pr());
        let entry = e(&en);
        assert_eq!(
            entry.event.as_deref() == Some("APPROVE"),
            scenario == "optional",
            "{scenario} {:?}",
            entry.error
        );
        let v = entry.verdict.unwrap();
        assert_eq!(v.partial(), scenario != "optional", "{scenario}");
        if matches!(scenario, "invalid" | "unknown") {
            assert!(v
                .meta
                .checks
                .iter()
                .any(|s| s.contains("approved local source")));
            assert!(!v.unable_reason.contains("approved local source"));
            let note = entry.note.as_ref().expect("manual notification");
            assert!(!note.text.contains("approved local source"));
            assert!(note.text.contains("review details"));
        }
        assert!(v.findings.is_empty());
        assert_eq!(
            requests(dir.path()),
            match scenario {
                "missing" | "budget" | "capacity" => 1,
                "unknown" => 2,
                _ => 3,
            }
        );
    }
}

#[test]
fn invalid_references_are_repaired_once_and_observation_does_not_change_strict_policy() {
    let (f, engine, dir) = setup();
    let s = serve(vec![
        ("model-a", good()),
        ("model-a", json!({"version":1,"results":[]})),
        ("model-a", report()),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.mode = ReviewMode::Single;
    en.cfg.review.quality = vec![setup_quality("required")];
    en.review_one(&f.pr());
    let v = e(&en).verdict.unwrap();
    assert_eq!(v.meta.input_tokens, Some(30));
    assert_eq!(requests(dir.path()), 3);
    assert!(v.satisfies_policy(&en.cfg, "o/r", "me"));
    let q = &mut en.cfg.review.quality[0];
    q.standards = Callers::Observe;
    assert!(v.satisfies_policy(&en.cfg, "o/r", "me"));
    en.cfg.review.quality[0].requirements[0].version = "v4".into();
    assert!(!v.satisfies_policy(&en.cfg, "o/r", "me"));
}
