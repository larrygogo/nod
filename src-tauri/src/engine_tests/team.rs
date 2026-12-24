//! Drive the real planner, router, budget, journal and approval path. Only
//! the Git host and the model HTTP endpoint are fakes.
use super::*;
use crate::config::{Followup, PoolModel, ReviewMode};
use crate::forge::http::fake;
mod quality;

fn serve(payloads: Vec<(&str, Value)>) -> fake::Fake {
    fake::serve(
        payloads
            .into_iter()
            .map(|(model, v)| {
                ("POST /v1/chat/completions",200,
        json!({"model":model,"choices":[{"message":{"role":"assistant","content":v.to_string()}}],
            "usage":{"prompt_tokens":10,"completion_tokens":5}}).to_string())
            })
            .collect(),
    )
}

// Model metadata requests do not generate a completion.
fn generations(s: &fake::Fake) -> Vec<fake::Seen> {
    s.seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "POST")
        .cloned()
        .collect()
}

fn good() -> Value {
    json!({"summary":"clean","approve_recommended":true,"findings":[],"unable_reason":""})
}

#[test]
fn restart_rebuilds_only_parent_after_all_children_finish_at_the_limit() {
    let (f, engine, dir) = setup();
    let s = serve(vec![
        ("model-a", plan()),
        ("model-a", good()),
        ("model-a", good()),
        ("model-a", summary()),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.max_requests = 4;
    en.cfg.review.max_attempts = 3;
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER interrupt_commit BEFORE UPDATE ON prs
        WHEN json_extract(NEW.entry,'$.status')='reviewed'
        BEGIN SELECT RAISE(ABORT,'simulated crash'); END;",
    )
    .unwrap();
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "reviewing");
    assert_eq!(requests(dir.path()), 4);
    assert!(f.w().posts.is_empty());
    // Simulate a worker lost just before checkpointing the parent. Keep
    // every child result, including the lead's two validated JSON replies.
    db.execute_batch(
        "DROP TRIGGER interrupt_commit;
        UPDATE review_tasks SET result=NULL,state='running',finished=NULL WHERE task_id='base';",
    )
    .unwrap();
    en.cfg.review.orchestration.parallel_total += 1;
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.cfg.review.debug = !en.cfg.review.debug;
    let d = super::tasks::resume(&en, &f, dir.path());
    let entry = e(&d.engine);
    assert_eq!(entry.status, "posted");
    assert_eq!(entry.verdict.unwrap().meta.input_tokens, Some(40));
    assert_eq!(f.w().posts, ["APPROVE"]);
    assert_eq!(generations(&s).len(), 4);
    let count: u32 = db
        .query_row("SELECT count(result) FROM review_tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn parallel_restart_only_retries_the_interrupted_partition_and_discards_its_late_reply() {
    let (f, engine, dir) = setup();
    let s = serve(vec![("model-a", plan()), ("model-a", summary())]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.max_requests = 5;
    en.cfg.review.max_attempts = 2;
    let (entered, wait) = std::sync::mpsc::channel();
    let (release, resume_ask) = std::sync::mpsc::channel();
    f.w().pause_ask = Some((entered, resume_ask));
    f.w().route_api = false;
    f.w().verdict = Some(clean());
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    thread::scope(|scope| {
        let first = scope.spawn(|| en.review_one(&f.pr()));
        wait.recv_timeout(Duration::from_secs(10)).unwrap();
        // One partition can finish while the other is still blocked.
        let completed = || {
            db.query_row(
                "SELECT count(*) FROM review_tasks WHERE state='succeeded'",
                [],
                |r| r.get::<_, u32>(0),
            )
            .unwrap()
                == 2
        };
        wait_for(completed);
        assert!(completed());
        assert_eq!(f.w().asked.len(), 2);
        let d = super::tasks::resume(&en, &f, dir.path());
        release.send(()).unwrap();
        first.join().unwrap();
        assert_eq!(e(&d.engine).status, "posted");
        assert_eq!(f.w().asked.len(), 3);
        assert_eq!(generations(&s).len(), 2);
        assert_eq!(requests(dir.path()), 5);
        assert_eq!(f.w().posts, ["APPROVE"]);
    });
}

#[test]
fn free_slot_starts_the_next_partition_before_a_slow_sibling_finishes() {
    let (f, engine, _dir) = setup();
    let mut p = plan();
    p["tasks"]
        .as_array_mut()
        .unwrap()
        .push(task("check", "f1", "verify"));
    let s = serve(vec![("model-a", p), ("model-a", summary())]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.parallel_per_pr = 2;
    let (entered, wait) = std::sync::mpsc::channel();
    let (release, resume_ask) = std::sync::mpsc::channel();
    f.w().pause_ask = Some((entered, resume_ask));
    f.w().route_api = false;
    f.w().verdict = Some(clean());
    thread::scope(|scope| {
        let run = scope.spawn(|| en.review_one(&f.pr()));
        wait.recv_timeout(Duration::from_secs(10)).unwrap();
        wait_for(|| f.w().asked.len() == 3);
        let before_release = f.w().asked.len();
        release.send(()).unwrap();
        run.join().unwrap();
        assert_eq!(before_release, 3);
        assert_eq!(f.w().asked.len(), 3);
        assert_eq!(f.w().posts, ["APPROVE"]);
    });
}

#[test]
fn failed_dependency_never_dispatches_its_child_or_a_summary() {
    let (f, engine, dir) = setup();
    let mut p = plan();
    p["tasks"][1]["depends_on"] = json!(["first"]);
    let mut partial = good();
    partial["unable_reason"] = json!("missing context");
    partial["approve_recommended"] = json!(false);
    let s = serve(vec![("model-a", p), ("model-a", partial)]);
    let en = configured(&f, &engine, &s);
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 2);
    let v = e(&en).verdict.unwrap();
    assert!(v.partial());
    assert!(v.unable_reason.contains("Prerequisite incomplete"));
}

#[test]
fn first_review_discards_discussion_resolutions_and_keeps_findings_in_other_files() {
    for outside in [false, true] {
        let (f, engine, dir) = setup();
        let mut block = good();
        let mut issue = finding("medium", true, 1);
        issue.path = if outside { "b.py" } else { "./a.py" }.into();
        block["findings"] = json!([issue]);
        block["approve_recommended"] = json!(false);
        block["resolved"] =
            json!([{"issue_id":"comment-45","status":"fixed","evidence":"old reply"}]);
        let mut replies = vec![("model-a", plan()), ("model-a", block), ("model-a", good())];
        let mut last = summary();
        last["refs"] = json!(["i1"]);
        replies.push(("model-a", last));
        let s = serve(replies);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.parallel_per_pr = 1;
        en.review_one(&f.pr());
        let entry = e(&en);
        assert!(!entry.coverage_blocked, "{:?}", entry.error);
        let v = entry.verdict.unwrap();
        assert!(v.resolved.is_empty() && !v.approve_recommended);
        assert_eq!(f.w().posts, ["COMMENT"]);
        assert_eq!(v.findings[0].path, if outside { "b.py" } else { "a.py" });
        assert_eq!(requests(dir.path()), 4);
    }
}

#[test]
fn fixed_and_invalid_close_one_issue_without_a_dispute_or_withdrawal() {
    let (f, engine, dir) = setup();
    let mut issue = finding("high", true, 1);
    issue.issue_id = "earlier".into();
    engine.store.with("o/r#1", |e| {
        e.approve_ids = vec![7];
        e.push_round(Round {
            sha: "older".into(),
            findings: vec![issue],
            ..Default::default()
        });
    });
    f.w().reviews = vec![(7, "APPROVED".into())];
    let resolution = |status: &str, evidence: &str| {
        let mut reply = good();
        reply["resolved"] = json!([{"issue_id":"earlier","status":status,"evidence":evidence}]);
        reply
    };
    let s = serve(vec![
        ("model-a", resolution("fixed", "The patch preserves env")),
        (
            "model-b",
            resolution("invalid", "Merge by name preserves env"),
        ),
        ("model-a", summary()),
    ]);
    let mut en = configured(&f, &engine, &s);
    one_file(&f);
    dual(&mut en);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 3);
    assert!(!generations(&s)[2].body.contains("rulings"));
    let entry = e(&en);
    assert_eq!(f.w().posts, ["APPROVE"]);
    assert!(f.w().dismissed.is_empty() && entry.open_issues("main", "").findings.is_empty());
    let v = entry.verdict.unwrap();
    assert!(!v.partial() && !v.meta.disputed);
    assert_eq!(v.resolved.len(), 1);
    let checks = v.meta.checks.join("\n");
    assert!(checks.contains("The patch preserves env") && checks.contains("Merge by name"));
}

#[test]
fn dispute_recheck_uses_both_accounts_and_only_list_votes_can_bypass_uncertainty() {
    for (outcome, quote, listed, event) in [
        ("agree", "", false, Some("COMMENT")),
        ("open", "privateAlpha", false, Some("COMMENT")),
        ("closed", "privateAlpha", false, Some("COMMENT")),
        ("uncertain", "", false, None),
        ("open", "unseen code", false, None),
        ("uncertain", "", true, Some("APPROVE")),
    ] {
        let disputed = outcome != "agree";
        let unresolved = disputed && quote != "privateAlpha";
        let (f, engine, dir) = setup();
        let mut issue = finding("medium", true, 1);
        issue.issue_id = "previous-1".into();
        engine.store.with("o/r#1", |e| {
            e.push_round(Round {
                sha: "older".into(),
                findings: vec![issue.clone()],
                ..Default::default()
            });
        });
        let mut first = good();
        issue.status = "still_open".into();
        issue.title = "Concurrent rollouts lose the lock".into();
        issue.verification = "Old pods still write".into();
        first["findings"] = json!([issue]);
        first["approve_recommended"] = json!(false);
        let mut other = good();
        if disputed {
            other["resolved"] = json!([{"issue_id":"previous-1","status":"invalid","evidence":"Writes stop before deployment"}]);
        } else {
            issue.title = "Lock split during rollout".into();
            issue.verification = "New pods use a different store".into();
            other["findings"] = json!([issue]);
            other["approve_recommended"] = json!(false);
        }
        let mut last = summary();
        last["refs"] = json!(["i1"]);
        if disputed {
            last["rulings"] = json!([{"id":"i1","outcome":outcome,"line":1,"quote":quote,
                "reason":"Checked when writes stop relative to deployment"}]);
        }
        let mut replies = vec![("model-a", first), ("model-b", other)];
        let extend = outcome == "open" && !unresolved;
        if extend {
            let mut verified = good();
            verified["summary"] = json!("Old processes keep a write handle");
            replies.push((
                "model-a",
                json!({"version":1,"action":"extend",
                "tasks":[task("trace_writes", "f1", "verify")]}),
            ));
            replies.push(("model-a", verified));
        }
        replies.push(("model-a", last));
        let s = serve(replies);
        let mut en = configured(&f, &engine, &s);
        one_file(&f);
        dual(&mut en);
        en.cfg.review.orchestration.parallel_per_pr = 1;
        if listed {
            en.cfg.approve.always = vec![AlwaysRule {
                author: "ALICE".into(),
                ..Default::default()
            }];
            en.store.with("o/r#1", |e| e.approve_ids = vec![7]);
            f.w().reviews = vec![(7, "APPROVED".into())];
            f.w().ci = "failure".into();
        }
        en.review_one(&f.pr());
        let entry = e(&en);
        assert_eq!(
            entry.coverage_blocked,
            event.is_none(),
            "{outcome} {:?}",
            entry.error
        );
        assert_eq!(entry.event.as_deref(), event, "{outcome} {:?}", entry.error);
        assert_eq!(requests(dir.path()), if extend { 5 } else { 3 });
        if extend {
            let sent = generations(&s);
            assert!(sent[3].body.contains("check trace_writes"));
            assert!(sent[4].body.contains("Old processes keep a write handle"));
        }
        assert_eq!(f.w().posts, event.into_iter().collect::<Vec<_>>());
        let open = entry.open_issues("main", "");
        assert_eq!(open.findings.len(), usize::from(outcome != "closed"));
        if unresolved {
            let mut notification = entry.clone();
            en.prepare_notification(&mut notification);
            let shown = notification.verdict.unwrap();
            assert!(shown.findings.is_empty() && shown.meta.checks.is_empty());
            assert!(!shown.summary.contains("rollouts"));
            assert_eq!(shown.summary.contains("always-approve"), listed);
        }
        let v = entry.verdict.unwrap();
        assert_eq!(v.meta.disputed, unresolved);
        if outcome == "closed" {
            assert_eq!(v.resolved[0].issue_id, "previous-1");
            assert!(v.findings.is_empty() && !v.approve_recommended);
            continue;
        }
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.findings[0].issue_id, "previous-1");
        assert!(!v.approve_recommended && v.resolved.is_empty());
        if disputed {
            let prompt = &generations(&s)[2].body;
            assert!(
                prompt.contains("Old pods still write")
                    && prompt.contains("Writes stop before deployment")
            );
            assert!(prompt.contains("privateAlpha") && prompt.contains("rulings"));
            let checks = v.meta.checks.join("\n");
            assert!(checks.contains("Old pods still write"));
            assert!(checks.contains("Writes stop before deployment"));
            assert!(!v.unable_reason.contains("Writes stop"));
            if listed {
                assert!(f.w().dismissed.is_empty());
                assert!(open.published.is_empty());
                assert!(entry.rounds.last().unwrap().unable);
                let body = f.w().bodies[0].to_string();
                assert!(
                    body.contains("always-approve")
                        && !body.contains("Concurrent rollouts")
                        && !body.contains("Old pods")
                );
            }
        } else {
            assert!(v.findings[0].verification.contains("Old pods still write"));
            assert!(v.findings[0]
                .verification
                .contains("New pods use a different store"));
        }
    }
}

