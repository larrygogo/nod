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
    assert!(e(&en).verdict.unwrap().partial());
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
