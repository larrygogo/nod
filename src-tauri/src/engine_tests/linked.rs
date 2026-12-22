use super::*;
use crate::engine::linked::{preview, Request};

fn group() -> (Fake, Arc<Daemon>, tempfile::TempDir, Request) {
    let (f, en, dir) = setup();
    let prs: Vec<_> = ["acme/api", "private/sdk", "hidden/web"]
        .into_iter()
        .map(|repo| Pr {
            repo: repo.into(),
            ..f.pr()
        })
        .collect();
    let links = prs.iter().map(Pr::key).collect::<Vec<_>>();
    f.w().linked_prs = Some(prs);
    f.w().verdict = Some(clean());
    f.w().journal = true;
    let en = with_cfg(&en, |c| {
        c.review.concurrency = 1;
        c.review.max_attempts = 1;
        c.approve.always = vec![AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        }];
    });
    let path = dir.path().join("nod.db");
    let db = crate::db::connect(&path).unwrap();
    let p = preview(&en.cfg, "github", &f, &db, &links, vec!["amount".into()]).unwrap();
    assert!(p.issues.is_empty(), "{:?}", p.issues);
    assert!(!p.version.is_empty());
    let r = Request {
        id: uuid::Uuid::new_v4().to_string(),
        plan: p.plan,
        release: false,
    };
    (f, Daemon::with_db("github", en, path), dir, r)
}

fn run(f: &Fake, d: &Daemon, r: &Request, unknown: bool) {
    let before = f.w().posts.len();
    let prs = d.engine.start_linked(r).unwrap();
    assert_eq!(prs.len(), 3);
    assert!(d.engine.start_linked(r).unwrap().is_empty());
    for pr in prs {
        let dir = f.w().context.clone().unwrap();
        let value = match pr.repo.as_str() {
            "acme/api" => "string",
            "private/sdk" => "number",
            _ if unknown => "any",
            _ => "string | number",
        };
        std::fs::write(dir.join("diff.patch"),format!("diff --git a/api.ts b/api.ts\n--- a/api.ts\n+++ b/api.ts\n@@ -0,0 +1 @@\n+amount: {value};\n")).unwrap();
        std::fs::write(dir.join("changed-files.z"), "api.ts\0").unwrap();
        d.work_one(&pr);
        assert_eq!(f.w().posts.len(), before);
    }
}

fn link(d: &Daemon) -> crate::record::linked::LinkedReview {
    d.engine.store.get("acme/api#1").unwrap().linked.unwrap()
}