#[test]
fn rejected_dispute_vote_does_not_fall_back_to_a_public_review() {
    let (f, engine, _dir) = setup();
    let mut v = bad();
    v.summary = "Local dispute details".into();
    v.meta.disputed = true;
    v.require_manual("Compare the evidence".into());
    let en = with_cfg(&engine, |c| {
        c.approve.always = vec![AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        }];
    });
    f.w().journal = true;
    f.w().verdict = Some(v);
    f.w().rejected = vec![crate::forge::Rejection::Approval];
    en.review_one(&f.pr());
    let w = f.w();
    assert_eq!(w.attempts.len(), 1);
    assert_eq!(w.attempts[0]["event"], "APPROVE");
    assert!(!w.attempts[0].to_string().contains("Local dispute details"));
    assert!(w.posts.is_empty() && w.dismissed.is_empty());
}

#[test]
fn dual_team_keeps_a_blocker_even_when_the_other_model_and_lead_disagree() {
    let (f, engine, dir) = setup();
    let mut block = good();
    block["findings"] = json!([finding("medium", true, 1)]);
    block["findings"][0]["verification"] = json!("privateAlphaFinding17");
    block["approve_recommended"] = json!(false);
    let mut last = summary();
    last["refs"] = json!(["i1"]);
    let s = serve(vec![
        ("model-a", plan()),
        ("model-a", block),
        ("model-a", good()),
        ("model-b", good()),
        ("model-a", last),
    ]);
    let mut en = configured(&f, &engine, &s);
    dual(&mut en);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 5);
    let entry = e(&en);
    assert_eq!(entry.event.as_deref(), Some("COMMENT"));
    let v = entry.verdict.unwrap();
    assert!(!v.approve_recommended && !v.partial());
    assert_eq!(v.findings.len(), 1);
    let seen = generations(&s);
    assert!(seen[3].body.contains("privateAlpha") && seen[3].body.contains("privateBeta"));
    assert!(!seen[3].body.contains("privateAlphaFinding17"));
    assert!(seen[4].body.contains("privateAlphaFinding17"));
}

