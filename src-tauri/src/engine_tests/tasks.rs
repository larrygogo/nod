//! Restart and budget tests using the real PR store, task journal and delivery path.
use super::*;
use rusqlite::params;

fn configured(en: &Engine, max_requests: u32) -> Engine {
    with_cfg(en, |cfg| {
        cfg.review.max_requests = max_requests;
        cfg.approve.always = vec![AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        }];
    })
}

pub(super) fn resume(en: &Engine, f: &Fake, dir: &Path) -> Arc<Daemon> {
    let path = dir.join("nod.db");
    let mut next = with_cfg(en, |cfg| {
        // A restart with looser settings must not replenish a budget.
        cfg.review.timeout_min += 60.;
        cfg.review.max_requests = 100;
        cfg.review.max_attempts += 1;
    });
    next.store = Arc::new(Store::open(Some(path.clone()), "github").unwrap());
    let d = Daemon::with_db("github", next, path);
    d.requeue_unfinished();
    assert_eq!(e(&d.engine).status, "queued");
    d.work_one(&f.pr());
    d
}

fn states(db: &rusqlite::Connection) -> Vec<String> {
    db.prepare("SELECT state FROM review_tasks ORDER BY rowid")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn budget(db: &rusqlite::Connection) -> (i64, f64, u32, u32, String) {
    db.query_row(
        "SELECT generation,deadline,requests,request_limit,state FROM review_runs",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .unwrap()
}

fn stop_before_commit(f: &Fake, en: &Engine, dir: &Path) -> rusqlite::Connection {
    let db = crate::db::connect(&dir.join("nod.db")).unwrap();
    f.w().journal = true;
    f.w().discussions = vec!["private discussion".into()];
    f.w().verdict = Some(clean());
    db.execute_batch(
        "CREATE TRIGGER interrupt_commit BEFORE UPDATE ON prs
         WHEN json_extract(NEW.entry,'$.status')='reviewed'
         BEGIN SELECT RAISE(ABORT,'simulated crash'); END;",
    )
    .unwrap();
    en.review_one(&f.pr());
    db.execute_batch("DROP TRIGGER interrupt_commit").unwrap();
    assert_eq!(e(en).status, "reviewing");
    assert!(f.w().posts.is_empty());
    assert_eq!(states(&db), ["succeeded"]);
    db
}

#[test]
fn checkpoint_after_model_reply_survives_restart_with_no_budget_left() {
    let (f, engine, dir) = setup();
    let en = configured(&engine, 1);
    let db = stop_before_commit(&f, &en, dir.path());
    let first = e(&en);
    let (_, deadline, ..) = budget(&db);
    let (manifest, hash, cached): (String, String, bool) = db
        .query_row(
            "SELECT manifest,input_hash,result IS NOT NULL FROM review_tasks
         JOIN review_runs ON id=run_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(manifest.contains("a.py") && !manifest.contains("+x"));
    assert_eq!(hash.len(), 64);
    assert!(!hash.contains("private"));
    assert!(cached);
    let d = resume(&en, &f, dir.path());
    let last = e(&d.engine);
    assert_eq!(last.run_id, first.run_id);
    assert_eq!(last.status, "posted");
    assert_eq!(f.w().asked, ["private discussion"]);
    assert_eq!(f.w().posts, ["APPROVE"]);
    assert_eq!(states(&db), ["succeeded"]);
    assert_eq!(budget(&db), (2, deadline, 1, 1, "completed".into()));
    let cached: i64 = db
        .query_row("SELECT count(result) FROM review_tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cached, 0);
}

#[test]
fn resume_ignores_presentation_and_scheduling_but_not_evidence_policy() {
    for changed in [false, true] {
        let (f, engine, dir) = setup();
        let mut en = configured(&engine, 1);
        let db = stop_before_commit(&f, &en, dir.path());
        let c = &mut en.cfg.review;
        c.debug = !c.debug;
        c.concurrency += 1;
        c.orchestration.parallel_total += 1;
        c.orchestration.parallel_per_pr += 1;
        c.footer = "new footer".into();
        c.ci_wait_max_min += 5.;
        c.api.name = "different label".into();
        if changed {
            c.orchestration.callers = crate::config::Callers::Required;
        }
        let first = e(&en).run_id;
        let d = resume(&en, &f, dir.path());
        // Nothing saved under the old policy may be published.
        assert_eq!(f.w().posts.is_empty(), changed);
        assert_eq!(e(&d.engine).run_id != first, changed);
        assert_eq!(budget(&db).2, 1);
        assert_eq!(f.w().asked.len(), 1);
    }
}

#[test]
fn a_dry_run_cannot_turn_into_a_live_review_on_restart() {
    let (f, engine, dir) = setup();
    let mut en = configured(&engine, 2);
    en.cfg.dry_run = true;
    en.cfg.review.progress_comment = true;
    let db = stop_before_commit(&f, &en, dir.path());
    en.cfg.dry_run = false;
    let d = resume(&en, &f, dir.path());
    assert_eq!(e(&d.engine).run_id, e(&en).run_id);
    assert_eq!(e(&d.engine).status, "failed");
    assert!(e(&d.engine).coverage_blocked);
    assert_eq!(budget(&db).4, "failed");
    assert_eq!(f.w().asked.len(), 1);
    assert!(f.w().posts.is_empty());
    assert!(f.w().progress.is_empty());
}

#[test]
fn corrupted_checkpoint_is_held_without_reusing_or_resending_it() {
    let (f, engine, dir) = setup();
    let en = configured(&engine, 2);
    let db = stop_before_commit(&f, &en, dir.path());
    db.execute(
        "UPDATE review_tasks SET result=json_set(result,'$.sha256','wrong')",
        [],
    )
    .unwrap();
    let d = resume(&en, &f, dir.path());
    assert!(e(&d.engine).coverage_blocked);
    assert_eq!(e(&d.engine).status, "failed");
    assert_eq!(f.w().asked.len(), 1);
    assert!(f.w().posts.is_empty());
}

#[test]
fn changed_patch_or_identity_invalidates_checkpoint_even_for_trusted_author() {
    for identity in [false, true] {
        let (f, engine, dir) = setup();
        let mut en = configured(&engine, 2);
        let db = stop_before_commit(&f, &en, dir.path());
        if identity {
            en.me = "different account".into();
        } else {
            std::fs::write(
                dir.path().join("review-context/diff.patch"),
                "diff --git a/a.py b/a.py\n@@ -0,0 +1 @@\n+y\n",
            )
            .unwrap();
        }
        let old = e(&en).run_id;
        let d = resume(&en, &f, dir.path());
        // The old result is gone. A new run starts without a click.
        assert!(!["failed", "posted"].contains(&e(&d.engine).status.as_str()));
        assert_eq!(e(&d.engine).error, None);
        assert_eq!(budget(&db).4, "cancelled");
        assert_eq!(f.w().asked.len(), 1);
        assert!(f.w().posts.is_empty());
        d.engine.review_one(&f.pr());
        assert_eq!(e(&d.engine).status, "posted");
        assert_ne!(e(&d.engine).run_id, old);
        assert_eq!(f.w().asked.len(), 2);
    }
}

#[test]
fn a_pr_that_keeps_changing_is_held_after_three_new_starts() {
    let (f, engine, dir) = setup();
    let en = configured(&engine, 9);
    let db = stop_before_commit(&f, &en, dir.path());
    let run = e(&en).run_id;
    for i in 0..3 {
        db.execute(
            "INSERT INTO review_runs(id,account,key,head,branch,dry_run,generation,state,started,
             deadline,attempt_limit,request_limit)
             SELECT ?1,account,key,head,branch,dry_run,1,'cancelled',started,deadline,1,0
             FROM review_runs WHERE id=?2",
            params![format!("old{i}"), run],
        )
        .unwrap();
    }
    std::fs::write(
        dir.path().join("review-context/diff.patch"),
        "diff --git a/a.py b/a.py\n@@ -0,0 +1 @@\n+y\n",
    )
    .unwrap();
    let d = resume(&en, &f, dir.path());
    assert_eq!(e(&d.engine).status, "failed");
    assert!(e(&d.engine).coverage_blocked && f.w().posts.is_empty());
}

#[test]
fn interrupted_requests_stay_charged_and_old_worker_cannot_publish() {
    for (limit, attempts, allowed) in [(2, 2, true), (1, 2, false), (2, 1, false)] {
        let (f, engine, dir) = setup();
        let mut en = configured(&engine, limit);
        en.cfg.review.max_attempts = attempts;
        let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
        let (entered, wait) = std::sync::mpsc::channel();
        let (release, resume_ask) = std::sync::mpsc::channel();
        f.w().pause_ask = Some((entered, resume_ask));
        f.w().journal = true;
        thread::scope(|s| {
            let first = s.spawn(|| en.review_one(&f.pr()));
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            let (_, deadline, ..) = budget(&db);
            assert_eq!(states(&db), ["running"]);
            let d = resume(&en, &f, dir.path());
            assert_eq!(e(&d.engine).run_id, e(&en).run_id);
            release.send(()).unwrap();
            first.join().unwrap();
            if allowed {
                assert_eq!(e(&d.engine).status, "posted");
                assert_eq!(states(&db), ["interrupted", "succeeded"]);
                assert_eq!(budget(&db), (2, deadline, 2, limit, "completed".into()));
                assert_eq!(f.w().asked.len(), 2);
                assert_eq!(f.w().posts, ["APPROVE"]);
            } else {
                assert_eq!(e(&d.engine).status, "failed");
                assert!(e(&d.engine).coverage_blocked);
                assert_eq!(states(&db), ["interrupted"]);
                assert_eq!(budget(&db), (2, deadline, 1, limit, "failed".into()));
                assert_eq!(f.w().asked.len(), 1);
                assert!(f.w().posts.is_empty());
            }
        });
    }
}

#[test]
fn retry_resumes_only_the_changed_discussion_task() {
    let (f, engine, dir) = setup();
    let en = configured(&engine, 3);
    let mut verdict = bad();
    verdict.meta.input_tokens = Some(123);
    verdict.meta.output_tokens = Some(40);
    verdict.meta.cached_tokens = Some(10);
    verdict.meta.cost_usd = Some(0.25);
    f.w().verdict = Some(verdict);
    f.w().discussions = vec!["before".into(), "after".into()];
    f.w().fail_call = Some(2);
    en.review_one(&f.pr());
    let retry = e(&en);
    assert_eq!(retry.status, "retry");
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let (_, deadline, ..) = budget(&db);
    en.review_one(&f.pr());
    assert_eq!(e(&en).run_id, retry.run_id);
    assert_eq!(f.w().asked, ["before", "after", "after"]);
    let meta = e(&en).verdict.unwrap().meta;
    assert_eq!(meta.input_tokens, Some(246));
    assert_eq!(meta.output_tokens, Some(80));
    assert_eq!(meta.cached_tokens, Some(20));
    assert_eq!(meta.cost_usd, Some(0.5));
    assert!(
        meta.partial_usage,
        "the failed call had unknown consumption"
    );
    assert_eq!(states(&db), ["succeeded", "failed", "succeeded"]);
    assert_eq!(budget(&db), (2, deadline, 3, 3, "completed".into()));
    assert_eq!(f.w().posts, ["APPROVE"]);
}

#[test]
fn discussion_refresh_cannot_spend_beyond_limit_or_publish_older_verdict() {
    let (f, engine, _dir) = setup();
    let en = configured(&engine, 1);
    f.w().discussions = vec!["before".into(), "after".into()];
    en.review_one(&f.pr());
    assert_eq!(f.w().asked, ["before"]);
    assert_eq!(e(&en).status, "failed");
    assert!(e(&en).coverage_blocked);
    let retained = e(&en).verdict.unwrap();
    assert!(retained.partial() && !retained.approve_recommended);
    assert!(!retained.findings.is_empty() && retained.resolved.is_empty());
    assert!(f.w().posts.is_empty());
}

#[test]
fn expired_quota_wait_holds_until_manual_rereview() {
    let (f, engine, dir) = setup();
    let en = configured(&engine, 2);
    f.w().fail_call = Some(1);
    f.w().fail_msg = "Claude AI usage limit reached|9999999999".into();
    en.review_one(&f.pr());
    let retry = e(&en);
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    assert_eq!(states(&db), ["waiting"]);
    assert_eq!(retry.status, "retry");
    assert!(retry.retry_at <= budget(&db).1);
    db.execute("UPDATE review_runs SET deadline=0", []).unwrap();
    en.review_one(&f.pr());
    assert_eq!(f.w().since.len(), 1);
    assert_eq!(e(&en).status, "failed");
    assert!(e(&en).coverage_blocked);
    assert!(f.w().posts.is_empty());
    en.store.with("o/r#1", Entry::reset_for_rereview);
    en.review_one(&f.pr());
    assert_ne!(e(&en).run_id, retry.run_id);
    assert_eq!(f.w().posts, ["APPROVE"]);
}

#[test]
fn last_failed_request_never_falls_through_to_outage_approval() {
    let (f, engine, _dir) = setup();
    let mut en = configured(&engine, 1);
    en.cfg.review.max_attempts = 1;
    f.w().claude_fail = true;
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "failed");
    assert!(e(&en).coverage_blocked);
    assert!(f.w().posts.is_empty());
}

#[test]
fn only_acknowledged_api_input_leaves_a_range_receipt() {
    let (f, engine, dir) = setup();
    let mut en = configured(&engine, 3);
    let tool = json!({
        "model":"deepseek-chat",
        "choices":[{"message":{"role":"assistant","content":null,
            "tool_calls":[{"id":"call1","type":"function","function":{
                "name":"get_diff","arguments":json!({"path":"a.py"}).to_string()
            }}]
        }}]
    });
    let response = json!({
        "model":"deepseek-chat",
        "choices":[{"message":{"role":"assistant","content":json!({
            "summary":"fine","findings":[],"approve_recommended":true,"unable_reason":""
        }).to_string()}}]
    });
    let server = crate::forge::http::fake::serve(vec![
        ("POST /v1/chat/completions", 400,
        r#"{"error":{"message":"temperature is unavailable on this model","type":"invalid_request_error"}}"#.into()),
        ("POST /v1/chat/completions", 200, tool.to_string()),
        ("POST /v1/chat/completions", 200, response.to_string()),
    ]);
    en.cfg.review.api.base_url = format!("{}/v1", server.url);
    en.cfg.review.api.model = "deepseek-chat".into();
    en.cfg.review.api.key = "sk-test".into();
    f.w().use_api = true;
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "posted");
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    assert_eq!(budget(&db).2, 3);
    let (rows, ranges): (u32, String) = db
        .query_row(
            "SELECT count(*),ranges FROM review_evidence
         WHERE run_id=?1 AND generation=1 AND task_id='base' AND route=1
         AND attempt=1 AND engine='api' AND model='deepseek-chat' AND recheck=0 AND request=2",
            [&e(&en).run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(rows, 1);
    let patch = std::fs::read(dir.path().join("review-context/diff.patch")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&ranges).unwrap(),
        json!([{
            "path":"a.py", "source":"inline", "start":0, "end":patch.len(),
            "sha256":crate::review_task::digest(&patch),
        }])
    );
    assert_eq!(
        db.query_row(
            "SELECT ranges FROM review_evidence WHERE request=3",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        ranges.replace("\"inline\"", "\"diff_tool\""),
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM review_evidence", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        2
    );
    db.execute("DELETE FROM prs", []).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM review_evidence", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
}

#[test]
fn api_parameter_retry_must_reserve_another_request_before_posting() {
    let (f, engine, dir) = setup();
    let mut en = configured(&engine, 1);
    let server = crate::forge::http::fake::serve(vec![(
        "POST /v1/chat/completions", 400,
        r#"{"error":{"message":"temperature is unavailable on this model","type":"invalid_request_error"}}"#.into(),
    )]);
    en.cfg.review.api.base_url = format!("{}/v1", server.url);
    en.cfg.review.api.model = "deepseek-chat".into();
    en.cfg.review.api.key = "sk-test".into();
    f.w().use_api = true;
    en.review_one(&f.pr());
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    assert_eq!(
        server
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path.ends_with("/chat/completions"))
            .count(),
        1
    );
    assert_eq!(budget(&db).2, 1);
    assert_eq!(e(&en).status, "failed");
    assert!(e(&en).coverage_blocked);
    assert!(f.w().posts.is_empty());
}

#[test]
fn insufficient_discussion_time_keeps_first_pass_local_even_for_always_approve() {
    let (f, engine, _dir) = setup();
    let en = configured(&engine, 10);
    let mut v = minor();
    v.meta.duration_s = (en.cfg.review.timeout_min * 180.) as u64;
    f.w().verdict = Some(v);
    f.w().discussions = vec!["before".into(), "after".into()];
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(f.w().asked, ["before"]);
    assert_eq!(entry.status, "failed");
    assert!(entry.coverage_blocked);
    let held = entry.verdict.unwrap();
    assert!(held.partial() && !held.approve_recommended);
    assert_eq!(held.findings.len(), 1);
    assert!(held.resolved.is_empty() && f.w().posts.is_empty());
}

#[test]
fn timeout_during_cleanup_retains_findings_and_never_approves() {
    let (f, engine, _dir) = setup();
    let mut en = configured(&engine, 10);
    en.cfg.review.timeout_min = 1. / 60.;
    f.w().verdict = Some(minor());
    f.w().cleanup_delay_ms = 1100;
    en.review_one(&f.pr());
    let entry = e(&en);
    assert!(entry.coverage_blocked && f.w().posts.is_empty());
    let v = entry.verdict.unwrap();
    assert!(v.partial() && !v.approve_recommended);
    assert_eq!(v.findings.len(), 1);
}

#[test]
fn restart_after_discussion_failure_and_expiry_only_restores_local_findings() {
    let (f, engine, dir) = setup();
    let en = configured(&engine, 5);
    f.w().discussions = vec!["before".into(), "after".into()];
    f.w().fail_call = Some(2);
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "retry");
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    // Advance both timestamps. A pending retry sleeps through restart.
    en.store
        .with("o/r#1", |entry| entry.retry_at = util::now() - 1.);
    en.store.save();
    db.execute("UPDATE review_runs SET deadline=0", []).unwrap();
    let d = resume(&en, &f, dir.path());
    let entry = e(&d.engine);
    assert!(entry.coverage_blocked && f.w().posts.is_empty());
    assert_eq!(entry.status, "failed");
    let v = entry.verdict.unwrap();
    assert!(v.partial() && !v.approve_recommended && v.resolved.is_empty());
    assert_eq!(v.findings.len(), 1);
    assert_eq!(f.w().asked, ["before", "after"]);
}