#[test]
fn three_members_one_slot_compare_locally_and_only_comment_even_if_always() {
    let (f, d, _dir, r) = group();
    run(&f, &d, &r, false);
    f.w().ci = "failure".into();
    d.poll_once().unwrap();
    let g = link(&d);
    assert_eq!(g.state, "ready", "{g:?}");
    assert_eq!(g.conflicts("acme/api#1"), 1);
    assert_eq!(g.conflicts("hidden/web#1"), 0);
    assert_eq!(g.conflicts("private/sdk#1"), 1);
    let w = f.w();
    assert_eq!(w.posts, ["COMMENT"; 3]);
    let bodies = w
        .bodies
        .iter()
        .map(|v| v["body"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(bodies.iter().filter(|s| s.contains("amount")).count(), 2);
    assert!(bodies.iter().all(|s| !s.contains("private/sdk")
        && !s.contains("hidden/web")
        && !s.contains("acme/api")));
    drop(w);
    d.poll_once().unwrap();
    assert_eq!(link(&d).state, "posted");
    assert_eq!(f.w().posts.len(), 3);
    f.w().linked_prs.as_mut().unwrap()[2].head = "new".into();
    d.poll_once().unwrap();
    assert_eq!(link(&d).state, "stale");
    assert_eq!(f.w().posts.len(), 3);
}

#[test]
fn preview_rejects_invalid_members_before_checkout_and_pins_versions() {
    let (f, d, dir, r) = group();
    let c = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let check = |links: &[&str]| {
        let p = preview(
            &d.engine.cfg,
            "github",
            &f,
            &c,
            &links.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            vec!["amount".into()],
        )
        .unwrap();
        assert!(p.version.is_empty() && !p.issues.is_empty());
    };
    check(&["acme/api#1", "https://github.com/acme/api/pull/1"]);
    check(&["acme/api#1", "other/project#1"]);
    check(&["acme/api#1", "https://different.invalid/acme/api/pull/2"]);
    check(&["a/r#1", "a/r#2", "a/r#3", "a/r#4"]);
    f.w().linked_prs.as_mut().unwrap()[1].base = "dev".into();
    assert!(d.engine.start_linked(&r).is_err());
    assert!(f.w().since.is_empty() && d.engine.store.keys().is_empty());
}

#[test]
fn stale_member_after_barrier_blocks_publication_and_rebuild_requires_a_new_preview() {
    for change in ["head", "base", "draft", "closed", "permission", "manual"] {
        let (f, d, _dir, r) = group();
        run(&f, &d, &r, false);
        d.engine.advance_linked(&link(&d)).unwrap();
        assert_eq!(link(&d).state, "ready");
        if change == "manual" {
            d.engine.direct_approve("private/sdk#1", HEAD);
        } else {
            let mut w = f.w();
            let prs = w.linked_prs.as_mut().unwrap();
            match change {
                "head" => prs[1].head = "new".into(),
                "base" => prs[1].base = "dev".into(),
                "draft" => prs[1].draft = true,
                "closed" => prs[1].state = "merged".into(),
                _ => {
                    prs.remove(1);
                }
            }
        }
        d.engine.finish_safe("acme/api#1");
        d.poll_once().unwrap();
        assert_eq!(link(&d).state, "stale", "{change}");
        assert_eq!(
            f.w().posts.len(),
            usize::from(change == "manual"),
            "{change}"
        );
    }
}

#[test]
fn missing_evidence_and_model_failures_do_not_fall_back_to_approval() {
    for fail in [false, true] {
        let (f, d, _dir, mut r) = group();
        f.w().claude_fail = fail;
        run(&f, &d, &r, true);
        d.poll_once().unwrap();
        assert_eq!(link(&d).state, if fail { "failed" } else { "incomplete" });
        assert!(f.w().posts.is_empty());
        r.release = true;
        d.engine.release_linked(&r).unwrap();
        assert!(d.engine.store.get("acme/api#1").unwrap().linked.is_none());
    }
}

#[test]
fn after_restart_the_worker_drains_a_real_queue_in_one_slot_without_waiting_for_peers() {
    let (f, d, dir, r) = group();
    let path = dir.path().join("nod.db");
    let ctx = f.w().context.clone().unwrap();
    std::fs::write(
        ctx.join("diff.patch"),
        "diff --git a/dto.rs b/dto.rs\n@@ -0,0 +1 @@\n+pub amount: Option<String>,\n",
    )
    .unwrap();
    std::fs::write(ctx.join("changed-files.z"), "dto.rs\0").unwrap();
    crate::db::hand_over(
        &path,
        "github",
        crate::db::kind::LINKED,
        &[serde_json::to_string(&r).unwrap()],
    )
    .unwrap();
    d.poll_once().unwrap();
    assert_eq!(
        d.engine.store.value(&format!("linked/{}", r.id)).as_deref(),
        Some("accepted")
    );
    assert!(r
        .plan
        .members
        .iter()
        .all(|m| d.engine.store.get(&m.key).unwrap().status == "queued"));
    let mut restored = with_cfg(&d.engine, |_| {});
    drop(d);
    restored.store = Arc::new(Store::open(Some(path.clone()), "github").unwrap());
    let next = Daemon::with_db("github", restored, path);
    next.requeue_unfinished();
    next.start_worker();
    next.poll_once().unwrap();
    wait_for(|| {
        r.plan
            .members
            .iter()
            .all(|m| next.engine.store.get(&m.key).unwrap().status == "reviewed")
    });
    assert_eq!(f.w().asked.len(), 3);
    next.poll_once().unwrap();
    wait_for(|| {
        next.poll_once().unwrap();
        f.w().posts.len() == 3
    });
    next.poll_once().unwrap();
    assert_eq!(f.w().posts, ["COMMENT"; 3]);
    assert_eq!(link(&next).state, "posted");
}

#[test]
fn partial_receipts_survive_a_push_and_rebuild_uses_a_new_version() {
    let (f, d, dir, r) = group();
    run(&f, &d, &r, false);
    d.engine.advance_linked(&link(&d)).unwrap();
    d.engine.finish_safe("acme/api#1");
    assert_eq!(f.w().posts, ["COMMENT"]);
    f.w().linked_prs.as_mut().unwrap()[1].head = "changed".into();
    d.poll_once().unwrap();
    assert_eq!(link(&d).state, "stale");
    assert_eq!(d.engine.store.get("acme/api#1").unwrap().status, "posted");
    assert_eq!(f.w().posts, ["COMMENT"]);
    assert!(d.engine.start_linked(&r).is_err());
    let c = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let links = r
        .plan
        .members
        .iter()
        .map(|m| m.key.clone())
        .collect::<Vec<_>>();
    let p = preview(
        &d.engine.cfg,
        "github",
        &f,
        &c,
        &links,
        r.plan.fields.clone(),
    )
    .unwrap();
    assert!(p.issues.is_empty(), "{:?}", p.issues);
    assert_ne!(p.plan, r.plan);
    let next = Request {
        id: uuid::Uuid::new_v4().to_string(),
        plan: p.plan,
        release: false,
    };
    run(&f, &d, &next, false);
    d.poll_once().unwrap();
    assert_eq!(f.w().posts, ["COMMENT"; 4]);
    assert!(d.engine.release_linked(&r).is_err());
}

#[test]
fn only_identical_required_criteria_are_shared_and_no_text_is_exported() {
    let (f, d, dir, request) = group();
    let links = request
        .plan
        .members
        .iter()
        .map(|m| m.key.clone())
        .collect::<Vec<_>>();
    let c = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let mut cfg = d.engine.cfg.clone();
    cfg.review.quality=links.iter().map(|link|serde_json::from_value(json!({
        "repo":link.split('#').next().unwrap(),"account":"github","spec":"required",
        "requirements":[{"id":"R1","version":"v2","text":"internal order rule","source":"approved document","pr":1}]
    })).unwrap()).collect();
    let inspect = |cfg: &Config| {
        preview(cfg, "github", &f, &c, &links, vec!["amount".into()])
            .unwrap()
            .plan
    };
    let plan = inspect(&cfg);
    assert_eq!(plan.criteria, ["R1@v2"]);
    assert!(!serde_json::to_string(&plan)
        .unwrap()
        .contains("internal order rule"));
    cfg.review.quality[2].requirements[0].text = "different rule".into();
    assert!(inspect(&cfg).criteria.is_empty());
}

#[test]
fn busy_member_rejects_entire_group_and_keychain_hydration_keeps_policy_stable() {
    let (_f, d, _dir, r) = group();
    let other = with_cfg(&d.engine, |cfg| cfg.review.api.key = "runtime-only".into());
    assert_eq!(
        crate::engine::linked::policy(&other.cfg, "github", "me").unwrap(),
        r.plan.policy
    );
    let other = with_cfg(&d.engine, |cfg| cfg.review.max_requests = 888);
    assert!(other.start_linked(&r).is_err());
    d.engine
        .store
        .with("private/sdk#1", |e| e.status = "awaiting_ci".into());
    assert!(d.engine.start_linked(&r).is_err());
    assert_eq!(d.engine.store.keys(), ["private/sdk#1"]);
    assert_eq!(
        d.engine.store.get("private/sdk#1").unwrap().status,
        "awaiting_ci"
    );
}