fn task(id: &str, file: &str, role: &str) -> Value {
    json!({"ref":id,"member":"p1","role":role,"files":[file],"focus":format!("check {id}"),"depends_on":[]})
}
fn plan() -> Value {
    json!({"action":"plan","version":1,"tasks":[task("first","f1","module"),task("other","f2","bugs")]})
}
fn summary() -> Value {
    json!({"action":"summarize","version":1,"summary":"final explanation","refs":[]})
}

fn configured(f: &Fake, engine: &Engine, s: &fake::Fake) -> Engine {
    let ctx = f.w().context.clone().unwrap();
    std::fs::write(ctx.join("diff.patch"),"diff --git a/a.py b/a.py\n@@ -0,0 +1 @@\n+privateAlpha\ndiff --git a/b.py b/b.py\n@@ -0,0 +1 @@\n+privateBeta\n").unwrap();
    std::fs::write(ctx.join("changed-files.z"), "a.py\0b.py\0").unwrap();
    f.w().route_api = true;
    f.w().journal = true;
    with_cfg(engine, |c| {
        c.language = "en".into();
        c.review.engines = Some(vec!["api".into()]);
        c.review.api.base_url = format!("{}/v1", s.url);
        c.review.api.key = "sk-test".into();
        c.review.api.model = "model-a".into();
        c.review.orchestration.mode = ReviewMode::Multi;
        c.review.orchestration.followup = Some(Followup::Off);
    })
}

fn requests(dir: &Path) -> u32 {
    crate::db::connect(&dir.join("nod.db"))
        .unwrap()
        .query_row("SELECT requests FROM review_runs", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn planner_runs_scoped_jobs_and_extends_once_without_leaking_other_patches() {
    let (f, engine, dir) = setup();
    let extension = json!({"action":"extend","version":1,"tasks":[task("extra","f1","verify")]});
    let s = serve(vec![
        ("model-a", plan()),
        ("model-a", good()),
        ("model-a", good()),
        ("model-a", extension),
        ("model-a", good()),
        ("model-a", summary()),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.max_requests = 6;
    en.review_one(&f.pr());
    let entry = e(&en);
    let seen = generations(&s);
    assert_eq!(seen.len(), 6, "{} {:?}", entry.status, entry.reasons);
    assert_eq!(requests(dir.path()), 6);
    for i in [0, 3, 5] {
        assert!(!seen[i].body.contains("privateAlpha") && !seen[i].body.contains("privateBeta"));
    }
    for marker in ["privateAlpha", "privateBeta"] {
        assert_eq!(
            seen[1..3]
                .iter()
                .filter(|r| r.body.contains(marker))
                .count(),
            1
        );
    }
    assert_ne!(
        seen[1].body.contains("privateAlpha"),
        seen[1].body.contains("privateBeta")
    );
    assert!(seen[4].body.contains("privateAlpha") && !seen[4].body.contains("privateBeta"));
    assert!(seen[4].body.contains("check extra"));
    assert_eq!(entry.event.as_deref(), Some("APPROVE"));
    let v = entry.verdict.unwrap();
    assert_eq!(v.summary, "final explanation");
    assert_eq!(v.meta.input_tokens, Some(60));
    assert_eq!(v.meta.output_tokens, Some(30));
    assert!(v.meta.checks.iter().any(|x| x.contains("1 extensions")));
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let counts: (u32, u32) = db
        .query_row(
            "SELECT count(*),sum(requests) FROM review_tasks WHERE state='succeeded'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (7, 6));
    let paths: u32 = db
        .query_row(
            "SELECT count(distinct task_id) FROM review_evidence",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(paths, 3);
}

#[test]
fn challenge_test_failures_in_the_existing_summary_without_silencing_findings() {
    for (supported, quote, post) in [
        (false, "", false),
        (true, "", false),
        (true, ":", false),
        (true, "invented source line", false),
        (true, "compute() returns 2, but the test expects 3", true),
    ] {
        let (f, engine, dir) = setup();
        let mut issue = finding("medium", true, 1);
        issue.title = "Test will fail".into();
        issue.verification = if supported {
            "a.py:1 compute() returns 2, but the test expects 3".into()
        } else {
            "package-lock.json pins jsdom. The getter must be missing.".into()
        };
        let mut block = good();
        block["findings"] = json!([issue]);
        block["approve_recommended"] = json!(false);
        let mut last = summary();
        last["refs"] = json!(["i1"]);
        if !supported || !quote.is_empty() {
            last["counterchecks"] = json!([{"id":"i1","supported":supported,"quote":quote,
                "reason":if supported {"The function is constant"} else {"Check property inheritance"}}]);
        }
        let s = serve(vec![
            ("model-a", plan()),
            ("model-a", block),
            ("model-a", good()),
            ("model-a", last),
        ]);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.parallel_per_pr = 1;
        en.review_one(&f.pr());
        assert_eq!(requests(dir.path()), 4);
        assert!(generations(&s)[3].body.contains("counterchecks"));
        let entry = e(&en);
        assert_eq!(
            entry.event.as_deref(),
            post.then_some("COMMENT"),
            "{:?}",
            entry.error
        );
        let v = entry.verdict.unwrap();
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.partial(), !post);
        assert!(!v.approve_recommended);
    }
}

#[test]
fn discussion_reuses_only_the_validated_plan_and_counts_it_once() {
    let (f, engine, dir) = setup();
    let mut block = good();
    block["findings"] = json!([finding("medium", true, 1)]);
    block["approve_recommended"] = json!(false);
    let mut last = summary();
    last["refs"] = json!(["i1"]);
    let s = serve(vec![
        ("model-a", plan()),
        ("model-a", block.clone()),
        ("model-a", good()),
        ("model-a", last.clone()),
        ("model-a", block),
        ("model-a", last),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.cfg.review.max_requests = 6;
    f.w().discussions = vec!["before-thread".into(), "after-thread".into()];
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.event.as_deref(), Some("COMMENT"), "{:?}", entry.error);
    let v = entry.verdict.unwrap();
    assert!(!v.partial());
    assert_eq!(v.meta.input_tokens, Some(60));
    assert!(v.meta.checks.iter().any(|x| x.contains("Reused")));
    // The clean partition is not reviewed again.
    assert_eq!(requests(dir.path()), 6);
    let seen = generations(&s);
    assert_eq!(seen.len(), 6);
    assert!(seen[4].body.contains("after-thread") && !seen[4].body.contains("before-thread"));
    assert!(seen[4].body.contains("check first"));
    assert_eq!(f.w().posts, ["COMMENT"]);
}

#[test]
fn preferred_roles_use_enabled_pool_models_without_replacing_the_draw() {
    let (f, engine, _dir) = setup();
    let s = serve(vec![
        ("model-b", plan()),
        ("model-b", good()),
        ("model-a", good()),
        ("model-b", summary()),
    ]);
    let mut en = configured(&f, &engine, &s);
    dual(&mut en);
    en.cfg.review.orchestration.followup = Some(Followup::Off);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    for (role, model) in [
        ("lead", "model-b"),
        ("module", "model-b"),
        ("bugs", "model-a"),
    ] {
        en.cfg.review.orchestration.preferred_models.insert(
            role.into(),
            crate::config::Pick {
                engine: "api".into(),
                model: model.into(),
            },
        );
    }
    en.review_one(&f.pr());
    let models: Vec<_> = generations(&s)
        .iter()
        .map(|r| serde_json::from_str::<Value>(&r.body).unwrap()["model"].clone())
        .collect();
    assert_eq!(models, ["model-b", "model-b", "model-a", "model-b"]);
    assert_eq!(f.w().posts, ["APPROVE"]);
}

#[test]
fn protocol_rejection_skips_sibling_models_and_never_redirects_or_exposes_response() {
    let (f, engine, dir) = setup();
    let bad = fake::serve(vec![(
        "POST /v1/chat/completions",
        400,
        "restricted to native AGY harness protocols (/v1beta) private-upstream-body".into(),
    )]);
    let good_api = serve(vec![
        ("other", plan()),
        ("other", good()),
        ("other", good()),
        ("other", summary()),
    ]);
    let mut en = configured(&f, &engine, &bad);
    en.cfg.engine_first = "api".into();
    en.cfg.review.pool.insert(
        "api".into(),
        ["gemini-pro", "gemini-fast"]
            .map(|model| PoolModel {
                model: model.into(),
                weight: 1,
            })
            .to_vec(),
    );
    en.cfg.review.apis.push(crate::config::ApiEngine {
        id: "other".into(),
        model: "other".into(),
        base_url: format!("{}/v1", good_api.url),
        ..en.cfg.review.api.clone()
    });
    en.cfg
        .review
        .engines
        .as_mut()
        .unwrap()
        .push("api:other".into());
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.event.as_deref(), Some("APPROVE"), "{:?}", entry.error);
    let meta = entry.verdict.unwrap().meta;
    assert_eq!(meta.native_gemini_required, ["api"]);
    let checks = meta.checks.join(" ");
    assert!(checks.contains("Google GenAI") && !checks.contains("private-upstream-body"));
    assert_eq!(generations(&bad).len(), 1);
    assert_eq!(requests(dir.path()), 5);
}

#[test]
fn invalid_plan_retries_once_then_preserves_findings_and_stops_always_approval() {
    let (f, engine, dir) = setup();
    let mut invalid = plan();
    invalid["tasks"][0]["files"] = json!(["f100"]);
    let mut verdict = good();
    verdict["findings"] = json!([finding("high", true, 1)]);
    verdict["approve_recommended"] = json!(false);
    let s = serve(vec![
        ("model-a", invalid.clone()),
        ("model-a", invalid),
        ("model-a", verdict),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.approve.always = vec![AlwaysRule {
        author: "alice".into(),
        ..Default::default()
    }];
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 3);
    let entry = e(&en);
    assert_ne!(entry.event.as_deref(), Some("APPROVE"));
    let v = entry.verdict.unwrap();
    assert!(v.partial());
    assert_eq!(v.findings.len(), 1);
    assert!(v.unable_reason.contains("Lead unavailable"));
    assert!(v.unable_reason.contains("planning") && v.unable_reason.contains("model-a"));
    assert!(!v.summary.contains("host_bugs"));
    assert!(f.w().posts.is_empty());
    assert_eq!(v.meta.input_tokens, Some(30));
}

#[test]
fn budget_is_shared_even_when_both_jobs_are_ready() {
    let (f, engine, dir) = setup();
    let s = serve(vec![("model-a", plan()), ("model-a", good())]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.max_requests = 2;
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 2);
    assert_eq!(generations(&s).len(), 2);
    assert_ne!(e(&en).event.as_deref(), Some("APPROVE"));
    let v = e(&en).verdict.unwrap();
    assert!(
        v.partial() && v.unable_reason.contains("No more model requests"),
        "{v:?}"
    );
}

#[test]
fn delayed_gateway_retry_is_charged_to_the_original_child_and_shared_limit() {
    let route = "POST /v1/chat/completions";
    for cap in [4, 6] {
        let (f, engine, dir) = setup();
        let completion = |v: Value| {
            json!({"model":"model-a","choices":[{"message":{"role":"assistant","content":v.to_string()}}]}).to_string()
        };
        let first = json!({"model":"model-a","choices":[{"message":{"role":"assistant","content":null,
            "tool_calls":[{"id":"c1","type":"function","function":{"name":"search","arguments":"{\"pattern\":\"text\"}"}}]}}]});
        let s = fake::serve(vec![
            (route, 200, first.to_string()),
            (route, 502, "gateway".into()),
            (route, 502, "gateway".into()),
            (route, 502, "gateway".into()),
            (route, 200, completion(good())),
            (route, 200, completion(summary())),
        ]);
        let mut en = configured(&f, &engine, &s);
        one_file(&f);
        en.cfg.review.max_requests = cap;
        en.review_one(&f.pr());
        assert_eq!(requests(dir.path()), cap);
        assert_eq!(generations(&s).len(), cap as usize);
        if cap == 4 {
            assert!(e(&en).coverage_blocked && f.w().posts.is_empty());
        } else {
            assert_eq!(f.w().posts, ["APPROVE"]);
            let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
            let counts: (u32, u32) = db
                .query_row(
                    "SELECT count(*),sum(requests) FROM review_tasks WHERE task_id='base/bugs_0'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(counts, (1, 5));
        }
    }
}

#[test]
fn dual_failure_shows_the_protocol_error_without_disclosing_the_response_or_blending_causes() {
    let (f, engine, dir) = setup();
    let s = fake::serve(vec![
        ("POST /v1/chat/completions", 200, json!({"model":"model-a","choices":[{"message":{"role":"assistant","content":good().to_string()}}]}).to_string()),
        ("POST /v1/chat/completions", 400, "restricted to native AGY harness protocols (/v1beta) PRIVATE_RESPONSE".into()),
    ]);
    let mut en = configured(&f, &engine, &s);
    dual(&mut en);
    en.cfg.review.orchestration.mode = ReviewMode::Single;
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 2);
    let entry = e(&en);
    assert!(entry.coverage_blocked && f.w().posts.is_empty());
    let reason = entry.error.unwrap();
    assert!(
        reason.contains("Second full review") && reason.contains("model-b"),
        "{reason}"
    );
    assert!(reason.contains("HTTP 400") && reason.contains("Google GenAI"));
    assert!(!reason.contains("PRIVATE_RESPONSE") && !reason.contains("model ID"));
}

fn one_file(f: &Fake) {
    let ctx = f.w().context.clone().unwrap();
    std::fs::write(
        ctx.join("diff.patch"),
        "diff --git a/a.py b/a.py\n@@ -0,0 +1 @@\n+privateAlpha\n",
    )
    .unwrap();
    std::fs::write(ctx.join("changed-files.z"), "a.py\0").unwrap();
}

#[test]
fn one_file_skips_partition_request_but_keeps_both_lanes_and_final_lead() {
    let (f, engine, dir) = setup();
    let s = serve(vec![
        ("model-a", good()),
        ("model-b", good()),
        ("model-a", summary()),
    ]);
    let mut en = configured(&f, &engine, &s);
    one_file(&f);
    dual(&mut en);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.cfg.review.max_requests = 3;
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 3);
    let sent = generations(&s);
    assert!(sent[..2].iter().all(|r| r.body.contains("privateAlpha")));
    assert!(sent[2].body.contains("summarize") && !sent[2].body.contains("privateAlpha"));
    assert_eq!(e(&en).event.as_deref(), Some("APPROVE"));
}

#[test]
fn discussion_does_not_repeat_a_team_with_a_required_gap() {
    let (f, engine, dir) = setup();
    let mut block = good();
    block["findings"] = json!([finding("medium", true, 1)]);
    block["approve_recommended"] = json!(false);
    let mut partial = good();
    partial["unable_reason"] = json!("missing context");
    partial["approve_recommended"] = json!(false);
    let s = serve(vec![
        ("model-a", plan()),
        ("model-a", block),
        ("model-a", partial),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    f.w().discussions = vec!["before".into(), "after".into()];
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(requests(dir.path()), 3);
    assert_eq!(entry.verdict.unwrap().findings.len(), 1);
    assert!(entry.coverage_blocked && f.w().posts.is_empty());
}

#[test]
fn smart_small_diff_reuses_one_ordinary_review() {
    let (f, engine, dir) = setup();
    let s = serve(vec![("model-a", good())]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.mode = ReviewMode::Smart;
    en.review_one(&f.pr());
    assert_eq!(requests(dir.path()), 1);
    assert_eq!(e(&en).event.as_deref(), Some("APPROVE"));
    assert!(e(&en)
        .verdict
        .unwrap()
        .meta
        .checks
        .iter()
        .any(|s| s.contains("Smart → single")));
}

fn dual(en: &mut Engine) {
    en.cfg.review.orchestration.followup = Some(Followup::DualFull);
    en.cfg.review.pool.insert(
        "api".into(),
        ["model-a", "model-b"]
            .map(|model| PoolModel {
                model: model.into(),
                weight: 1,
            })
            .to_vec(),
    );
    en.cfg.engine_first = "api".into();
    en.cfg.model_first = "model-a".into();
}

#[test]
fn dual_single_runs_two_full_reviews_and_checks_actual_model_aliases() {
    for (actual, ok) in [
        ("model-b", true),
        ("model-a-2026-01-02", false),
        ("", false),
    ] {
        let (f, engine, dir) = setup();
        let s = serve(vec![("model-a", good()), (actual, good())]);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.mode = ReviewMode::Single;
        dual(&mut en);
        en.review_one(&f.pr());
        assert_eq!(requests(dir.path()), 2);
        let entry = e(&en);
        assert_eq!(
            entry.event.as_deref() == Some("APPROVE"),
            ok,
            "{actual} {:?}",
            entry.reasons
        );
        let seen = generations(&s);
        for (i, m) in ["model-a", "model-b"].iter().enumerate() {
            assert!(seen[i].body.contains("privateAlpha") && seen[i].body.contains("privateBeta"));
            assert_eq!(
                serde_json::from_str::<Value>(&seen[i].body).unwrap()["model"],
                *m
            );
        }
    }
}

#[test]
fn dual_with_one_model_reviews_once_and_never_publishes() {
    for (mode, replies) in [
        (ReviewMode::Single, vec![good()]),
        (ReviewMode::Multi, vec![plan(), good(), good(), summary()]),
    ] {
        let (f, engine, _dir) = setup();
        let want = replies.len();
        let s = serve(replies.into_iter().map(|v| ("model-a", v)).collect());
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.mode = mode;
        en.cfg.review.orchestration.followup = Some(Followup::DualFull);
        en.review_one(&f.pr());
        assert_eq!(generations(&s).len(), want);
        assert!(f.w().posts.is_empty());
        let entry = e(&en);
        assert_eq!(entry.status, "failed");
        assert!(entry.coverage_blocked);
        assert!(entry.error.unwrap().contains("needs a second model"));
        assert!(!entry.verdict.unwrap().summary.is_empty());
    }
}

const CHAT: &str = "POST /v1/chat/completions";

fn reply(model: &str, v: Value) -> (&'static str, u16, String) {
    let body = json!({"model":model,"choices":[{"message":{"role":"assistant","content":v.to_string()}}],
        "usage":{"prompt_tokens":10,"completion_tokens":5}});
    (CHAT, 200, body.to_string())
}

fn down() -> (&'static str, u16, String) {
    (CHAT, 503, "down".into())
}

/// Two full reviews on separate services, with a third service to fall back on.
fn three_services(f: &Fake, engine: &Engine, s: [&fake::Fake; 3]) -> Engine {
    let mut en = configured(f, engine, s[0]);
    one_file(f);
    en.cfg.review.orchestration.followup = Some(Followup::DualFull);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    for (id, server) in [("b", s[1]), ("c", s[2])] {
        en.cfg.review.apis.push(crate::config::ApiEngine {
            id: id.into(),
            model: format!("model-{id}"),
            base_url: format!("{}/v1", server.url),
            ..en.cfg.review.api.clone()
        });
    }
    en.cfg.review.engines = Some(vec!["api".into(), "api:b".into(), "api:c".into()]);
    // Always draw a, b, c. The run ID seeds the draw.
    en.cfg.engine_first = "api".into();
    en.cfg.model_first = "model-a".into();
    for (engine, model, weight) in [("api:b", "model-b", u32::MAX / 2), ("api:c", "model-c", 1)] {
        let model = model.into();
        let pool = vec![PoolModel { model, weight }];
        en.cfg.review.pool.insert(engine.into(), pool);
    }
    en
}

#[test]
fn an_outage_moves_one_lane_to_another_model_and_a_pause_keeps_its_findings() {
    for lead_down in [false, true] {
        let (f, engine, dir) = setup();
        let mut block = good();
        block["findings"] = json!([finding("medium", true, 1)]);
        block["approve_recommended"] = json!(false);
        let mut last = summary();
        last["refs"] = json!(["i1"]);
        let mut first = vec![reply("model-a", good())];
        if lead_down {
            first.push(down());
        }
        first.push(reply("model-a", last));
        let a = fake::serve(first);
        let b = fake::serve(vec![down()]);
        let c = fake::serve(vec![reply("model-c", block), down()]);
        let en = three_services(&f, &engine, [&a, &b, &c]);
        en.review_one(&f.pr());
        if lead_down {
            let entry = e(&en);
            assert_eq!(entry.status, "retry", "{:?}", entry.error);
            assert_eq!(entry.attempts, 0);
            assert!(entry.coverage_blocked && entry.waiting() && f.w().posts.is_empty());
            let asked = generations(&b).len();
            en.review_one(&f.pr());
            assert_eq!(generations(&b).len(), asked, "stays on the working model");
        }
        let entry = e(&en);
        assert_eq!(f.w().posts, ["COMMENT"], "{:?}", entry.error);
        let v = entry.verdict.unwrap();
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.meta.actual_models, ["model-a", "model-c"]);
        assert_eq!(generations(&a).len(), if lead_down { 3 } else { 2 });
        assert!(requests(dir.path()) > 0);
    }
}

#[test]
fn a_lane_with_findings_waits_instead_of_moving_to_a_model_that_may_miss_them() {
    let (f, engine, _dir) = setup();
    let mut block = good();
    block["findings"] = json!([finding("high", true, 1)]);
    block["approve_recommended"] = json!(false);
    let a = fake::serve(vec![
        reply("model-a", plan()),
        reply("model-a", block),
        down(),
    ]);
    let b = fake::serve(vec![reply("model-b", good())]);
    let c = fake::serve(vec![reply("model-c", good())]);
    let en = three_services(&f, &engine, [&a, &b, &c]);
    let ctx = f.w().context.clone().unwrap();
    std::fs::write(ctx.join("diff.patch"),"diff --git a/a.py b/a.py\n@@ -0,0 +1 @@\n+privateAlpha\ndiff --git a/b.py b/b.py\n@@ -0,0 +1 @@\n+privateBeta\n").unwrap();
    std::fs::write(ctx.join("changed-files.z"), "a.py\0b.py\0").unwrap();
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "retry", "{:?}", e(&en).error);
    assert!(generations(&c).is_empty() && f.w().posts.is_empty());
}

#[test]
fn an_outage_without_another_model_resumes_only_the_unfinished_task() {
    let (f, engine, dir) = setup();
    let mut replies = vec![reply("model-a", plan()), reply("model-a", good())];
    replies.extend(vec![down(); 4]);
    replies.extend([reply("model-a", good()), reply("model-a", summary())]);
    let s = fake::serve(replies);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.cfg.review.max_attempts = 1;
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.status, "retry", "{:?}", entry.error);
    assert_eq!(entry.attempts, 0);
    assert!(entry.waiting() && f.w().posts.is_empty());
    let run = entry.run_id;
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, ["APPROVE"], "{:?}", e(&en).error);
    assert_eq!(e(&en).run_id, run);
    assert_eq!(requests(dir.path()), 8);
}

#[test]
fn a_split_review_keeps_what_each_check_covered_and_which_one_found_an_issue() {
    let (f, engine, dir) = setup();
    let mut plan = plan();
    plan["tasks"][0]["title"] = json!("Order import");
    let mut found = good();
    found["summary"] = json!("one problem");
    found["findings"] = json!([finding("medium", true, 1)]);
    found["findings"][0]["found_by"] = json!(["made_up"]);
    found["approve_recommended"] = json!(false);
    let mut last = summary();
    last["refs"] = json!(["i1"]);
    let s = serve(vec![
        ("model-a", plan),
        ("model-a", found),
        ("model-a", good()),
        ("model-a", last),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(f.w().posts, ["COMMENT"], "{:?}", entry.error);
    // Kept with the round, so history can show it after the next review.
    assert_eq!(entry.rounds[0].findings[0].found_by, ["module_0"]);
    let notes: Vec<(String, String, String)> = crate::db::connect(&dir.path().join("nod.db"))
        .unwrap()
        .prepare("SELECT task_id,note,result FROM review_notes ORDER BY task_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[1].0, "base/module_0");
    let note: crate::review::TaskNote = serde_json::from_str(&notes[1].1).unwrap();
    assert_eq!((note.title.as_str(), note.count), ("Order import", 1));
    assert_eq!(note.files, ["a.py"]);
    assert!(!note.focus.is_empty());
    assert_eq!(notes[1].2, "one problem");
}

#[test]
fn a_rate_limit_is_waited_out_without_moving_a_lane_or_pausing() {
    let limited = || {
        (
            "POST /v1/chat/completions",
            429,
            r#"{"error":{"message":"API key rate limit exceeded; retry after 50ms"}}"#.to_string(),
        )
    };
    let (f, engine, _dir) = setup();
    let a = fake::serve(vec![
        reply("model-a", good()),
        limited(),
        reply("model-a", summary()),
    ]);
    let b = fake::serve(vec![limited(), limited(), reply("model-b", good())]);
    let c = fake::serve(vec![reply("model-c", good())]);
    let en = three_services(&f, &engine, [&a, &b, &c]);
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(f.w().posts, ["APPROVE"], "{:?}", entry.error);
    assert_eq!(
        entry.verdict.unwrap().meta.actual_models,
        ["model-a", "model-b"]
    );
    assert!(generations(&c).is_empty());
}

#[test]
fn an_outage_near_the_deadline_is_held_and_never_approved() {
    let (f, engine, _dir) = setup();
    let s = fake::serve(vec![
        reply("model-a", plan()),
        reply("model-a", good()),
        down(),
    ]);
    let mut en = configured(&f, &engine, &s);
    en.cfg.review.orchestration.parallel_per_pr = 1;
    en.cfg.review.timeout_min = 1.5;
    en.cfg.approve.always = vec![AlwaysRule {
        author: "alice".into(),
        ..Default::default()
    }];
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.status, "failed");
    assert!(entry.coverage_blocked && f.w().posts.is_empty());
}

#[test]
fn one_contradictory_answer_is_asked_again_once() {
    for fixed in [true, false] {
        let (f, engine, dir) = setup();
        let mut twice = good();
        twice["findings"] = json!([finding("medium", true, 1), finding("medium", true, 1)]);
        twice["approve_recommended"] = json!(false);
        let mut replies = vec![("model-a", plan()), ("model-a", twice.clone())];
        replies.push(("model-a", if fixed { good() } else { twice }));
        replies.extend([("model-a", good()), ("model-a", summary())]);
        let s = serve(replies);
        let mut en = configured(&f, &engine, &s);
        en.cfg.review.orchestration.parallel_per_pr = 1;
        en.review_one(&f.pr());
        assert_eq!(f.w().posts.len(), usize::from(fixed), "{:?}", e(&en).error);
        assert_eq!(e(&en).coverage_blocked, !fixed);
        assert_eq!(requests(dir.path()), if fixed { 5 } else { 4 });
    }
}
