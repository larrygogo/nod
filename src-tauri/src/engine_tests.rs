//! Review lifecycle and the daemon's concurrency, with GitHub, Claude and notifications replaced by fakes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::config::{AlwaysRule, Config};
use crate::daemon::Daemon;
use crate::engine::{Engine, Store};
use crate::forge::{DiffLines, Forge, Pr, PrStatus};
use crate::notify::{ClickIds, Notifier};
use crate::record::{Channels, Entry, Round};
use crate::review::tests::{clean, finding};
use crate::review::Verdict;
use crate::reviewer::Reviewer;
use crate::util;

mod linked;
mod tasks;
mod team;

const HEAD: &str = "aaaaaaa1";

/// Tests that approve directly stop the running review of "o/r#1", and every fake PR is "o/r#1": the registry of
/// running engine processes is shared by the whole test binary, so one test's approval would kill another test's
/// review. These tests take turns.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct World {
    linked_prs: Option<Vec<Pr>>,
    route_api: bool,
    offline: bool,
    posts: Vec<String>,
    progress: Vec<(Option<u64>, String)>,
    progress_fail: bool,
    progress_edit_fail: bool,
    progress_body: Option<String>,
    edit_during_review: bool,
    /// The reviews as posted, in order.
    bodies: Vec<Value>,
    post_delay_ms: u64,
    post_fail: bool,
    journal: bool,
    lose_response: bool,
    hide_receipt: bool,
    lookups: u32,
    rejected: Vec<crate::forge::Rejection>,
    push_on_rejection: bool,
    attempts: Vec<Value>,
    preapproved: bool,
    checkout_delay_ms: u64,
    cleanup_delay_ms: u64,
    /// Opt in to real checkout and ref validation against a local repository.
    git_root: Option<PathBuf>,
    context: Option<PathBuf>,
    /// What each checkout was asked to build on (the commit the last review looked at).
    since: Vec<Option<String>>,
    claude_proc: bool,
    verdict: Option<Verdict>,
    prior_failure: Option<crate::reviewer::Failed>,
    pr_head: String,
    pr_base: String,
    pr_base_sha: String,
    retarget_during_ci: bool,
    change_ancestor_during_ci: bool,
    posting: bool,
    pause_refresh: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    merge_base: String,
    pr_author: String,
    pr_draft: bool,
    pr_state: String,
    ci: String,
    requested: Vec<(String, u64)>,
    reviews: Vec<(u64, String)>,
    dismissed: Vec<u64>,
    updates: Vec<(String, String)>,
    claude_fail: bool,
    head_moved: bool,
    use_api: bool,
    asked: Vec<String>,
    discussions: Vec<String>,
    fail_call: Option<usize>,
    pause_ask: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    incomplete: bool,
    /// The engine's error when `claude_fail` (default "boom").
    fail_msg: String,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn router(&self) -> Option<crate::reviewer::Router> {
        let root = self.w().git_root.clone()?;
        Some(crate::reviewer::Router {
            ws: Arc::new(crate::reviewer::Workspace {
                forge: Arc::new(self.clone()),
                account: "github".into(),
                root,
            }),
            platform: "GitHub",
            me: "me".into(),
        })
    }

    fn w(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }
    fn pr(&self) -> Pr {
        let w = self.w();
        Pr {
            run_key: None,
            repo: "o/r".into(),
            number: 1,
            title: "t".into(),
            author: w.pr_author.clone(),
            url: "u".into(),
            head: w.pr_head.clone(),
            base: w.pr_base.clone(),
            base_sha: w.pr_base_sha.clone(),
            draft: w.pr_draft,
            state: if w.pr_state.is_empty() {
                "open".into()
            } else {
                w.pr_state.clone()
            },
            body: String::new(),
        }
    }
}

impl Forge for Fake {
    fn remote(&self, _repo: &str) -> Result<crate::forge::Remote> {
        Ok(crate::forge::Remote::Git {
            url: self
                .w()
                .git_root
                .as_ref()
                .map(|dir| dir.join("origin").to_string_lossy().into_owned())
                .unwrap_or_else(|| "https://example.invalid/o/r.git".into()),
            header: None,
        })
    }

    fn current_user(&self) -> Result<String> {
        Ok("me".into())
    }
    fn fetch_pr(&self, repo: &str, number: u64) -> Result<Pr> {
        anyhow::ensure!(!self.w().offline, "offline");
        if let Some(prs) = &self.w().linked_prs {
            return prs
                .iter()
                .find(|p| p.repo == repo && p.number == number)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no access"));
        }
        Ok(self.pr())
    }
    fn requested_prs(&self, _teams: bool) -> Result<Vec<(String, u64)>> {
        Ok(self.w().requested.clone())
    }
    fn ci_state(&self, _: &Pr) -> Result<String> {
        let mut w = self.w();
        if w.retarget_during_ci {
            w.pr_base = "release".into();
        }
        if w.change_ancestor_during_ci {
            w.merge_base = "new-ancestor".into();
        }
        Ok(w.ci.clone())
    }
    fn pr_status(&self, _: &str, _: u64) -> Result<PrStatus> {
        let p = self.pr();
        Ok(PrStatus {
            state: "open".into(),
            head: p.head,
            author: p.author,
            title: "t".into(),
            url: "u".into(),
            ..Default::default()
        })
    }
    fn discussion(&self, _: &Pr) -> Result<String> {
        let mut w = self.w();
        Ok(if w.discussions.len() > 1 {
            w.discussions.remove(0)
        } else {
            w.discussions.first().cloned().unwrap_or_default()
        })
    }
    fn find_progress(&self, _: &Pr, _: &str) -> Result<Option<(u64, String)>> {
        Ok(self.w().progress_body.clone().map(|text| (42, text)))
    }
    fn progress_comment(&self, _: &Pr, id: Option<u64>, text: &str) -> Result<Option<u64>> {
        let mut w = self.w();
        w.progress.push((id, text.into()));
        anyhow::ensure!(!w.progress_fail, "comment denied");
        anyhow::ensure!(id.is_none() || !w.progress_edit_fail, "connection lost");
        w.progress_body = Some(text.into());
        Ok(Some(42))
    }
    fn diff_lines(&self, _: &Pr) -> Result<DiffLines> {
        Ok(DiffLines::from([(
            "a.py".to_string(),
            std::collections::HashSet::from([1]),
        )]))
    }
    fn post_review(&self, _: &Pr, review: &Value) -> Result<(String, u64)> {
        let (delay, fail) = {
            let mut w = self.w();
            w.posting = true;
            w.attempts.push(review.clone());
            if !w.rejected.is_empty() {
                if w.push_on_rejection {
                    w.pr_head = "bbbbbbb2".into();
                }
                return Err(w.rejected.remove(0).into());
            }
            (w.post_delay_ms, w.post_fail)
        };
        thread::sleep(Duration::from_millis(delay));
        if fail {
            bail!("GitHub 502");
        }
        let mut w = self.w();
        if w.edit_during_review {
            w.progress_body = Some("edited by the reviewer".into());
        }
        w.posts.push(review["event"].as_str().unwrap().to_string());
        w.bodies.push(review.clone());
        if std::mem::take(&mut w.lose_response) {
            bail!("response lost after submitting review");
        }
        Ok((
            "https://github.com/o/r/pull/1#r".into(),
            w.posts.len() as u64,
        ))
    }
    fn review_endpoint(&self) -> Option<&str> {
        self.w().journal.then_some("https://api.example.invalid")
    }
    fn lookup_review(
        &self,
        pr: &Pr,
        me: &str,
        marker: &str,
    ) -> Result<Option<crate::forge::ReviewReceipt>> {
        let mut w = self.w();
        w.lookups += 1;
        if w.hide_receipt || me != "me" {
            return Ok(None);
        }
        Ok(w.bodies
            .iter()
            .enumerate()
            .find(|(_, body)| {
                body["commit_id"] == pr.head && body["body"].as_str().unwrap().ends_with(marker)
            })
            .map(|(i, body)| crate::forge::ReviewReceipt {
                id: i as u64 + 1,
                url: "https://example.invalid/receipt".into(),
                event: body["event"].as_str().unwrap().into(),
            }))
    }
    fn owns_approval(&self, _: u64) -> bool {
        !self.w().preapproved
    }
    fn list_reviews(&self, _: &Pr) -> Result<Vec<(u64, String)>> {
        Ok(self.w().reviews.clone())
    }
    fn dismiss_review(&self, _: &Pr, id: u64, _: &str) -> Result<()> {
        self.w().dismissed.push(id);
        Ok(())
    }
}

impl Reviewer for Fake {
    fn current_merge_base(&self, pr: &Pr) -> Result<String> {
        if let Some(router) = self.router() {
            return router.current_merge_base(pr);
        }
        Ok(self.w().merge_base.clone())
    }

    fn checkout(
        &self,
        pr: &Pr,
        since: Option<crate::reviewer::ReviewPoint<'_>>,
    ) -> Result<(PathBuf, PathBuf)> {
        self.w().since.push(since.map(|r| r.head.to_owned()));
        if self.w().head_moved {
            anyhow::bail!(crate::reviewer::HeadMoved);
        }
        if let Some(router) = self.router() {
            return router.checkout(pr, since);
        }
        let d = self.w().checkout_delay_ms;
        thread::sleep(Duration::from_millis(d));
        let ctx = self.w().context.clone().expect("isolated fake checkout");
        if !ctx.join("diff.patch").exists() {
            std::fs::write(
                ctx.join("diff.patch"),
                "diff --git a/a.py b/a.py\n@@ -0,0 +1 @@\n+x\n",
            )?;
            std::fs::write(ctx.join("changed-files.z"), "a.py\0")?;
        }
        Ok(("wt".into(), ctx))
    }
    fn ask(
        &self,
        cfg: &Config,
        pr: &Pr,
        wt: &Path,
        ctx: &Path,
        discussion: &str,
        failed: &mut Vec<crate::reviewer::Failed>,
        started: &dyn Fn(&str, &str),
    ) -> Result<Verdict> {
        if self.w().route_api {
            return crate::reviewer::Router {
                ws: Arc::new(crate::reviewer::Workspace {
                    forge: Arc::new(self.clone()),
                    account: "github".into(),
                    root: ctx.to_owned(),
                }),
                platform: "GitHub",
                me: "me".into(),
            }
            .ask(cfg, pr, wt, ctx, discussion, failed, started);
        }
        if self.w().use_api {
            use crate::reviewer::Engine as _;
            cfg.task
                .as_ref()
                .unwrap()
                .select_engine("api", &cfg.review.api.model)?;
            return crate::reviewer::api::Api.ask(cfg, pr, wt, ctx, discussion, "GitHub");
        }
        cfg.reserve_request(Duration::from_secs(60))?;
        let (proc_, fail, msg, pause) = {
            let mut w = self.w();
            w.asked.push(discussion.into());
            (
                w.claude_proc,
                w.claude_fail || w.fail_call == Some(w.asked.len()),
                w.fail_msg.clone(),
                w.pause_ask.take(),
            )
        };
        if let Some((entered, resume)) = pause {
            entered.send(())?;
            resume.recv_timeout(Duration::from_secs(15))?;
        }
        if self.w().incomplete {
            bail!(crate::reviewer::CoverageFailure(if msg.is_empty() {
                "missing review markers".into()
            } else {
                msg
            }));
        }
        if fail {
            bail!("{}", if msg.is_empty() { "boom" } else { &msg });
        }
        if proc_ {
            // a real child process, so "Approve now" has something to kill
            let sleeper: Vec<&str> = if cfg!(windows) {
                vec!["powershell", "-NoProfile", "-Command", "Start-Sleep 20"]
            } else {
                vec!["sleep", "20"]
            };
            let key = pr.tracking_key();
            util::run(
                &sleeper,
                util::RunOpts {
                    track: Some(&key),
                    timeout: Duration::from_secs(60),
                    ..Default::default()
                },
            )?;
        } else {
            thread::sleep(Duration::from_millis(30));
        }
        let verdict = self.w().verdict.clone().unwrap();
        if let Some(prior) = self.w().prior_failure.clone() {
            started(&prior.engine, &prior.model);
            failed.push(prior);
        }
        if !verdict.meta.engine.is_empty() {
            started(&verdict.meta.engine, "");
        }
        Ok(verdict)
    }
    fn cleanup(&self, pr: &Pr, wt: &Path) {
        let delay = self.w().cleanup_delay_ms;
        thread::sleep(Duration::from_millis(delay));
        if let Some(router) = self.router() {
            router.cleanup(pr, wt);
        }
    }
}

impl Notifier for Fake {
    fn update(
        &self,
        _: &str,
        e: &Entry,
        _: Option<&PrStatus>,
        channels: &mut Channels,
    ) -> Result<bool> {
        if e.status == "reviewing" {
            let pause = self.w().pause_refresh.take();
            if let Some((started, resume)) = pause {
                started.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }
        let kind = e.note.as_ref().map(|n| n.kind.clone()).unwrap_or_default();
        self.w().updates.push((e.status.clone(), kind));
        channels.insert("fake".into(), Value::from("om_1"));
        Ok(true)
    }
    fn supports_actions(&self) -> bool {
        true
    }
    fn sent_message(&self, channels: &Channels, message_id: &str) -> bool {
        channels.get("fake").and_then(Value::as_str) == Some(message_id)
    }
    fn may_act(&self, ids: &ClickIds, _: &Entry) -> bool {
        ids.open_id == "me-id"
    }
    fn render_for(&self, _: &str, e: &Entry, _: Option<&PrStatus>) -> Option<Value> {
        Some(json!({"busy": e.direct_busy}))
    }
}

fn bad() -> Verdict {
    let mut v = clean();
    v.summary = "bad".into();
    v.approve_recommended = false;
    v.findings = vec![finding("high", true, 1)];
    v
}

/// Nothing blocks approval, but there is something to say: a low-severity finding.
fn minor() -> Verdict {
    let mut v = clean();
    v.findings = vec![finding("low", true, 1)];
    v
}

fn setup() -> (Fake, Arc<Engine>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let context = dir.path().join("review-context");
    std::fs::create_dir(&context).unwrap();
    let f = Fake(Arc::new(Mutex::new(World {
        context: Some(context),
        post_delay_ms: 50,
        pr_head: HEAD.into(),
        pr_base: "main".into(),
        pr_author: "alice".into(),
        ci: "success".into(),
        verdict: Some(bad()),
        ..Default::default()
    })));
    let engine = Engine {
        cfg: Config::default(),
        store: Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap()),
        me: "me".into(),
        forge: Arc::new(f.clone()),
        reviewer: Arc::new(f.clone()),
        notifier: Arc::new(f.clone()),
    };
    (f, Arc::new(engine), dir)
}

fn e(engine: &Engine) -> Entry {
    engine.store.get("o/r#1").unwrap_or_default()
}

fn wait_for(cond: impl Fn() -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) && !cond() {
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn issues_are_commented_not_approved() {
    let (f, en, _d) = setup();
    en.review_one(&f.pr());
    assert!(f.w().progress.is_empty());
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    assert_eq!(e(&en).status, "posted");
    assert_eq!(e(&en).reasons, vec!["high", "model_not_recommended"]);
    assert_eq!(f.w().updates.last().unwrap().1, "comment");
}

#[test]
fn an_existing_manual_vote_is_not_recorded_for_withdrawal() {
    let _guard = one_at_a_time();
    let (f, en, _d) = setup();
    f.w().preapproved = true;
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    assert_eq!(e(&en).event.as_deref(), Some("APPROVE"));
    assert!(e(&en).approve_ids.is_empty());

    let (f, en, _d) = setup();
    f.w().preapproved = true;
    en.direct_approve("o/r#1", HEAD);
    assert_eq!(e(&en).status, "direct_approved");
    assert_eq!(e(&en).direct_approve_id, None);
}

#[test]
fn progress_comment_brackets_the_review_and_is_optional() {
    let (f, en, _d) = setup();
    let en = with_cfg(&en, |cfg| cfg.review.progress_comment = true);
    en.review_one(&f.pr());
    let progress = f.w().progress.clone();
    assert_eq!(progress.len(), 2);
    assert_eq!(progress[0].0, None);
    assert!(progress[0].1.contains("开始审查") && progress[0].1.contains(HEAD));
    assert_eq!(progress[1].0, Some(42));
    assert!(progress[1].1.contains("已发布"));
    f.w().progress_fail = true;
    f.w().pr_head = "bbbbbbb2".into();
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["COMMENT", "COMMENT"]);
    assert_eq!(f.w().progress.len(), 3);
}

#[test]
fn finishing_a_review_preserves_manual_progress_edits() {
    let (f, en, _d) = setup();
    let en = with_cfg(&en, |cfg| cfg.review.progress_comment = true);
    f.w().edit_during_review = true;
    en.review_one(&f.pr());
    assert_eq!(
        f.w().progress_body.as_deref(),
        Some("edited by the reviewer")
    );
    assert_eq!(f.w().progress.len(), 1);
    assert!(e(&en).pending_progress.is_none());
    assert_eq!(f.w().posts, ["COMMENT"]);
}

#[test]
fn progress_skips_dry_runs_and_keeps_errors_private() {
    let (f, en, _d) = setup();
    f.w().claude_fail = true;
    f.w().fail_msg = "private details".into();
    let en = with_cfg(&en, |cfg| {
        cfg.review.progress_comment = true;
        cfg.review.max_attempts = 2;
    });
    with_cfg(&en, |cfg| cfg.dry_run = true).review_one(&f.pr());
    assert!(f.w().progress.is_empty());
    f.w().pr_head = "bbbbbbb2".into();
    en.review_one(&f.pr());
    en.review_one(&f.pr());
    let progress = f.w().progress.clone();
    assert!(progress[1].1.contains("重试"));
    assert!(progress[3].1.contains("未能完成"));
    assert!(progress
        .iter()
        .all(|(_, text)| !text.contains("private details")));
}

/// [scope] authors decides whose requests start a review; a PR handed over by hand is reviewed anyway.
#[test]
fn only_requests_from_chosen_authors_are_reviewed() {
    let (f, en, dir) = setup();
    f.w().requested = vec![("o/r".into(), 1)];
    let mut cfg = en.cfg.clone();
    cfg.scope.authors = vec!["bob".into()];
    let en2 = Engine {
        cfg,
        store: en.store.clone(),
        me: en.me.clone(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    assert_eq!(
        en2.collect_todo().unwrap().len(),
        0,
        "alice is not on the list"
    );
    let track = dir.path().join("nod.db");
    queue(&track, crate::db::kind::TRACK, "o/r#1!");
    let d = Daemon::with_db("github", en2, track);
    d.poll_once().unwrap();
    assert_eq!(e(&en).status, "queued", "handed over by hand: reviewed");
}

fn with_cfg(en: &Engine, f: impl FnOnce(&mut Config)) -> Engine {
    let mut cfg = en.cfg.clone();
    f(&mut cfg);
    Engine {
        cfg,
        store: en.store.clone(),
        me: en.me.clone(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    }
}

/// [approve] always_authors: approved whatever the review finds and without waiting for CI; the findings still go up.
#[test]
fn always_approve_list_approves_whatever_the_review_says() {
    let (f, en, _d) = setup();
    f.w().ci = "pending".into(); // bad() has a high-severity finding
    let en = with_cfg(&en, |c| {
        c.approve.always = vec![AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        }];
        c.approve.mode = "never".into(); // independent of the auto-approve switch
    });
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    let b = f.w().bodies[0].clone();
    assert!(
        b["body"].as_str().unwrap().contains("无条件 approve 名单"),
        "{b}"
    );
    assert!(
        !b["comments"].as_array().unwrap().is_empty(),
        "the findings are posted with it"
    );
}

/// On the list, a review that fails for good still ends in an approval.
#[test]
fn always_approve_list_approves_when_the_review_fails() {
    let (f, en, _d) = setup();
    f.w().claude_fail = true;
    let en = with_cfg(&en, |c| {
        c.approve.always = vec![AlwaysRule {
            repo: "o/*".into(),
            ..Default::default()
        }]
    });
    en.review_one(&f.pr());
    assert!(f.w().posts.is_empty(), "the first failure is retried");
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    assert_eq!(
        (e(&en).status.as_str(), e(&en).event.as_deref()),
        ("posted", Some("APPROVE"))
    );
}

#[test]
fn always_approve_after_engine_failure_still_checks_the_merge_base() {
    let (f, en, _dir) = setup();
    f.w().pr_base_sha = "unchanged".into();
    f.w().claude_fail = true;
    // The fake checkout records the default base. Git sees a different one at publication.
    f.w().merge_base = "new-ancestor".into();
    let en = with_cfg(&en, |c| {
        c.review.max_attempts = 1;
        c.approve.always = vec![AlwaysRule {
            repo: "o/*".into(),
            ..Default::default()
        }];
    });
    en.review_one(&f.pr());
    assert!(f.w().posts.is_empty());
    assert_eq!(e(&en).status, "failed");
}

/// Your own PR cannot be approved, list or not.
#[test]
fn always_approve_list_still_skips_your_own_pr() {
    let (f, en, _d) = setup();
    f.w().pr_author = "me".into();
    let en = with_cfg(&en, |c| {
        c.approve.always = vec![AlwaysRule {
            author: "*".into(),
            ..Default::default()
        }]
    });
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["COMMENT"]);
}

/// "Approve" in the window: the worker approves exactly the commit the window showed, once.
#[test]
fn approve_from_the_window() {
    let _one = one_at_a_time();
    let (f, en, dir) = setup();
    en.review_one(&f.pr()); // bad(): commented, not approved
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    let track = dir.path().join("nod.db");
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), track.clone());
    en.store
        .with("o/r#1", |entry| entry.direct_approve_id = Some(1));
    queue(&track, crate::db::kind::APPROVE, &format!("o/r#1 {HEAD}"));
    queue(&track, crate::db::kind::APPROVE, &format!("o/r#1 {HEAD}"));
    d.take_approvals();
    assert_eq!(f.w().posts, vec!["COMMENT", "APPROVE"]);
    assert!(e(&en).action_msg.is_empty());
    assert!(!e(&en).direct_busy);
    assert_eq!(e(&en).status, "direct_approved");
    d.take_approvals(); // handled once
    assert_eq!(f.w().posts.len(), 2);

    // "Withdraw approval": the approval is dismissed and the record says so
    f.w().reviews = vec![(1, "APPROVED".into()), (2, "APPROVED".into())];
    queue(&track, crate::db::kind::APPROVE, "withdraw o/r#1");
    d.take_approvals();
    assert_eq!(f.w().dismissed, vec![1, 2]);
    assert!(e(&en).prior_direct_ids.is_empty());
    let x = e(&en);
    assert_eq!(
        (x.status.as_str(), x.direct_approve_id, x.approve_ids.len()),
        ("withdrawn", None, 0)
    );
    assert!(
        en.collect_todo().unwrap().is_empty(),
        "the same commit is not reviewed again"
    );

    // a commit the window showed before a new push: refused, and the record says why
    f.w().pr_head = "bbbbbbb2".into();
    queue(&track, crate::db::kind::APPROVE, &format!("o/r#1 {HEAD}"));
    d.take_approvals();
    assert_eq!(f.w().posts.len(), 2);
    assert!(!e(&en).action_msg.is_empty() && !e(&en).direct_busy);
}

/// "Review again": a commit that was already reviewed and posted is reviewed and posted once more, from scratch.
#[test]
fn review_again_starts_over_whatever_happened() {
    let (f, en, dir) = setup();
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    let track = dir.path().join("nod.db");
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), track.clone());
    queue(&track, crate::db::kind::TRACK, "o/r#1!");
    d.poll_once().unwrap();
    assert_eq!(
        e(&en).status,
        "posted",
        "the Review dialog alone does not redo a posted review"
    );
    queue(&track, crate::db::kind::TRACK, "o/r#1!!");
    d.poll_once().unwrap();
    let x = e(&en);
    assert_eq!(
        (x.status.as_str(), x.verdict.is_none(), x.event.is_none()),
        ("queued", true, true)
    );
    let mut verdict = clean();
    verdict.resolved.push(crate::review::Resolution {
        issue_id: x.rounds[0].findings[0].issue_id.clone(),
        status: "invalid".into(),
        evidence: "The caller validates this input.".into(),
    });
    f.w().verdict = Some(verdict);
    en.review_one(&f.pr());
    assert_eq!(f.w().since, [None, None]);
    assert_eq!(f.w().posts, vec!["COMMENT", "APPROVE"]);
}

/// Each review is kept as a round of its own, with what went up for it.
#[test]
fn every_review_is_a_round_of_its_own() {
    let (f, en, _d) = setup();
    f.w().ci = "pending".into();
    f.w().verdict = Some(minor());
    en.review_one(&f.pr()); // comments now, approval after CI
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    // a new commit with issues
    f.w().pr_head = "bbbbbbb2".into();
    f.w().verdict = Some(bad());
    en.review_one(&f.pr());
    let r = e(&en).rounds;
    assert_eq!(r.len(), 2);
    assert_eq!(
        (
            r[0].sha.as_str(),
            r[0].event.as_deref(),
            r[0].comment_url.is_some()
        ),
        (HEAD, Some("APPROVE"), true)
    );
    assert_eq!(
        (r[1].sha.as_str(), r[1].event.as_deref()),
        ("bbbbbbb2", Some("COMMENT"))
    );
    assert!(!r[1].findings.is_empty());
    // the newer commit was checked out to build on the first review
    assert_eq!(f.w().since, vec![None, Some(HEAD.to_string())]);
}

#[test]
fn runtime_checks_stay_local_and_follow_the_normal_ci_gate() {
    let (f, en, _dir) = setup();
    let mut v = clean();
    let note = "Check the APNs callback on a device";
    v.verification_notes = vec![note.into()];
    f.w().verdict = Some(v);
    f.w().ci = "pending".into();
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.status, "awaiting_ci");
    assert!(f.w().posts.is_empty());
    assert_eq!(entry.reasons, ["ci_pending"]);
    let round = entry.reviewed_before("next").unwrap();
    assert_eq!(round.verification_notes, [note]);
    assert!(round.findings.is_empty() && !round.unable);

    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    assert_eq!(f.w().posts, ["APPROVE"]);
    assert!(!f.w().bodies[0].to_string().contains(note));
    assert_eq!(e(&en).rounds[0].verification_notes, [note]);
}

#[test]
fn clean_pr_is_approved_and_remembered() {
    let (f, en, _d) = setup();
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    assert_eq!(e(&en).approve_ids, vec![1]);
    assert!(
        f.w().bodies[0]["body"]
            .as_str()
            .unwrap()
            .contains("规则全部通过"),
        "says why it approved"
    );
}

#[test]
fn full_review_keeps_legacy_issues_but_excludes_known_target_mismatches() {
    for (branch, base, expect_history) in [
        ("", "", true),
        ("main", "", true),
        ("", "current", true),
        ("main", "current", true),
        ("release", "", false),
        ("main", "different", false),
    ] {
        let (f, en, dir) = setup();
        let ctx = dir.path().join("ctx");
        std::fs::create_dir(&ctx).unwrap();
        std::fs::write(ctx.join("merge_base.txt"), "current").unwrap();
        f.w().context = Some(ctx.clone());
        f.w().merge_base = "current".into();
        let mut previous = bad().findings;
        previous[0].issue_id = "previous-1".into();
        en.store.with("o/r#1", |e| {
            e.push_round(Round {
                sha: "older".into(),
                base_ref: branch.into(),
                merge_base: base.into(),
                summary: "previous review".into(),
                findings: previous,
                ..Default::default()
            });
        });
        en.review_one(&f.pr());
        let entry = e(&en);
        assert_eq!(entry.status, "posted", "{:?}", entry.error);
        let round = entry.rounds.last().unwrap();
        assert!(round.since.is_empty());
        let prompt =
            crate::review::build_prompt_with(&en.cfg, &f.pr(), &ctx, "", "GitHub", "", true);
        assert_eq!(prompt.contains("issue_id=previous-1"), expect_history);
        assert!(!prompt.contains("incremental.patch"));
        assert_eq!(round.findings[0].issue_id == "previous-1", expect_history);
        assert_eq!(
            round.findings[0].status,
            if expect_history { "still_open" } else { "new" }
        );
        assert_eq!(f.w().posts, ["COMMENT"]);
    }
}

#[test]
fn partial_review_keeps_old_and_new_issues_across_restart_without_reusing_coverage() {
    let (f, en, dir) = setup();
    let mut en = with_cfg(&en, |_| {});
    en.review_one(&f.pr());
    let first = e(&en).rounds[0].findings[0].clone();
    let mut partial = minor();
    partial.findings[0].title = "another issue".into();
    partial.findings[0].issue_id = "model-invented".into();
    partial.meta.unseen.push("asset.bin".into());
    partial.unable_reason = "partial".into();
    partial.resolved.push(crate::review::Resolution {
        issue_id: first.issue_id.clone(),
        status: "fixed".into(),
        evidence: "premature".into(),
    });
    f.w().pr_head = "bbbbbbb2".into();
    f.w().verdict = Some(partial);
    en.review_one(&f.pr());
    let partial = e(&en).rounds.pop().unwrap();
    assert!(partial.unable && partial.resolved.is_empty());
    let second = &partial.findings[0];
    assert!(!second.issue_id.is_empty() && second.issue_id != "model-invented");
    en.store.with("o/r#1", |entry| {
        for n in 0..25 {
            entry.record_failure(&format!("failed-{n}"), "api", "", "failed");
        }
    });
    en.store.save();
    en.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
    f.w().pr_head = "ccccccc3".into();
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    assert_eq!(f.w().since.last(), Some(&None));
    assert_eq!(e(&en).status, "retry");
    assert_eq!(f.w().posts, ["COMMENT"]);
    let ctx = f.w().context.clone().unwrap();
    let prompt = crate::review::build_prompt_with(&en.cfg, &f.pr(), &ctx, "", "GitHub", "", true);
    for issue in [&first, second] {
        assert!(prompt.contains(&format!("issue_id={}", issue.issue_id)));
    }
    assert!(!prompt.contains("incremental.patch"));
    let mut v = bad();
    v.findings.push(second.clone());
    f.w().verdict = Some(v);
    en.review_one(&f.pr());
    let last = e(&en).rounds.pop().unwrap();
    assert!(last.since.is_empty());
    assert_eq!(last.findings[0].issue_id, first.issue_id);
    assert!(last.findings[0].title.contains("已有评论提过"));
    assert_eq!(last.findings[1].title, second.title);
    assert_eq!(f.w().posts, ["COMMENT", "COMMENT"]);
}

#[test]
fn same_head_requires_evidence_to_close_issues_and_starts_a_full_review() {
    let (f, en, _dir) = setup();
    en.review_one(&f.pr());
    let id = e(&en).rounds[0].findings[0].issue_id.clone();
    en.store.with("o/r#1", |entry| entry.reset_for_rereview());
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "retry");
    assert_eq!(f.w().posts, ["COMMENT"]);
    let mut v = clean();
    v.resolved.push(crate::review::Resolution {
        issue_id: id,
        status: "invalid".into(),
        evidence: "The caller checks the input.".into(),
    });
    f.w().verdict = Some(v);
    en.review_one(&f.pr());
    assert_eq!(f.w().since, [None, None, None]);
    assert_eq!(e(&en).rounds.last().unwrap().resolved.len(), 1);
    assert_eq!(f.w().posts, ["COMMENT", "APPROVE"]);
    assert!(e(&en).open_issues("main", "").findings.is_empty());
}

#[test]
fn invalid_partial_review_cannot_fall_through_to_approval_on_engine_error() {
    let (f, en, _dir) = setup();
    let en = with_cfg(&en, |cfg| {
        cfg.review.max_attempts = 1;
        cfg.approve.always = vec![AlwaysRule {
            repo: "o/*".into(),
            ..Default::default()
        }];
    });
    let mut partial = bad();
    partial.meta.unseen_minor.push("bundle.min.js".into());
    partial.findings[0].verification.clear();
    f.w().verdict = Some(partial);
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "failed");
    assert!(e(&en).coverage_blocked);
    assert!(f.w().posts.is_empty());
}

#[test]
fn unreadable_history_cannot_silently_clear_a_blocker() {
    let (f, en, _dir) = setup();
    en.review_one(&f.pr());
    let ctx = f.w().context.clone().unwrap();
    std::fs::create_dir(ctx.join("previous.json")).unwrap();
    f.w().pr_head = "bbbbbbb2".into();
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, ["COMMENT"]);
    assert!(e(&en).coverage_blocked);
    assert_eq!(e(&en).open_issues("main", "").findings.len(), 1);
}

#[test]
fn first_review_keeps_findings_and_drops_unrelated_resolutions() {
    let (f, en, _d) = setup();
    let mut v = bad();
    v.resolved.push(crate::review::Resolution {
        issue_id: "discussion-123".into(),
        status: "fixed".into(),
        evidence: "The author replied in the thread.".into(),
    });
    f.w().verdict = Some(v);
    en.review_one(&f.pr());

    let entry = e(&en);
    assert_eq!(entry.status, "posted");
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    assert_eq!(entry.rounds.len(), 1);
    assert!(entry.rounds[0].resolved.is_empty());
    assert_eq!(entry.rounds[0].findings[0].status, "new");
    assert!(entry.reasons.iter().any(|reason| reason == "high"));
}

#[test]
fn invalid_verdict_is_attributed_to_the_engine_that_returned_it() {
    for failover in [false, true] {
        let (f, en, _d) = setup();
        if failover {
            f.w().prior_failure = Some(crate::reviewer::Failed {
                engine: "claude".into(),
                model: "opus".into(),
                error: "timeout".into(),
            });
        }
        let mut v = bad();
        v.meta.engine = "api:second".into();
        v.meta.model = "review-model".into();
        v.findings[0].verification.clear();
        f.w().verdict = Some(v);
        en.review_one(&f.pr());

        let entry = e(&en);
        assert_eq!(entry.status, "retry");
        assert!(entry.running.is_none());
        assert!(f.w().posts.is_empty());
        assert_eq!(entry.rounds.len(), if failover { 2 } else { 1 });
        if failover {
            assert_eq!(entry.rounds[0].error.as_deref(), Some("timeout"));
        }
        let round = entry.rounds.last().unwrap();
        assert_eq!(round.engine, "api:second");
        assert_eq!(round.model, "review-model");
        assert_eq!(round.error.as_deref(), Some("missing counterexample check"));
    }
}

#[test]
fn failure_retries_then_notifies() {
    let (f, en, _d) = setup();
    f.w().claude_fail = true;
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "retry");
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "failed");
    assert_eq!(f.w().updates.last().unwrap().1, "manual");
    assert!(f.w().posts.is_empty());
    // both attempts are on record, folded into one failed round of that commit
    let x = e(&en);
    assert_eq!(x.rounds.len(), 1);
    let r = &x.rounds[0];
    assert_eq!(
        (r.error.as_deref(), r.tries, r.event.as_deref()),
        (Some("boom"), 2, None)
    );
}

/// A failed round stays apart from the reviews that worked: a later verdict is a round of its own, posting attaches
/// to that one, and a new failure on another engine is a round of its own too.
#[test]
fn failed_reviews_leave_their_own_rounds() {
    let mut x = Entry::default();
    x.record_failure("a", "claude", "opus", "usage limit reached");
    x.record_failure("a", "codex", "", "not signed in");
    x.record_failure("a", "claude", "opus", "usage limit reached again");
    assert_eq!(
        x.rounds.len(),
        2,
        "one per engine while the failures repeat"
    );
    assert_eq!(
        (x.rounds[0].tries, x.rounds[0].error.as_deref()),
        (2, Some("usage limit reached again"))
    );
    x.push_round(Round {
        sha: "a".into(),
        engine: "codex".into(),
        summary: "fine".into(),
        ..Default::default()
    });
    x.record_outcome("a", "APPROVE", "u", false);
    assert_eq!(x.rounds[2].event.as_deref(), Some("APPROVE"));
    assert!(x.rounds[..2].iter().all(|r| r.event.is_none()));
    x.record_failure("a", "claude", "opus", "usage limit reached");
    assert_eq!(
        x.rounds.len(),
        4,
        "a failure after a verdict starts a new round"
    );
}

#[test]
fn an_ordinary_failure_pauses_before_the_retry() {
    let (f, en, _d) = setup();
    f.w().claude_fail = true;
    en.review_one(&f.pr());
    let x = e(&en);
    assert!(
        x.waiting() && x.retry_at > util::now() + 30.0,
        "retries after a pause"
    );
    assert_eq!(
        en.collect_todo().unwrap().len(),
        0,
        "not picked up while it waits"
    );
}

#[test]
fn out_of_quota_waits_without_using_up_attempts() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.claude_fail = true;
        w.fail_msg =
            "Claude returned an error: \"Claude AI usage limit reached|9999999999\"".into();
        w.requested = vec![("o/r".into(), 1)];
    }
    for _ in 0..4 {
        en.review_one(&f.pr());
    }
    let x = e(&en);
    assert_eq!(
        (x.status.as_str(), x.attempts, x.waits),
        ("retry", 0, 4),
        "never gives up on a quota"
    );
    assert!(
        x.waiting() && x.retry_at <= util::now() + 86400.0 + 1.0,
        "waits, at most a day"
    );
    assert_eq!(x.note.as_ref().unwrap().kind, "wait");
    assert!(f.w().posts.is_empty(), "nothing approved while it waits");
    assert_eq!(en.collect_todo().unwrap().len(), 0);

    // the time comes: picked up again, and a good review clears the wait
    en.store.with("o/r#1", |e| e.retry_at = util::now() - 1.0);
    assert_eq!(en.collect_todo().unwrap().len(), 1);
    f.w().claude_fail = false;
    en.review_one(&f.pr());
    let x = e(&en);
    assert_eq!(
        (x.status.as_str(), x.waits, x.note.unwrap().kind.as_str()),
        ("posted", 0, "comment")
    );
}

/// Seen in use: Claude Code's sign-in expired. Not this PR's fault: no attempts used up, no "needs you" card with the
/// raw English error, but a wait that says how to fix it, retried at least every half hour.
#[test]
fn a_signed_out_engine_waits_instead_of_failing_the_pr() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.claude_fail = true;
        w.fail_msg = "Claude returned an error: \"Failed to authenticate: OAuth session expired and could not be refreshed\"".into();
        w.requested = vec![("o/r".into(), 1)];
    }
    for _ in 0..4 {
        en.store.with("o/r#1", |e| e.retry_at = 0.0);
        en.review_one(&f.pr());
    }
    let x = e(&en);
    assert_eq!((x.status.as_str(), x.attempts, x.waits), ("retry", 0, 4));
    assert!(x.retry_at <= util::now() + crate::engine::SIGNIN_RETRY_MAX_S + 1.0);
    let note = x.note.unwrap();
    assert_eq!(note.kind, "wait");
    assert!(note.text.contains("/login"), "{}", note.text);
    assert!(f.w().posts.is_empty());

    // signed in again: the next try reviews it
    en.store.with("o/r#1", |e| e.retry_at = util::now() - 1.0);
    f.w().claude_fail = false;
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "posted");
}

#[test]
fn quota_backoff_doubles_up_to_six_hours() {
    use crate::engine::quota_backoff;
    assert_eq!(quota_backoff(1), 900.0);
    assert_eq!(quota_backoff(2), 1800.0);
    assert_eq!(quota_backoff(10), 6.0 * 3600.0);
    assert_eq!(quota_backoff(u32::MAX), 6.0 * 3600.0);
}

/// "Review" in the window on a PR whose review of this commit failed starts it over, once.
#[test]
fn reviewing_a_failed_pr_again_on_request() {
    let (f, en, dir) = setup();
    f.w().claude_fail = true;
    en.review_one(&f.pr());
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "failed");
    let track = dir.path().join("nod.db");
    let en2 = Engine {
        cfg: en.cfg.clone(),
        store: en.store.clone(),
        me: en.me.clone(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    let d = Daemon::with_db("github", en2, track.clone());
    queue(&track, crate::db::kind::TRACK, "o/r#1");
    d.poll_once().unwrap();
    assert_eq!(
        e(&en).status,
        "failed",
        "only following it does not review the same commit again"
    );
    queue(&track, crate::db::kind::TRACK, "o/r#1!");
    d.poll_once().unwrap();
    let x = e(&en);
    assert_eq!(
        (x.status.as_str(), x.attempts),
        ("queued", 0),
        "asked again: starts over"
    );
    let text = queued(&track, crate::db::kind::TRACK);
    assert!(
        text.contains("o/r#1") && !text.contains('!'),
        "once: {text}"
    );
}

// Real forge adapters and SQLite across restarts, with only the HTTP host simulated.
fn split_host(en: &mut Engine, gitlab: bool, failure: u16) -> crate::forge::http::fake::Fake {
    use crate::forge::{gitee::Gitee, gitlab::GitLab, http::fake};
    let patch = "@@ -0,0 +1,2 @@\n+x\n+y\n";
    let pr = json!({
        "iid":1, "state":"opened", "title":"t", "author":{"username":"alice"}, "sha":HEAD,
        "source_branch":"fix","target_branch":"main","web_url":"https://gitlab.test/o/r/-/merge_requests/1",
        "diff_refs":{"head_sha":HEAD,"start_sha":"base","base_sha":"base"},
        "changes_count":"1","head_pipeline":{"status":"success","sha":HEAD}
    });
    let approval = json!({"approved_by":[{"user":{"username":"me","id":123},"approved_at":"2026-01-10T12:00:00.000Z"}]});
    let pull = |accepted| {
        json!({
            "number":1, "state":"open","title":"t","html_url":"https://gitee.test/o/r/pulls/1",
            "user":{"login":"alice"},"head":{"sha":HEAD},"base":{"ref":"main"},
            "assignees":[{"login":"me","accept":accepted}]
        })
        .to_string()
    };
    let note = json!({"id":32,"html_url":"https://gitee.test/o/r/pulls/1#note_32"});
    let error = json!({"message":"upstream HTTP 400"}).to_string();
    let server = if gitlab {
        fake::serve(vec![
            (
                "GET /api/v4/user",
                200,
                json!({"username":"me"}).to_string(),
            ),
            (
                "GET /api/v4/projects/o%2Fr/merge_requests/1",
                200,
                pr.to_string(),
            ),
            (
                "GET /api/v4/projects/o%2Fr/merge_requests/1/diffs",
                200,
                json!([{"old_path":"a.py","new_path":"a.py","diff":patch}]).to_string(),
            ),
            (
                "GET /api/v4/projects/o%2Fr/merge_requests/1/notes",
                200,
                "[]".into(),
            ),
            (
                "GET /api/v4/projects/o%2Fr/merge_requests/1/approvals",
                200,
                json!({"approved_by":[]}).to_string(),
            ),
            (
                "GET /api/v4/projects/o%2Fr/merge_requests/1/approvals",
                200,
                approval.to_string(),
            ),
            (
                "POST /api/v4/projects/o%2Fr/merge_requests/1/approve",
                201,
                approval.to_string(),
            ),
            (
                "POST /api/v4/projects/o%2Fr/merge_requests/1/discussions",
                201,
                json!({"notes":[{"id":31}]}).to_string(),
            ),
            (
                "POST /api/v4/projects/o%2Fr/merge_requests/1/notes",
                failure,
                error,
            ),
            (
                "POST /api/v4/projects/o%2Fr/merge_requests/1/notes",
                201,
                note.to_string(),
            ),
            (
                "POST /api/v4/projects/o%2Fr/merge_requests/1/unapprove",
                201,
                "{}".into(),
            ),
        ])
    } else {
        let get = "GET /api/v5/repos/o/r/pulls/1";
        let post = "POST /api/v5/repos/o/r/pulls/1/comments";
        fake::serve(vec![
            ("GET /api/v5/user", 200, json!({"login":"me"}).to_string()),
            (get, 200, pull(false)),
            (get, 200, pull(false)),
            (get, 200, pull(false)),
            (get, 200, pull(false)),
            (get, 200, pull(true)),
            (
                "GET /api/v5/repos/o/r/commits/aaaaaaa1/check-runs",
                200,
                json!({"check_runs":[{"status":"completed","conclusion":"success"}]}).to_string(),
            ),
            (
                "GET /api/v5/repos/o/r/pulls/1/files",
                200,
                json!([{"filename":"a.py","status":"modified","patch":{"diff":patch}}]).to_string(),
            ),
            ("GET /api/v5/repos/o/r/pulls/1/comments", 200, "[]".into()),
            ("POST /api/v5/repos/o/r/pulls/1/review", 201, String::new()),
            (post, 201, json!({"id":31}).to_string()),
            (post, failure, error),
            (post, 201, note.to_string()),
        ])
    };
    en.forge = if gitlab {
        Arc::new(GitLab::new(&server.url, "test-token"))
    } else {
        Arc::new(Gitee::new(&server.url, "test-token"))
    };
    server
}

fn prepare_split(en: &Engine) {
    en.store.with("o/r#1", |entry| {
        entry.status = "reviewed".into();
        entry.sha = HEAD.into();
        entry.base_ref = "main".into();
        entry.verdict_sha = HEAD.into();
        entry.verdict = Some(minor());
        entry.rounds.push(Round {
            sha: HEAD.into(),
            findings: minor().findings,
            ..Default::default()
        });
    });
}

#[test]
fn delivery_attention_can_resume_or_close_without_fabricating_a_receipt() {
    for resume in [true, false] {
        let (f, engine, dir) = setup();
        let en = with_cfg(&engine, |cfg| cfg.review.max_attempts = 1);
        f.w().journal = true;
        f.w().verdict = Some(clean());
        f.w().lose_response = true;
        f.w().hide_receipt = true;
        en.review_one(&f.pr());
        let db = dir.path().join("nod.db");
        let conn = crate::db::connect(&db).unwrap();
        let snapshot = crate::db::view_version(&conn).unwrap();
        en.recover_deliveries().unwrap();
        assert_ne!(snapshot, crate::db::view_version(&conn).unwrap());
        let id: String = conn
            .query_row(
                "SELECT id FROM review_effects WHERE state='attention'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let daemon = Daemon::with_db("github", with_cfg(&en, |_| {}), db.clone());
        let kind = crate::db::kind::APPROVE;
        let action = if resume { "resume" } else { "handled" };
        queue(&db, kind, "delivery o/r#1 unknown handled");
        queue(&db, kind, &format!("delivery o/r#1 {id} {action}"));
        daemon.take_approvals();
        assert!(queued(&db, kind).is_empty());
        f.w().hide_receipt = false;
        en.recover_deliveries().unwrap();
        queue(&db, kind, &format!("delivery o/r#1 {id} resume"));
        daemon.take_approvals();
        assert_eq!(f.w().posts, ["APPROVE"]);
        let (state, confirmed): (String, bool) = conn
            .query_row(
                "SELECT state,receipt IS NOT NULL FROM review_effects",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, if resume { "sent" } else { "manual" });
        assert_eq!(confirmed, resume);
        assert_eq!(e(&en).approve_ids.contains(&1), resume);
        assert_eq!(e(&en).event.is_some(), resume);
    }
}

#[test]
fn delivery_split_restart_retries_only_the_refused_summary() {
    for gitlab in [true, false] {
        let (_f, engine, dir) = setup();
        let mut en = with_cfg(&engine, |_| {});
        let server = split_host(&mut en, gitlab, 429);
        prepare_split(&en);
        en.finish_safe("o/r#1");
        let before = e(&en);
        assert_eq!(
            before.status,
            "posted",
            "gitlab={gitlab} {:?} {:?}",
            before.error,
            server.seen.lock().unwrap()
        );
        assert_eq!(before.approve_ids.len(), 1);
        assert!(before.rounds[0].comments_pending);
        en.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
        assert!(e(&en).rounds[0].comments_pending);
        en.recover_deliveries().unwrap();
        en.recover_deliveries().unwrap();
        let done = e(&en);
        assert!(
            !done.rounds[0].comments_pending,
            "gitlab={gitlab} {:?}",
            server.seen.lock().unwrap()
        );
        assert_eq!(done.approve_ids, before.approve_ids);
        assert!((done.posted_at - before.posted_at).abs() < 0.001);
        assert_eq!(done.rounds[0].review_id, Some(before.approve_ids[0]));
        assert!(done.review_url.unwrap().ends_with("#note_32"));
        let requests = server.seen.lock().unwrap();
        let posts: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
        assert_eq!(posts.len(), 4, "{posts:?}");
        assert_eq!(
            posts
                .iter()
                .filter(|r| r.body.contains("part=line-0"))
                .count(),
            1
        );
        assert!(posts[2].body.contains("part=summary"));
        assert_eq!(posts[2].body, posts[3].body);
        let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
        let (state, intent): (String, String) = db
            .query_row("SELECT state,intent FROM review_effects", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(state, "sent");
        assert!(!intent.contains("test-token") && !intent.contains("<!--"));
    }
}

#[test]
fn delivery_split_server_error_is_not_permission_to_resend() {
    for gitlab in [true, false] {
        let (_f, engine, dir) = setup();
        let mut en = with_cfg(&engine, |cfg| cfg.review.max_attempts = 1);
        let server = split_host(&mut en, gitlab, 503);
        prepare_split(&en);
        en.finish_safe("o/r#1");
        en.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
        en.recover_deliveries().unwrap();
        assert!(e(&en).rounds[0].comments_pending);
        let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
        let state: String = db
            .query_row("SELECT state FROM review_effects", [], |row| row.get(0))
            .unwrap();
        assert_eq!(state, "attention");
        assert_eq!(
            server
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .count(),
            3
        );
    }
}

#[test]
fn delivery_split_direct_and_outage_approvals_can_finish_the_summary() {
    let _one = one_at_a_time();
    for direct in [true, false] {
        let (f, engine, dir) = setup();
        let mut en = with_cfg(&engine, |cfg| {
            cfg.review.max_attempts = 1;
            cfg.approve.always = vec![AlwaysRule {
                author: "alice".into(),
                ..Default::default()
            }];
        });
        let server = split_host(&mut en, true, 429);
        if direct {
            prepare_split(&en);
            en.direct_approve("o/r#1", HEAD);
        } else {
            f.w().claude_fail = true;
            en.review_one(&f.pr());
        }
        let before = e(&en);
        assert!(
            before.rounds.last().unwrap().comments_pending,
            "direct={direct} {:?} {:?}",
            before.error,
            server.seen.lock().unwrap()
        );
        assert_eq!(before.direct_approve_id.is_some(), direct);
        en.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
        en.recover_deliveries().unwrap();
        let done = e(&en);
        assert!(
            !done.rounds.last().unwrap().comments_pending,
            "direct={direct} {:?} {:?}",
            done.error,
            server.seen.lock().unwrap()
        );
        assert_eq!(done.direct_approve_id, before.direct_approve_id);
        assert_eq!(done.approve_ids, before.approve_ids);
        assert!(done.error.is_none() && done.action_msg.is_empty());
        assert_eq!(
            server
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.path.ends_with("/approve"))
                .count(),
            1
        );
    }
}

#[test]
fn delivery_split_new_merge_base_withdraws_only_our_gitlab_vote() {
    let (f, engine, _dir) = setup();
    let mut en = with_cfg(&engine, |_| {});
    let server = split_host(&mut en, true, 429);
    prepare_split(&en);
    f.w().merge_base = "base".into();
    en.store
        .with("o/r#1", |entry| entry.rounds[0].merge_base = "base".into());
    en.finish_safe("o/r#1");
    assert_eq!(e(&en).approve_ids.len(), 1);
    f.w().merge_base = "new-base".into();
    en.recover_deliveries().unwrap();
    let entry = e(&en);
    assert!(entry.approve_ids.is_empty());
    assert!(entry.rounds[0].withdrawn);
    let seen = server.seen.lock().unwrap();
    let posts: Vec<_> = seen.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(posts.len(), 4);
    assert!(posts[3].path.ends_with("/unapprove"));
}

#[test]
fn delivery_after_lost_response_recovers_only_the_original_vote_on_restart() {
    let (f, en, dir) = setup();
    f.w().journal = true;
    f.w().lose_response = true;
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "reviewed");
    let run = e(&en).run_id;
    assert!(!run.is_empty());
    let mut restarted = with_cfg(&en, |_| {});
    restarted.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
    restarted.finish_safe("o/r#1");
    restarted.finish_safe("o/r#1");
    let entry = e(&restarted);
    assert_eq!(entry.status, "posted");
    assert_eq!(entry.approve_ids, [1]);
    assert_eq!(entry.rounds[0].run_id, run);
    assert_eq!(entry.rounds[0].review_id, Some(1));
    assert_eq!(entry.rounds[0].event.as_deref(), Some("APPROVE"));
    assert_eq!(f.w().attempts.len(), 1);
    assert_eq!(f.w().lookups, 1);
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    let (state, intent): (String, String) = db
        .query_row("SELECT state, intent FROM review_effects", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(state, "sent");
    assert!(intent.contains(&run));
    assert!(!intent.contains("规则全部通过"));
}

#[test]
fn delivery_recovery_never_attributes_an_old_receipt_to_a_rerun() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().lose_response = true;
    en.review_one(&f.pr());
    let old = e(&en).run_id;
    en.store.with("o/r#1", |e| e.reset_for_rereview());
    f.w().hide_receipt = true;
    en.review_one(&f.pr());
    let new = e(&en).run_id;
    assert_ne!(new, old);
    assert_eq!(f.w().attempts.len(), 1);
    f.w().hide_receipt = false;
    en.finish_safe("o/r#1");
    let entry = e(&en);
    assert_eq!(entry.rounds[0].review_id, Some(1));
    assert_eq!(entry.rounds[1].review_id, None);
    assert_eq!(entry.rounds[1].run_id, new);
    assert_eq!(entry.event, None);
    assert_eq!(f.w().attempts.len(), 1);
}

#[test]
fn delivery_lost_early_comment_is_not_repeated_when_ci_finishes() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().lose_response = true;
    f.w().verdict = Some(minor());
    f.w().ci = "pending".into();
    en.review_one(&f.pr());
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    let entry = e(&en);
    assert_eq!(entry.status, "posted");
    assert_eq!(entry.rounds[0].comment_id, Some(1));
    assert_eq!(entry.rounds[0].review_id, Some(2));
    assert_eq!(f.w().posts, ["COMMENT", "APPROVE"]);
    assert!(f.w().bodies[1].get("comments").is_none());
}

#[test]
fn delivery_unknown_stops_on_missing_marker_or_changed_account() {
    for changed in [false, true] {
        let (f, en, _dir) = setup();
        let mut en = with_cfg(&en, |_| {});
        f.w().journal = true;
        f.w().lose_response = true;
        f.w().hide_receipt = true;
        en.review_one(&f.pr());
        if changed {
            en.me = "different".into();
        }
        en.finish_safe("o/r#1");
        assert_eq!(e(&en).status, "failed");
        assert!(e(&en).error.unwrap().contains("无法确认"));
        assert_eq!(f.w().attempts.len(), 1);
        assert_eq!(f.w().lookups, u32::from(!changed));
    }
}

#[test]
fn delivery_422_preserves_inline_findings_and_records_the_actual_event() {
    use crate::forge::Rejection;
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().verdict = Some(minor());
    f.w().rejected = vec![Rejection::InlineLocation, Rejection::Approval];
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.event.as_deref(), Some("COMMENT"));
    assert_eq!(entry.rounds[0].event, entry.event);
    assert!(entry.approve_ids.is_empty());
    assert_eq!(entry.reasons, ["approval_rejected"]);
    let w = f.w();
    assert_eq!(w.attempts.len(), 3);
    let marker = w.attempts[0]["body"]
        .as_str()
        .unwrap()
        .lines()
        .last()
        .unwrap();
    for body in &w.attempts[1..] {
        assert_eq!(body["comments"], json!([]));
        assert!(body["body"].as_str().unwrap().contains("a.py:1"));
        assert!(body["body"].as_str().unwrap().ends_with(marker));
    }
    assert_eq!(w.posts, ["COMMENT"]);
}

#[test]
fn delivery_reconciles_fallback_and_direct_votes_even_without_a_pending_verdict() {
    let _one = one_at_a_time();
    for direct in [false, true] {
        let (f, en, dir) = setup();
        let mut en = with_cfg(&en, |cfg| {
            cfg.review.max_attempts = 1;
            cfg.approve.always = vec![AlwaysRule {
                repo: "o/*".into(),
                ..Default::default()
            }];
        });
        f.w().journal = true;
        f.w().lose_response = true;
        if direct {
            en.store.with("o/r#1", |e| {
                e.sha = HEAD.into();
                e.status = "queued".into();
            });
            en.direct_approve("o/r#1", HEAD);
        } else {
            f.w().claude_fail = true;
            en.review_one(&f.pr());
        }
        assert_eq!(f.w().posts, ["APPROVE"]);
        assert!(e(&en).event.is_none());
        en.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
        en.recover_deliveries().unwrap();
        en.recover_deliveries().unwrap();
        let entry = e(&en);
        assert_eq!(entry.event.as_deref(), Some("APPROVE"));
        assert_eq!(entry.direct_approve_id, direct.then_some(1));
        assert_eq!(entry.approve_ids.contains(&1), !direct);
        assert_eq!(entry.rounds.last().unwrap().direct, direct);
        assert_eq!(f.w().attempts.len(), 1);
        assert_eq!(f.w().lookups, 1);
    }
}

#[test]
fn delivery_late_manual_vote_cannot_replace_a_newer_direct_approval() {
    let _one = one_at_a_time();
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().lose_response = true;
    en.store.with("o/r#1", |entry| {
        entry.sha = HEAD.into();
        entry.status = "queued".into();
    });
    en.direct_approve("o/r#1", HEAD);
    f.w().pr_head = "bbbbbbb2".into();
    en.store.with("o/r#1", |entry| {
        entry.reset_for_rereview();
        entry.sha = "bbbbbbb2".into();
    });
    en.direct_approve("o/r#1", "bbbbbbb2");
    en.recover_deliveries().unwrap();
    let entry = e(&en);
    assert_eq!(entry.direct_approve_id, Some(2));
    assert_eq!(entry.prior_direct_ids, [1]);
    assert_eq!(entry.status, "direct_approved");
    assert!(entry.approve_ids.is_empty());
    assert!(f.w().dismissed.is_empty());
}

#[test]
fn delivery_recovery_only_withdraws_the_specific_superseded_vote() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().lose_response = true;
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    f.w().pr_head = "bbbbbbb2".into();
    en.review_one(&f.pr());
    assert_eq!(e(&en).approve_ids, [2]);
    en.recover_deliveries().unwrap();
    assert_eq!(f.w().dismissed, [1]);
    let entry = e(&en);
    assert_eq!(entry.approve_ids, [2]);
    assert_eq!(entry.status, "posted");
    assert_eq!(entry.rounds[0].review_id, Some(1));
    assert!(entry.rounds[0].withdrawn);
    assert_eq!(entry.rounds[1].review_id, Some(2));
    assert!(!entry.rounds[1].withdrawn);
}

#[test]
fn delivery_confirmed_vote_does_not_repeat_when_the_same_head_is_reviewed_again() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().verdict = Some(clean());
    en.review_one(&f.pr());
    en.store.with("o/r#1", |e| e.reset_for_rereview());
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(f.w().attempts.len(), 1);
    assert_eq!(entry.approve_ids, [1]);
    assert!(entry.rounds[1].event.is_none());
    assert!(entry.error.unwrap().contains("未重复发布"));
}

#[test]
fn delivery_unclassified_422_is_not_retried_or_downgraded() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().rejected = vec![crate::forge::Rejection::Other];
    en.review_one(&f.pr());
    en.finish_safe("o/r#1");
    assert_eq!(e(&en).status, "failed");
    assert_eq!(f.w().attempts.len(), 1);
    assert!(f.w().posts.is_empty());
}

#[test]
fn delivery_revalidates_the_head_before_retrying_an_inline_rejection() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().rejected = vec![crate::forge::Rejection::InlineLocation];
    f.w().push_on_rejection = true;
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "stale");
    assert_eq!(f.w().attempts.len(), 1);
    assert!(f.w().posts.is_empty());
}

#[test]
fn delivery_retry_after_a_known_refusal_uses_the_normal_retry_path() {
    let (f, en, _dir) = setup();
    f.w().journal = true;
    f.w().rejected = vec![crate::forge::Rejection::RetryLater];
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "reviewed");
    en.finish_safe("o/r#1");
    assert_eq!(e(&en).status, "posted");
    assert_eq!(f.w().attempts.len(), 2);
    assert_eq!(f.w().posts, ["COMMENT"]);
    assert_eq!(f.w().lookups, 0);
}

#[test]
fn delivery_recovers_after_remote_success_and_a_local_commit_failure() {
    let (f, en, dir) = setup();
    f.w().journal = true;
    let path = dir.path().join("nod.db");
    let db = crate::db::connect(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_receipt BEFORE UPDATE ON review_effects
        WHEN new.state='sent' BEGIN SELECT RAISE(ABORT, 'receipt not saved'); END;",
    )
    .unwrap();
    en.review_one(&f.pr());
    assert!(e(&en).rounds[0].review_id.is_none());
    assert_eq!(f.w().posts, ["COMMENT"]);
    db.execute_batch("DROP TRIGGER reject_receipt").unwrap();
    let mut restarted = with_cfg(&en, |_| {});
    restarted.store = Arc::new(Store::open(Some(path), "github").unwrap());
    restarted.finish_safe("o/r#1");
    assert_eq!(e(&restarted).rounds[0].review_id, Some(1));
    assert_eq!(f.w().attempts.len(), 1);
    assert_eq!(f.w().lookups, 1);
}

#[test]
fn delivery_fails_closed_when_the_intent_cannot_be_saved() {
    let (f, en, dir) = setup();
    f.w().journal = true;
    let db = crate::db::connect(&dir.path().join("nod.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_delivery BEFORE INSERT ON review_effects
        BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
    )
    .unwrap();
    en.review_one(&f.pr());
    assert!(f.w().attempts.is_empty());
    assert_eq!(e(&en).status, "reviewed");
}

#[test]
fn post_failure_keeps_verdict_then_gives_up() {
    let (f, en, dir) = setup();
    f.w().post_fail = true;
    en.review_one(&f.pr());
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), dir.path().join("nod.db"));
    d.poll_once().unwrap();
    assert_eq!(
        (e(&en).status.as_str(), e(&en).post_attempts),
        ("reviewed", 1),
        "a failed post still waits before retrying"
    );
    en.store.with("o/r#1", |e| e.reviewed_at -= 301.0);
    d.poll_once().unwrap();
    assert_eq!(e(&en).status, "failed");
}

#[test]
fn enabling_strict_checks_during_ci_does_not_approve_an_old_verdict() {
    let (f, en, _dir) = setup();
    f.w().verdict = Some(clean());
    f.w().ci = "pending".into();
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    f.w().ci = "success".into();
    let strict = with_cfg(&en, |cfg| {
        cfg.review.orchestration.callers = crate::config::Callers::Required;
        cfg.approve.always = vec![AlwaysRule {
            author: "alice".into(),
            ..Default::default()
        }];
    });
    strict.finish_safe("o/r#1");
    assert_eq!(e(&strict).status, "failed");
    assert!(e(&strict).coverage_blocked && e(&strict).error.is_some());
    assert!(f.w().posts.is_empty());
}

#[test]
fn clean_waits_for_ci() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(minor());
        w.ci = "pending".into();
    }
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    // the comments go up at once; the approval waits for CI
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    let first = f.w().bodies[0]["body"].as_str().unwrap().to_string();
    assert!(
        first.contains("没有阻塞问题，CI 通过后 approve") && !first.contains("未 approve"),
        "{first}"
    );
    en.finish_safe("o/r#1"); // still pending: nothing new
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    assert_eq!(f.w().posts, vec!["COMMENT", "APPROVE"]);
    let approve = f.w().bodies[1].clone();
    assert!(
        approve.get("comments").is_none(),
        "the comments are not posted twice"
    );
    assert_eq!(
        (e(&en).status.as_str(), e(&en).approve_ids.as_slice()),
        ("posted", &[2u64][..])
    );
}

/// Nothing blocks and nothing to say: no "not approved" comment while CI runs, just one approval after it.
#[test]
fn clean_without_findings_posts_only_the_approval_after_ci() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(clean());
        w.ci = "pending".into();
    }
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    assert!(f.w().posts.is_empty());
    let updates = f.w().updates.len();
    en.finish_safe("o/r#1"); // still pending: no repeat notification either
    assert!(f.w().posts.is_empty());
    assert_eq!(f.w().updates.len(), updates);
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    let body = f.w().bodies[0]["body"].as_str().unwrap().to_string();
    assert!(body.contains("结论：Approve"), "{body}");
}

/// Only issues raised before (a busy PR, commit after commit): no review of their own while CI runs; they go once,
/// folded, with the approval.
#[test]
fn issues_raised_before_wait_for_the_approval_instead_of_a_review_of_their_own() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        let mut v = minor();
        for x in &mut v.findings {
            x.title = format!("{}（已有评论提过）", x.title);
        }
        w.verdict = Some(v);
        w.ci = "pending".into();
    }
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    assert!(f.w().posts.is_empty());
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    let b = f.w().bodies[0].clone();
    let body = b["body"].as_str().unwrap();
    assert!(body.contains("<details>"), "{body}");
    assert!(b["comments"].as_array().is_none_or(|c| c.is_empty()), "{b}");
}

#[test]
fn ci_failing_after_the_comments_says_why_without_repeating_them() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(minor());
        w.ci = "pending".into();
    }
    en.review_one(&f.pr());
    f.w().ci = "failure".into();
    en.finish_safe("o/r#1");
    assert_eq!(f.w().posts, vec!["COMMENT", "COMMENT"]);
    let last = f.w().bodies[1]["body"].as_str().unwrap().to_string();
    assert!(
        last.contains("未 approve") && f.w().bodies[1].get("comments").is_none(),
        "{last}"
    );
}

#[test]
fn no_ci_waits_from_when_the_commit_was_seen_and_not_in_a_repo_without_ci() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(clean());
        w.ci = "none".into();
    }
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    assert!(e(&en).ci_deadline > util::now());
    // seen more than the grace ago (the review itself took most of it): approve now
    en.store
        .with("o/r#1", |e| e.queued_at = util::now() - 11.0 * 60.0);
    en.finish_safe("o/r#1");
    assert_eq!(f.w().posts, vec!["APPROVE"]);

    // a second PR in the same repository: it had no CI before, so no wait
    let (f2, en2, _d2) = setup();
    {
        let mut w = f2.w();
        w.verdict = Some(clean());
        w.ci = "none".into();
    }
    en2.store.with("o/r#9", |e| {
        e.status = "posted".into();
        e.last_pr_status = Some(PrStatus {
            ci: "none".into(),
            ..Default::default()
        });
    });
    en2.review_one(&f2.pr());
    assert_eq!(f2.w().posts, vec!["APPROVE"]);
}

#[test]
fn direct_approval_after_posted_comment_only_sends_the_decision() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    f.w().verdict = Some(bad());
    en.review_one(&f.pr());
    assert_eq!(e(&en).event.as_deref(), Some("COMMENT"));
    en.direct_approve("o/r#1", HEAD);
    en.direct_approve("o/r#1", HEAD);
    assert_eq!(
        e(&en).rounds.last().unwrap().findings[0].status,
        "accepted_risk"
    );
    let w = f.w();
    assert_eq!(w.bodies.len(), 2);
    assert_eq!(w.bodies[1]["event"], "APPROVE");
    assert!(w.bodies[1].get("comments").is_none());
    assert!(!w.bodies[1]["body"]
        .as_str()
        .unwrap()
        .contains(&bad().summary));
}

#[test]
fn approving_directly_keeps_the_findings() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    f.w().ci = "pending".into();
    f.w().verdict = Some(Verdict {
        approve_recommended: false,
        ..bad()
    });
    // reviewed, comments not yet posted (e.g. a rule still blocks): the approval carries them
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.verdict_sha = HEAD.into();
        e.verdict = Some(bad());
        e.status = "reviewed".into();
    });
    en.direct_approve("o/r#1", HEAD);
    let b = f.w().bodies[0].clone();
    assert_eq!(b["event"], "APPROVE");
    assert!(b["body"].as_str().unwrap().contains("由本人直接通过"));
    assert!(!b["comments"].as_array().unwrap().is_empty(), "{b}");

    // comments already up: the approval alone
    let (f2, en2, _d2) = setup();
    en2.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.verdict_sha = HEAD.into();
        e.comment_sha = HEAD.into();
        e.verdict = Some(bad());
        e.status = "awaiting_ci".into();
    });
    en2.direct_approve("o/r#1", HEAD);
    assert!(f2.w().bodies[0].get("comments").is_none());
}

#[test]
fn merged_while_waiting_for_ci_does_not_claim_ci_blocked_it() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(minor());
        w.ci = "pending".into();
    }
    en.review_one(&f.pr());
    assert_eq!(e(&en).reasons, vec!["ci_pending"]);
    f.w().pr_state = "merged".into();
    en.finish_safe("o/r#1");
    assert_eq!(
        f.w().posts,
        vec!["COMMENT"],
        "only the comments posted while waiting"
    );
    assert_eq!(e(&en).status, "closed");
    assert_eq!(e(&en).reasons, vec!["closed_while_waiting"]);
}

/// Merged while the new commit was being reviewed: the record says the verdict never went up, instead of nothing.
#[test]
fn merged_during_the_review_says_the_verdict_was_not_posted() {
    let (f, en, _d) = setup();
    f.w().verdict = Some(clean());
    f.w().pr_state = "merged".into();
    en.review_one(&f.pr());
    assert!(f.w().posts.is_empty());
    assert_eq!(
        (e(&en).status.as_str(), e(&en).reasons.as_slice()),
        ("closed", &["closed_before_posting".to_string()][..])
    );
}

#[test]
fn closing_keeps_reasons_of_a_posted_review() {
    let mut x = Entry {
        status: "posted".into(),
        event: Some("COMMENT".into()),
        reasons: vec!["high".into()],
        ..Default::default()
    };
    x.mark_closed();
    assert_eq!(
        (x.status.as_str(), x.reasons.clone()),
        ("closed", vec!["high".to_string()])
    );
    let mut y = Entry {
        status: "reviewed".into(),
        reasons: vec!["ci_failed".into()],
        ..Default::default()
    };
    y.mark_closed();
    assert!(y.reasons.is_empty());
}

#[test]
fn new_commit_during_review_discards_verdict() {
    let (f, en, _d) = setup();
    let pr = f.pr();
    f.w().pr_head = "bbbbbbb2".into();
    en.review_one(&pr);
    assert_eq!(e(&en).status, "stale");
    assert!(f.w().posts.is_empty());
}

#[test]
fn secret_in_review_is_blocked() {
    let (f, en, _d) = setup();
    let mut v = bad();
    v.summary = format!("token gho_{}", "a".repeat(36));
    f.w().verdict = Some(v);
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "failed");
    assert!(f.w().posts.is_empty());
}

#[test]
fn delivery_gitea_forbidden_withdrawal_keeps_the_warning_and_vote() {
    use crate::forge::{gitea::Gitea, http::fake};
    let (_f, engine, _dir) = setup();
    let mut en = with_cfg(&engine, |_| {});
    let server = fake::serve(vec![
        ("GET /api/v1/user", 200, json!({"login":"me"}).to_string()),
        (
            "GET /api/v1/repos/o/r/pulls/1",
            200,
            json!({
                "number":1,"user":{"login":"alice"},"head":{"sha":HEAD},"base":{"ref":"main"},
                "title":"Fix", "state":"open", "html_url":"https://example.test/o/r/pulls/1"
            })
            .to_string(),
        ),
        (
            "GET /api/v1/repos/o/r/commits/aaaaaaa1/status",
            200,
            json!({"state":"failure","total_count":1}).to_string(),
        ),
        (
            "GET /api/v1/repos/o/r/pulls/1.diff",
            200,
            "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n@@ -0,0 +1 @@\n+x\n".into(),
        ),
        (
            "POST /api/v1/repos/o/r/pulls/1/reviews",
            200,
            json!({"id":11,"state":"COMMENT","commit_id":HEAD}).to_string(),
        ),
        (
            "GET /api/v1/repos/o/r/pulls/1/reviews",
            200,
            json!([{"state":"APPROVED","id":7},{"state":"APPROVED","id":8}]).to_string(),
        ),
        (
            "POST /api/v1/repos/o/r/pulls/1/reviews/7/dismissals",
            403,
            "{}".into(),
        ),
    ]);
    en.forge = Arc::new(Gitea::new(&server.url, "test-token"));
    prepare_split(&en);
    en.store.with("o/r#1", |entry| entry.approve_ids = vec![7]);
    en.finish_safe("o/r#1");
    let entry = e(&en);
    assert_eq!(entry.event.as_deref(), Some("COMMENT"));
    assert_eq!(entry.approve_ids, [7]);
    assert!(entry.earlier_approval_counts());
    assert!(entry
        .note
        .unwrap()
        .text
        .contains(&crate::i18n::t(&en.cfg.language, "note.withdraw_failed")));
    let seen = server.seen.lock().unwrap();
    let dismissed: Vec<_> = seen
        .iter()
        .filter(|r| r.path.ends_with("/dismissals"))
        .collect();
    assert_eq!(dismissed.len(), 1);
    assert!(dismissed[0].path.ends_with("/7/dismissals"));
}

#[test]
fn withdraws_only_own_earlier_approval() {
    let (f, en, _d) = setup();
    en.store.with("o/r#1", |e| e.approve_ids = vec![7]);
    f.w().reviews = vec![(7, "APPROVED".into()), (8, "APPROVED".into())];
    en.review_one(&f.pr());
    assert_eq!(f.w().dismissed, vec![7]);
    assert!(e(&en).approve_ids.is_empty());
}

#[test]
fn collect_todo_and_rereview() {
    let (f, en, _d) = setup();
    f.w().requested = vec![("o/r".into(), 1)];
    assert_eq!(en.collect_todo().unwrap().len(), 1);
    en.review_one(&f.pr());
    assert!(en.collect_todo().unwrap().is_empty()); // same commit: not again
    {
        let mut w = f.w();
        w.pr_head = "ccccccc3".into();
        w.requested.clear();
    }
    assert_eq!(en.collect_todo().unwrap()[0].head, "ccccccc3"); // new commit: again
}

/// Comments posted while waiting for CI, then a new commit: GitHub has dropped the review request and nothing was
/// "posted" yet, but the new commit is still picked up on the next poll.
#[test]
fn stale_after_comments_is_rereviewed() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(minor());
        w.ci = "pending".into();
        w.requested.clear();
    }
    en.review_one(&f.pr());
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    f.w().pr_head = "ccccccc3".into();
    en.finish_safe("o/r#1");
    assert_eq!(e(&en).status, "stale");
    assert_eq!(e(&en).posted_at, 0.0);
    let todo = en.collect_todo().unwrap();
    assert_eq!(todo.len(), 1);
    assert_eq!(todo[0].head, "ccccccc3");
    en.review_one(&todo[0]);
    assert!(en.collect_todo().unwrap().is_empty()); // same commit: not again
}

#[test]
fn draft_is_skipped_without_losing_state() {
    let (f, en, _d) = setup();
    en.review_one(&f.pr());
    {
        let mut w = f.w();
        w.pr_head = "d2".into();
        w.pr_draft = true;
    }
    assert!(en.collect_todo().unwrap().is_empty());
    assert_eq!(e(&en).status, "posted");
    f.w().pr_draft = false;
    assert_eq!(en.collect_todo().unwrap()[0].head, "d2");
}

#[test]
fn deny_list() {
    let (f, en, _d) = setup();
    f.w().requested = vec![("o/r".into(), 1)];
    let mut cfg = en.cfg.clone();
    cfg.scope.exclude_repos = vec!["O/*".into()];
    let en2 = Engine {
        cfg,
        store: en.store.clone(),
        me: "me".into(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    assert!(en2.collect_todo().unwrap().is_empty());
}

// ---------------------------------------------------------------- daemon: "Approve now"

fn daemon(en: &Arc<Engine>) -> Arc<Daemon> {
    let en2 = Engine {
        cfg: en.cfg.clone(),
        store: en.store.clone(),
        me: en.me.clone(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    let d = Daemon::for_account("github", en2);
    d.start_worker();
    d
}

fn click(d: &Arc<Daemon>, who: &str) -> Result<Option<Value>> {
    d.on_action(
        json!({"action": "approve", "key": "o/r#1", "sha": HEAD}),
        ClickIds {
            open_id: who.into(),
            ..Default::default()
        },
    )
}

#[test]
fn click_during_checkout_stops_review() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    let en = Arc::new(with_cfg(&en, |cfg| cfg.review.progress_comment = true));
    f.w().checkout_delay_ms = 1000;
    let d = daemon(&en);
    d.enqueue(f.pr());
    wait_for(|| e(&en).status == "reviewing");
    click(&d, "me-id").unwrap();
    thread::sleep(Duration::from_millis(2000));
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    assert_eq!(e(&en).status, "direct_approved");
    assert!(f.w().progress.last().unwrap().1.contains("直接通过"));
}

#[test]
fn click_while_claude_runs_kills_it() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    f.w().claude_proc = true;
    let d = daemon(&en);
    d.enqueue(f.pr());
    wait_for(|| util::abort_target_exists(&en.store.run_key("o/r#1", &e(&en).sha)));
    assert!(util::abort_target_exists(
        &en.store.run_key("o/r#1", &e(&en).sha)
    ));
    let start = Instant::now();
    click(&d, "me-id").unwrap();
    wait_for(|| {
        e(&en).status == "direct_approved"
            && !util::abort_target_exists(&en.store.run_key("o/r#1", &e(&en).sha))
    });
    thread::sleep(Duration::from_millis(300));
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "the 20 s child was not killed"
    );
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    assert!(e(&en).aborted_review);
}

#[test]
fn double_click_approves_once() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "posted".into();
    });
    let d = daemon(&en);
    assert_eq!(click(&d, "me-id").unwrap(), Some(json!({"busy": true})));
    click(&d, "me-id").unwrap();
    thread::sleep(Duration::from_millis(500));
    assert_eq!(f.w().posts, vec!["APPROVE"]);
}

#[test]
fn failed_approve_lets_review_continue() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    f.w().post_fail = true;
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "queued".into();
    });
    let d = daemon(&en);
    click(&d, "me-id").unwrap();
    thread::sleep(Duration::from_millis(400));
    assert!(!e(&en).aborted);
    assert!(e(&en).action_msg.contains("失败"));
    f.w().post_fail = false;
    d.work_one(&f.pr());
    assert_eq!(f.w().posts, vec!["COMMENT"]);
}

#[test]
fn head_moved_or_own_pr_or_stranger_is_refused() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "posted".into();
    });
    let d = daemon(&en);
    assert!(click(&d, "someone-else").is_err());
    f.w().pr_head = "zzzzzzz9".into();
    click(&d, "me-id").unwrap();
    thread::sleep(Duration::from_millis(400));
    assert!(e(&en).action_msg.contains("zzzzzzz"));
    f.w().pr_head = HEAD.into();
    f.w().pr_author = "me".into();
    click(&d, "me-id").unwrap();
    thread::sleep(Duration::from_millis(400));
    assert!(f.w().posts.is_empty());
}

#[test]
fn awaiting_ci_and_click_do_not_interleave() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.base_ref = "main".into();
        e.push_round(Round {
            sha: HEAD.into(),
            base_ref: "main".into(),
            ..Default::default()
        });
        e.status = "awaiting_ci".into();
        e.verdict = Some(bad());
        e.reviewed_at = util::now() - 30.0;
    });
    f.w().post_delay_ms = 300;
    let d = daemon(&en);
    let en2 = en.clone();
    let t = thread::spawn(move || en2.finish_safe("o/r#1"));
    thread::sleep(Duration::from_millis(50));
    click(&d, "me-id").unwrap();
    t.join().unwrap();
    thread::sleep(Duration::from_millis(800));
    assert_eq!(f.w().posts, vec!["COMMENT", "APPROVE"]);
    assert_eq!(e(&en).status, "direct_approved");
}

#[test]
fn restart_requeues_unfinished() {
    let (f, en, _d) = setup();
    let en = Arc::new(with_cfg(&en, |cfg| cfg.review.progress_comment = true));
    f.w().progress_body = Some("before restart".into());
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "reviewing".into();
        e.pending_progress = Some(crate::record::PendingProgress {
            sha: HEAD.into(),
            start_text: "before restart".into(),
        });
    });
    let d = daemon(&en);
    d.requeue_unfinished();
    wait_for(|| e(&en).status == "posted" && e(&en).pending_progress.is_none());
    assert_eq!(f.w().posts, vec!["COMMENT"]);
    let progress = f.w().progress.clone();
    assert_eq!(progress.len(), 2);
    assert!(progress.iter().all(|(id, _)| *id == Some(42)));
}

#[test]
fn restart_repairs_an_interrupted_progress_edit_once_even_after_an_offline_poll() {
    let (f, en, dir) = setup();
    let en = with_cfg(&en, |cfg| cfg.review.progress_comment = true);
    f.w().progress_edit_fail = true;
    en.review_one(&f.pr());
    let db = dir.path().join("nod.db");
    let mut restarted = with_cfg(&en, |_| {});
    restarted.store = Arc::new(Store::open(Some(db.clone()), "github").unwrap());
    let d = Daemon::with_db("github", restarted, db.clone());
    d.requeue_unfinished();
    f.w().offline = true;
    d.poll_once().unwrap();
    assert_eq!(e(&d.engine).status, "posted");
    assert!(e(&d.engine).pending_progress.is_some());
    f.w().offline = false;
    f.w().progress_edit_fail = false;
    d.poll_once().unwrap();
    d.poll_once().unwrap();
    let w = f.w();
    assert_eq!(w.posts, ["COMMENT"]);
    assert_eq!(w.progress.len(), 3);
    assert_eq!(w.progress[2].0, Some(42));
    assert!(w.progress[2].1.contains("已发布"));
    let saved = Store::open(Some(db), "github")
        .unwrap()
        .get("o/r#1")
        .unwrap();
    assert!(saved.pending_progress.is_none());
}

#[test]
fn progress_recovery_skips_missing_or_changed_comments() {
    let (f, en, _d) = setup();
    let en = with_cfg(&en, |cfg| cfg.review.progress_comment = true);
    for body in [None, Some("edited after the crash".into())] {
        f.w().progress_body = body;
        en.store.with("o/r#1", |e| {
            e.sha = HEAD.into();
            e.status = "closed".into();
            e.pending_progress = Some(crate::record::PendingProgress {
                sha: HEAD.into(),
                start_text: "before restart".into(),
            });
        });
        en.recover_progress("o/r#1").unwrap();
        assert!(e(&en).pending_progress.is_none());
        assert!(f.w().progress.is_empty());
    }
}

/// Stop after saving a verdict and reopen the database just as a new worker would.
fn restart_with_verdict(en: &Engine, dir: &tempfile::TempDir, verdict: Verdict) -> Arc<Daemon> {
    let db = dir.path().join("nod.db");
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.verdict_sha = HEAD.into();
        e.verdict = Some(verdict);
        e.base_ref = "main".into();
        e.status = "reviewed".into();
        e.reviewed_at = util::now();
        e.attempts = 1;
        e.push_round(Round {
            sha: HEAD.into(),
            ..Default::default()
        });
    });
    en.store.try_save().unwrap();

    let mut restarted = with_cfg(en, |_| {});
    restarted.store = Arc::new(Store::open(Some(db.clone()), "github").unwrap());
    let d = Daemon::with_db("github", restarted, db);
    d.requeue_unfinished();
    d
}

#[test]
fn restart_posts_a_fresh_saved_verdict_once() {
    let (f, en, dir) = setup();
    let d = restart_with_verdict(&en, &dir, clean());
    d.poll_once().unwrap();
    assert_eq!(f.w().posts, ["APPROVE"]);
    d.poll_once().unwrap();
    assert_eq!(f.w().posts, ["APPROVE"]);
    assert!(f.w().since.is_empty());
    let saved = Store::open(Some(dir.path().join("nod.db")), "github")
        .unwrap()
        .get("o/r#1")
        .unwrap();
    assert_eq!(saved.status, "posted");
    assert_eq!(saved.attempts, 1);
    assert_eq!(saved.rounds.len(), 1);
    assert_eq!(saved.rounds[0].event.as_deref(), Some("APPROVE"));
}

#[test]
fn restart_rechecks_ci_before_approving_a_saved_verdict() {
    let (f, en, dir) = setup();
    f.w().ci = "pending".into();
    let d = restart_with_verdict(&en, &dir, minor());
    d.poll_once().unwrap();
    assert_eq!(e(&d.engine).status, "awaiting_ci");
    assert_eq!(f.w().posts, ["COMMENT"]);
    f.w().ci = "success".into();
    d.poll_once().unwrap();
    assert_eq!(f.w().posts, ["COMMENT", "APPROVE"]);
    assert!(f.w().since.is_empty());
}

#[test]
fn restart_discards_a_saved_verdict_after_a_push() {
    let (f, en, dir) = setup();
    f.w().pr_head = "bbbbbbb2".into();
    let d = restart_with_verdict(&en, &dir, clean());
    d.poll_once().unwrap();
    assert!(f.w().posts.is_empty());
    let next = e(&d.engine);
    assert_eq!(next.status, "queued");
    assert_eq!(next.sha, "bbbbbbb2");
    assert!(next.verdict.is_none());
}

/// A review cut off by a restart (quitting Nod, saving settings) does not use up an attempt: an engine error after the
/// restart still gets its retry.
#[test]
fn a_restart_mid_review_does_not_use_up_an_attempt() {
    let (f, en, _d) = setup();
    f.w().claude_fail = true;
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "reviewing".into();
        e.attempts = 1; // the run the restart cut off
    });
    let d = daemon(&en);
    d.requeue_unfinished();
    wait_for(|| e(&en).status == "retry");
    assert_eq!(
        (e(&en).status.as_str(), e(&en).attempts),
        ("retry", 1),
        "retries instead of giving up"
    );
}

/// Regression (found in review): a commit pushed while an older one is being reviewed must not receive the old
/// verdict. The old review's result is dropped and the new commit stays queued for its own review.
#[test]
fn new_commit_enqueued_during_review_is_not_approved_with_old_verdict() {
    let (f, en, _d) = setup();
    {
        let mut w = f.w();
        w.verdict = Some(clean());
        w.checkout_delay_ms = 600;
    }
    let d = Daemon::for_account(
        "github",
        Engine {
            cfg: en.cfg.clone(),
            store: en.store.clone(),
            me: en.me.clone(),
            forge: en.forge.clone(),
            reviewer: en.reviewer.clone(),
            notifier: en.notifier.clone(),
        },
    );
    let old = f.pr();
    let en2 = en.clone();
    let t = thread::spawn(move || en2.review_one(&old));
    thread::sleep(Duration::from_millis(200));
    f.w().pr_head = "bbbbbbb2".into(); // the poll thread sees a new commit while the old review runs
    d.enqueue(f.pr());
    t.join().unwrap();
    assert!(
        f.w().posts.is_empty(),
        "old verdict was posted: {:?}",
        f.w().posts
    );
    let st = e(&en);
    assert_eq!(
        (st.status.as_str(), st.sha.as_str()),
        ("queued", "bbbbbbb2")
    );
    assert!(st.verdict.is_none());
    // and the new commit, once reviewed, gets its own verdict
    d.work_one(&f.pr());
    assert_eq!(f.w().posts, vec!["APPROVE"]);
    assert_eq!(e(&en).verdict_sha, "bbbbbbb2");
}

#[test]
fn out_of_scope_verdict_is_not_posted() {
    let (f, en, _d) = setup();
    f.w().verdict = Some(clean());
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.verdict_sha = HEAD.into();
        e.status = "awaiting_ci".into();
        e.verdict = Some(clean());
    });
    let mut cfg = en.cfg.clone();
    cfg.scope.exclude_repos = vec!["o/r".into()];
    let en2 = Engine {
        cfg,
        store: en.store.clone(),
        me: "me".into(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    en2.finish_safe("o/r#1");
    assert!(f.w().posts.is_empty());
    assert_eq!(e(&en).status, "out_of_scope");
}

/// Regression: channels that keep their "already sent" mark in `extra` (desktop, robots, external plugins) must
/// not announce the same outcome again on every refresh.
#[test]
fn robot_channels_announce_an_outcome_once_across_refreshes() {
    use crate::forge::http::fake;
    let srv = fake::serve(vec![("POST /hook", 200, "ok".into())]);
    let (f, _en, dir) = setup();
    let mut cfg = Config::default();
    cfg.notify.slack.url = format!("{}/hook", srv.url);
    let engine = Engine {
        cfg: cfg.clone(),
        store: Arc::new(Store::open(Some(dir.path().join("nod2.db")), "github").unwrap()),
        me: "me".into(),
        forge: Arc::new(f.clone()),
        reviewer: Arc::new(f.clone()),
        notifier: Arc::new(crate::notify::robot::RobotNotifier::new(
            &cfg,
            crate::notify::robot::Kind::Slack,
        )),
    };
    engine.store.with("o/r#1", |e| {
        e.status = "posted".into();
        e.event = Some("COMMENT".into());
        e.sha = HEAD.into();
        e.title = "t".into();
    });
    for _ in 0..3 {
        engine.refresh("o/r#1", None, false);
    }
    assert_eq!(
        srv.seen.lock().unwrap().len(),
        1,
        "sent once, not once per refresh"
    );
}

/// Regression (code review): after a restart, an entry that could not be re-queued (draft, or the code host was
/// unreachable) stayed "queued", which counts as handled for its commit, so the PR was never reviewed until a new push.
#[test]
fn restart_does_not_strand_entries_that_cannot_be_requeued() {
    let (f, en, _d) = setup();
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "queued".into();
    });
    f.w().pr_draft = true;
    f.w().requested = vec![("o/r".into(), 1)];
    let d = daemon(&en);
    d.requeue_unfinished();
    assert_ne!(e(&en).status, "queued");
    // ready for review again: the next poll picks it up
    f.w().pr_draft = false;
    assert_eq!(en.collect_todo().unwrap().len(), 1);
}

/// Regression (code review): a dry run from the window checked out into the worker's worktree and deleted it.
#[test]
fn dry_runs_use_their_own_workspace() {
    let (f, _en, _d) = setup();
    let mut cfg = Config::default();
    let real = crate::daemon::workspace(&cfg, "github", Arc::new(f.clone()));
    cfg.dry_run = true;
    let dry = crate::daemon::workspace(&cfg, "github", Arc::new(f.clone()));
    assert_ne!(real.root, dry.root);
}

/// Regression (review of the fix): a PR reviewed before and waiting for its new commit, or one only tracked by hand,
/// must also come back after a restart that could not re-queue it (code host unreachable at sign-in, or a draft).
#[test]
fn restart_keeps_reviewed_and_tracked_prs_coming_back() {
    let (f, en, dir) = setup();
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "queued".into();
        e.posted_at = util::now(); // reviewed before: no longer "requested", found again as a recent review
    });
    f.w().pr_draft = true;
    f.w().requested = vec![];
    let d = daemon(&en);
    d.requeue_unfinished();
    f.w().pr_draft = false;
    assert_eq!(en.collect_todo().unwrap().len(), 1, "recalled");

    // tracked by hand only
    en.store.with("o/r#1", |e| {
        e.status = "queued".into();
        e.posted_at = 0.0;
    });
    f.w().pr_draft = true;
    let track = dir.path().join("nod.db");
    queue(&track, crate::db::kind::TRACK, "o/r#1");
    let en2 = Engine {
        cfg: en.cfg.clone(),
        store: en.store.clone(),
        me: en.me.clone(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    let d2 = Daemon::with_db("github", en2, track);
    d2.requeue_unfinished();
    f.w().pr_draft = false;
    d2.poll_once().unwrap();
    assert_eq!(e(&en).status, "queued", "tracked PR is queued again");
}

/// Regression (code review): the poll rewrote the tracked list with the lines it had read, so a PR the window handed
/// over while the lookups ran was lost. Now every tracked PR that is still open stays queued, once.
#[test]
fn tracking_a_pr_during_a_poll_is_not_lost() {
    let (f, en, dir) = setup();
    f.w().pr_head = "bbbbbbb2".into();
    let track = dir.path().join("nod.db");
    let en2 = Engine {
        cfg: en.cfg.clone(),
        store: en.store.clone(),
        me: en.me.clone(),
        forge: en.forge.clone(),
        reviewer: en.reviewer.clone(),
        notifier: en.notifier.clone(),
    };
    let d = Daemon::with_db("github", en2, track.clone());
    queue(&track, crate::db::kind::TRACK, "o/r#1");
    queue(&track, crate::db::kind::TRACK, "o/r#2");
    queue(&track, crate::db::kind::TRACK, "o/r#1!");
    d.poll_once().unwrap();
    let text = queued(&track, crate::db::kind::TRACK);
    assert_eq!(
        text,
        "o/r#1
o/r#2"
    );
}

#[test]
fn interrupted_approval_keeps_later_requests() {
    let _one = one_at_a_time();
    let (forge, engine, dir) = setup();
    engine.review_one(&forge.pr());
    let db = dir.path().join("nod.db");
    let daemon = Daemon::with_db("github", with_cfg(&engine, |_| {}), db.clone());
    let kind = crate::db::kind::APPROVE;
    queue(&db, kind, &format!("inflight o/r#1 {HEAD}"));
    queue(&db, kind, &format!("o/r#1 {HEAD}"));
    daemon.take_approvals();
    assert_eq!(forge.w().posts, vec!["COMMENT", "APPROVE"]);
    assert!(queued(&db, kind).is_empty());
}

#[test]
fn offline_tracking_preserves_review_options() {
    let _one = one_at_a_time();
    let (forge, engine, dir) = setup();
    let db = dir.path().join("nod.db");
    let daemon = Daemon::with_db("github", with_cfg(&engine, |_| {}), db.clone());
    let request = "o/r#1!!~kimi~6162";
    queue(&db, crate::db::kind::TRACK, request);
    forge.w().offline = true;
    daemon.poll_once().unwrap();
    assert_eq!(queued(&db, crate::db::kind::TRACK), request);
}

#[test]
fn failed_review_respects_dry_run_and_new_head() {
    let (forge, engine, _dir) = setup();
    forge.w().claude_fail = true;
    let configured = with_cfg(&engine, |cfg| {
        cfg.review.max_attempts = 1;
        cfg.approve.always = vec![AlwaysRule {
            repo: "o/*".into(),
            ..Default::default()
        }];
    });
    let original = forge.pr();
    with_cfg(&engine, |cfg| {
        *cfg = configured.cfg.clone();
        cfg.dry_run = true;
    })
    .review_one(&original);
    assert!(forge.w().posts.is_empty());
    forge.w().pr_head = "bbbbbbb2".into();
    configured.review_one(&original);
    assert!(forge.w().posts.is_empty());
    forge.w().pr_draft = true;
    configured.direct_approve("o/r#1", "bbbbbbb2");
    assert!(forge.w().posts.is_empty());
}

#[test]
fn busy_review_keeps_explicit_request() {
    let (forge, engine, dir) = setup();
    let db = dir.path().join("nod.db");
    let daemon = Daemon::with_db("github", with_cfg(&engine, |_| {}), db.clone());
    daemon.enqueue(forge.pr());
    queue(&db, crate::db::kind::TRACK, "o/r#1!!");
    daemon.poll_once().unwrap();
    assert_eq!(queued(&db, crate::db::kind::TRACK), "o/r#1!!");
}

#[test]
fn recovery_requires_durable_record() {
    let (_forge, engine, dir) = setup();
    let db = dir.path().join("nod.db");
    let daemon = Daemon::with_db("github", with_cfg(&engine, |_| {}), db.clone());
    let conn = crate::db::open_at(&db).unwrap();
    let kind = crate::db::kind::APPROVE;
    queue(&db, kind, "inflight withdraw o/r#1");
    conn.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON prs BEGIN SELECT RAISE(FAIL, 'offline'); END;",
    )
    .unwrap();
    daemon.take_approvals();
    assert_eq!(crate::db::pending(&conn, "github", kind).unwrap().len(), 1);
    conn.execute_batch("DROP TRIGGER refuse").unwrap();
    daemon.take_approvals();
    assert!(crate::db::pending(&conn, "github", kind)
        .unwrap()
        .is_empty());
    let reopened = Store::open(Some(db), "github").unwrap();
    assert!(!reopened.get("o/r#1").unwrap().action_msg.is_empty());
    assert_ne!(
        reopened.run_key("o/r#1", HEAD),
        Store::open(None, "other").unwrap().run_key("o/r#1", HEAD)
    );
}

/// Queue a line for the "github" account's worker in a test database.
fn queue(db: &std::path::Path, kind: &str, line: &str) {
    let c = crate::db::open_at(db).unwrap();
    crate::db::push(&c, "github", kind, &[line.to_string()]).unwrap();
}

/// What is queued for the "github" account (taken).
fn queued(db: &std::path::Path, kind: &str) -> String {
    let mut c = crate::db::open_at(db).unwrap();
    crate::db::take(&mut c, "github", kind).unwrap().join(
        "
",
    )
}

/// Regression: the poll read a PR as "reviewed" just before its verdict went up, then
/// queued the same commit again, so every PR was reviewed (and approved) twice.
#[test]
fn a_commit_reviewed_meanwhile_is_not_queued_again() {
    let (f, en, _d) = setup();
    f.w().requested = vec![("o/r".into(), 1)];
    en.store.with("o/r#1", |e| {
        e.sha = HEAD.into();
        e.status = "reviewed".into();
        e.reviewed_at = util::now();
    });
    assert!(en.collect_todo().unwrap().is_empty());
    let d = daemon(&en);
    for st in ["reviewed", "posted", "awaiting_ci"] {
        en.store.with("o/r#1", |e| e.status = st.into());
        assert!(!d.enqueue_new(f.pr()), "{st}: queued again");
        assert_eq!(e(&en).status, st);
    }
    en.store.with("o/r#1", |e| e.status = "retry".into());
    assert!(d.enqueue_new(f.pr()), "a retry is still picked up");
}

/// Several PRs are reviewed at the same time instead of one after another.
#[test]
fn prs_are_reviewed_side_by_side() {
    let (f, en, _d) = setup();
    f.w().checkout_delay_ms = 1500;
    let d = daemon(&en);
    let prs: Vec<Pr> = (1..=3)
        .map(|n| Pr {
            number: n,
            ..f.pr()
        })
        .collect();
    for p in &prs {
        d.enqueue(p.clone());
    }
    let all_reviewing = || {
        prs.iter().all(|p| {
            en.store
                .get(&p.key())
                .is_some_and(|e| e.status == "reviewing")
        })
    };
    wait_for(all_reviewing);
    assert!(all_reviewing(), "the three PRs did not run together");
}

/// A new commit stops the review of the previous one at once, instead of waiting for a result that is thrown away.
#[test]
fn cancellation_of_one_review_does_not_stop_a_rerun_at_the_same_commit() {
    let (_, en, _dir) = setup();
    let first = en.store.run_key_for("o/r#1", HEAD, "first");
    let second = en.store.run_key_for("o/r#1", HEAD, "second");
    let _first = util::track_in_process(&first);
    let _second = util::track_in_process(&second);
    assert!(util::abort(&first));
    assert!(util::stop_requested(&first));
    assert!(!util::stop_requested(&second));
}

#[test]
fn a_new_commit_stops_the_review_of_the_old_one() {
    let _one = one_at_a_time();
    let (f, en, _d) = setup();
    f.w().claude_proc = true;
    let d = daemon(&en);
    d.enqueue(f.pr());
    wait_for(|| util::abort_target_exists(&en.store.run_key("o/r#1", &e(&en).sha)));
    assert!(util::abort_target_exists(
        &en.store.run_key("o/r#1", &e(&en).sha)
    ));
    let start = Instant::now();
    f.w().pr_head = "bbbbbbb2".into();
    d.enqueue(f.pr());
    wait_for(|| {
        let x = e(&en);
        x.sha == "bbbbbbb2"
            && x.status == "reviewing"
            && util::abort_target_exists(&en.store.run_key("o/r#1", &e(&en).sha))
    });
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "the old commit's 20 s review was not stopped"
    );
    assert_eq!(e(&en).sha, "bbbbbbb2");
    util::abort(&en.store.run_key("o/r#1", &e(&en).sha)); // do not leave the second sleeper running
    wait_for(|| !util::abort_target_exists(&en.store.run_key("o/r#1", &e(&en).sha)));
}

/// An upgrade from a version that kept the Feishu card's ids on the record itself (state.json of 0.1.x, read into the
/// database): the next refresh updates the card already sent, never sends a second one, and the other channels'
/// "already sent" marks carry over too.
#[test]
fn an_old_record_keeps_updating_its_feishu_card() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("state.json"),
        r#"{"prs": {"o/r#1": {"status": "posted", "sha": "abc", "title": "Fix", "url": "https://github.com/o/r/pull/1",
            "author": "alice", "event": "APPROVE", "queued_at": 1.0,
            "message_id": "om_old", "chat_id": "oc_1", "card_sent_at": 1700000000.0, "card_sig": "stale",
            "webhook_sig": "w1", "system_sig": "approve:abc", "dingtalk_sig": "approve:abc"}}}"#,
    )
    .unwrap();
    let db = dir.path().join("nod.db");
    let mut c = crate::db::open_at(&db).unwrap();
    crate::db::import_from(&mut c, &dir.path().join("config.toml"), &data).unwrap();
    drop(c);

    let feishu = crate::forge::http::fake::serve(vec![
        (
            "POST /open-apis/auth/v3/tenant_access_token/internal",
            200,
            json!({"code": 0, "tenant_access_token": "t", "expire": 7200}).to_string(),
        ),
        (
            "PATCH /open-apis/im/v1/messages/om_old",
            200,
            json!({"code": 0}).to_string(),
        ),
        (
            "POST /open-apis/im/v1/messages",
            200,
            json!({"code": 0, "data": {"message_id": "om_new", "chat_id": "oc_1"}}).to_string(),
        ),
    ]);
    let mut cfg = Config::default();
    cfg.notify.feishu.app_id = "a".into();
    cfg.notify.feishu.app_secret = "s".into();
    cfg.notify.feishu.domain = feishu.url.clone();
    cfg.notify.feishu.recipient = "open_id:ou_me".into();
    let f = Fake(Arc::new(Mutex::new(World::default())));
    let engine = Engine {
        notifier: Arc::new(crate::notify::feishu::FeishuNotifier::new(&cfg, "me")),
        cfg,
        store: Arc::new(Store::open(Some(db.clone()), "github").unwrap()),
        me: "me".into(),
        forge: Arc::new(f.clone()),
        reviewer: Arc::new(f.clone()),
    };

    let before = engine.store.get("o/r#1").unwrap();
    assert_eq!(before.channels["feishu"]["message_id"], "om_old");
    assert_eq!(before.channels["system_sig"], "approve:abc");
    assert_eq!(before.channels["dingtalk_sig"], "approve:abc");
    assert_eq!(before.channels["webhook_sig"], "w1");
    assert!(!before.extra.contains_key("message_id") && !before.extra.contains_key("system_sig"));
    assert_eq!(engine.notifier.sent_at(&before.channels), 1700000000.0);
    assert!(engine.notifier.sent_message(&before.channels, "om_old"));

    assert!(engine.refresh("o/r#1", None, false));
    let seen: Vec<String> = feishu
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| format!("{} {}", s.method, s.path))
        .collect();
    assert!(
        seen.iter()
            .any(|s| s == "PATCH /open-apis/im/v1/messages/om_old"),
        "{seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|s| s.starts_with("POST /open-apis/im/v1/messages")),
        "{seen:?}"
    );

    // stored in the new shape: the card under its channel, nothing of it left on the record itself
    let after = Store::open(Some(db), "github")
        .unwrap()
        .get("o/r#1")
        .unwrap();
    assert_eq!(after.channels["feishu"]["message_id"], "om_old");
    assert_ne!(after.channels["feishu"]["sig"], "stale");
    let raw = serde_json::to_value(&after).unwrap();
    for old in [
        "message_id",
        "chat_id",
        "card_sent_at",
        "card_sig",
        "webhook_sig",
        "system_sig",
    ] {
        assert!(raw.get(old).is_none(), "{old} is still on the record");
    }
}

#[test]
fn retarget_while_waiting_for_ci_discards_old_verdict_and_requeues_same_head() {
    let (f, en, dir) = setup();
    f.w().ci = "pending".into();
    f.w().pr_base = "release".into();
    f.w().verdict = Some(minor());
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    assert_eq!(f.w().posts, ["COMMENT"]);
    f.w().pr_base = "main".into();
    f.w().ci = "success".into();
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), dir.path().join("nod.db"));
    d.poll_once().unwrap();
    let queued = e(&d.engine);
    assert_eq!(queued.status, "queued");
    assert_eq!(queued.base_ref, "main");
    assert!(queued.verdict.is_none() && queued.comment_sha.is_empty());
    assert_eq!(f.w().posts, ["COMMENT"]);
    f.w().verdict = Some(bad());
    d.work_one(&f.pr());
    assert_eq!(f.w().posts, ["COMMENT", "COMMENT"]);
    assert_eq!(f.w().since, vec![None, None]);
}

#[test]
fn retarget_after_post_and_before_worker_start_is_a_new_review() {
    let (f, en, dir) = setup();
    en.review_one(&f.pr());
    let old = f.pr();
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), dir.path().join("nod.db"));
    f.w().pr_base = "maintenance".into();
    let todo = en.collect_todo().unwrap();
    assert_eq!(todo.len(), 1);
    assert!(d.enqueue_new(todo[0].clone()));
    d.work_one(&old);
    assert_eq!(e(&en).status, "queued");
    d.work_one(&todo[0]);
    assert_eq!(f.w().posts, ["COMMENT", "COMMENT"]);
}

#[test]
fn base_tip_change_only_invalidates_a_different_merge_base() {
    for changed in [false, true] {
        let (f, en, _dir) = setup();
        f.w().pr_base_sha = "old".into();
        f.w().ci = "pending".into();
        f.w().verdict = Some(clean());
        en.review_one(&f.pr());
        f.w().pr_base_sha = "new".into();
        if changed {
            f.w().merge_base = "new-ancestor".into();
        }
        f.w().ci = "success".into();
        en.finish_safe("o/r#1");
        if changed {
            assert!(f.w().posts.is_empty());
            assert_eq!(e(&en).status, "stale");
            assert_eq!(en.collect_todo().unwrap().len(), 1);
        } else {
            assert_eq!(f.w().posts, ["APPROVE"]);
            assert!(en.collect_todo().unwrap().is_empty());
            f.w().pr_base_sha = "newer".into();
            f.w().merge_base = "another-ancestor".into();
            assert_eq!(en.collect_todo().unwrap().len(), 1);
        }
    }
}

#[test]
fn saved_verdict_without_target_cannot_approve_after_restart() {
    let (f, en, dir) = setup();
    let d = restart_with_verdict(&en, &dir, clean());
    d.engine.store.with("o/r#1", |e| e.base_ref.clear());
    d.poll_once().unwrap();
    assert!(f.w().posts.is_empty());
    assert_eq!(e(&d.engine).status, "queued");
}

#[test]
fn manual_coverage_keeps_text_findings_without_approval_or_retry() {
    let (f, en, _dir) = setup();
    let mut v = minor();
    v.meta.unseen = vec!["logo.png".into()];
    v.unable_reason = "Check logo.png manually".into();
    f.w().verdict = Some(v);
    f.w().requested = vec![("o/r".into(), 1)];
    en.review_one(&f.pr());
    let entry = e(&en);
    assert!(f.w().posts.is_empty());
    assert_eq!(entry.status, "failed");
    assert!(entry.error.as_ref().unwrap().contains("logo.png"));
    assert_eq!(entry.rounds[0].findings.len(), 1);
    assert!(entry.reviewed_before("new").is_none());
    assert!(en.collect_todo().unwrap().is_empty());
}

#[test]
fn a_known_coverage_failure_cannot_be_approved_as_an_engine_outage() {
    let (f, en, _dir) = setup();
    let en = with_cfg(&en, |c| {
        c.review.max_attempts = 1;
        c.approve.always = vec![AlwaysRule {
            repo: "o/*".into(),
            ..Default::default()
        }];
    });
    f.w().incomplete = true;
    en.review_one(&f.pr());
    assert!(f.w().posts.is_empty());
    assert_eq!(e(&en).status, "failed");
}

#[test]
fn retarget_during_ci_query_blocks_publication() {
    let (f, en, _dir) = setup();
    f.w().verdict = Some(clean());
    f.w().retarget_during_ci = true;
    en.review_one(&f.pr());
    assert!(f.w().posts.is_empty());
    assert_eq!(e(&en).status, "stale");
    assert_eq!(en.collect_todo().unwrap()[0].base, "release");
}

#[test]
fn audit_coverage_gap_survives_restart_before_an_unrelated_engine_failure() {
    let (f, en, dir) = setup();
    let mut en = with_cfg(&en, |c| {
        c.review.max_attempts = 2;
        c.approve.always = vec![AlwaysRule {
            repo: "o/*".into(),
            ..Default::default()
        }];
    });
    f.w().incomplete = true;
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "retry");
    en.store = Arc::new(Store::open(Some(dir.path().join("nod.db")), "github").unwrap());
    f.w().incomplete = false;
    f.w().claude_fail = true;
    en.review_one(&f.pr());
    assert!(
        f.w().posts.is_empty(),
        "the first attempt detected missing coverage"
    );
    assert_eq!(e(&en).status, "failed");
    f.w().pr_head = "bbbbbbb2".into();
    en.review_one(&f.pr());
    en.review_one(&f.pr());
    assert_eq!(
        f.w().posts,
        ["APPROVE"],
        "another commit starts with a clean slate"
    );
}

#[test]
fn audit_incomplete_review_still_follows_the_next_push_without_another_request() {
    let (f, en, _dir) = setup();
    let mut v = minor();
    v.meta.unseen.push("asset.bin".into());
    f.w().verdict = Some(v);
    en.review_one(&f.pr());
    assert!(en.collect_todo().unwrap().is_empty());
    f.w().pr_head = "bbbbbbb2".into();
    assert_eq!(en.collect_todo().unwrap().len(), 1);
}

#[test]
fn audit_stale_comments_never_ship_even_before_ci_passes() {
    for (verdict, ci) in [(bad(), "success"), (minor(), "pending")] {
        let (f, en, _dir) = setup();
        f.w().verdict = Some(verdict);
        f.w().ci = ci.into();
        f.w().retarget_during_ci = true;
        en.review_one(&f.pr());
        assert!(
            f.w().posts.is_empty(),
            "old diff must not receive a comment"
        );
        assert_eq!(e(&en).status, "stale");
        assert!(e(&en).comment_sha.is_empty());
    }
}

#[test]
fn audit_rechecks_merge_base_after_ci_even_with_an_unchanged_host_sha() {
    for sha in ["", "unchanged"] {
        for (verdict, ci) in [
            (clean(), "success"),
            (bad(), "success"),
            (minor(), "pending"),
        ] {
            let (f, en, _dir) = setup();
            f.w().pr_base_sha = sha.into();
            f.w().verdict = Some(verdict);
            f.w().ci = ci.into();
            f.w().change_ancestor_during_ci = true;
            en.review_one(&f.pr());
            assert!(f.w().posts.is_empty(), "the base moved during CI");
            assert_eq!(e(&en).status, "stale");
        }
    }
}

#[test]
fn checkout_and_publication_use_fetched_refs_despite_stale_host_metadata() {
    let (f, en, dir) = setup();
    let origin = dir.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&origin)
            .args([
                "-c",
                "user.name=Nod",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let commit = |name: &str| {
        std::fs::write(origin.join(name), name).unwrap();
        git(&["add", name]);
        git(&["commit", "-qm", name]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-q", "-b", "main"]);
    let base = commit("base");
    git(&["checkout", "-qb", "topic"]);
    let first = commit("first");
    let head = commit("second");
    git(&["update-ref", "refs/pull/1/head", &head]);
    git(&["checkout", "-q", "main"]);
    commit("unrelated");

    f.w().git_root = Some(dir.path().to_path_buf());
    f.w().pr_base_sha = base.clone();
    f.w().pr_head = first.clone();
    f.w().verdict = Some(clean());
    f.w().ci = "pending".into();
    // The PR ref moved ahead of the API. Never charge a model failure.
    en.review_one(&f.pr());
    let waiting = e(&en);
    assert!(waiting.waiting() && waiting.attempts == 0);
    assert!(waiting.rounds.is_empty() && waiting.error.is_none());

    // The API catches up on the head, but keeps its original base SHA.
    f.w().pr_head = head;
    f.w().requested.push(("o/r".into(), 1));
    let todo = en.collect_todo().unwrap();
    assert_eq!(todo.len(), 1, "the new head bypasses the old retry delay");
    en.review_one(&todo[0]);
    let reviewed = e(&en);
    assert_eq!(reviewed.status, "awaiting_ci", "{:?}", reviewed.error);
    assert_eq!(reviewed.rounds.last().unwrap().merge_base, base);
    assert_eq!(reviewed.attempts, 1);

    // Main incorporates only the first commit while CI runs.
    git(&["merge", "-q", "--no-edit", &first]);
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    assert!(f.w().posts.is_empty());
    assert_eq!(e(&en).status, "stale");
    assert_eq!(e(&en).attempts, 0);
    let todo = en.collect_todo().unwrap();
    assert_eq!(todo.len(), 1);
    en.review_one(&todo[0]);
    assert_eq!(e(&en).rounds.last().unwrap().merge_base, first);
    assert_eq!(f.w().posts, ["APPROVE"]);

    // A push after the next review must also block posting while the API lags.
    git(&["checkout", "-q", "topic"]);
    let next = commit("third");
    git(&["update-ref", "refs/pull/1/head", &next]);
    f.w().pr_head = next;
    f.w().ci = "pending".into();
    en.review_one(&f.pr());
    assert_eq!(e(&en).status, "awaiting_ci");
    let latest = commit("fourth");
    git(&["update-ref", "refs/pull/1/head", &latest]);
    f.w().ci = "success".into();
    en.finish_safe("o/r#1");
    assert_eq!(e(&en).status, "stale");
    assert_eq!(f.w().posts, ["APPROVE"]);
}

#[test]
fn audit_old_post_receipt_cannot_complete_a_newly_queued_commit() {
    let (f, en, dir) = setup();
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), dir.path().join("nod.db"));
    f.w().post_delay_ms = 350;
    f.w().verdict = Some(clean());
    let previous = f.pr();
    let worker = thread::spawn(move || en.review_one(&previous));
    wait_for(|| f.w().posting);
    assert!(f.w().posting);
    f.w().pr_head = "bbbbbbb2".into();
    let next = f.pr();
    d.enqueue(next.clone());
    worker.join().unwrap();
    let queued = e(&d.engine);
    assert_eq!(queued.sha, next.head);
    assert_eq!(queued.status, "queued");
    assert!(queued.event.is_none() && queued.verdict.is_none());
    assert_eq!(
        queued.approve_ids,
        [1],
        "preserve the previous approval for withdrawal"
    );
    f.w().verdict = Some(bad());
    f.w().post_delay_ms = 0;
    d.work_one(&next);
    assert_eq!(f.w().posts, ["APPROVE", "COMMENT"]);
}

#[test]
fn audit_coverage_hold_withdraws_only_prior_automatic_approval() {
    let (f, en, _dir) = setup();
    en.store.with("o/r#1", |e| {
        e.sha = "older".into();
        e.approve_ids = vec![7];
        e.direct_approve_id = Some(8);
    });
    f.w().reviews = vec![
        (7, "APPROVED".into()),
        (8, "APPROVED".into()),
        (9, "APPROVED".into()),
    ];
    let mut v = bad();
    v.meta.unseen.push("asset.bin".into());
    f.w().verdict = Some(v);
    en.review_one(&f.pr());
    assert!(f.w().posts.is_empty());
    assert_eq!(f.w().dismissed, [7]);
    assert_eq!(e(&en).direct_approve_id, Some(8));
}

#[test]
fn audit_push_during_worker_notification_preserves_the_new_queue_entry() {
    let (f, en, dir) = setup();
    let d = Daemon::with_db("github", with_cfg(&en, |_| {}), dir.path().join("nod.db"));
    let previous = f.pr();
    d.enqueue(previous.clone());
    let (started, wait) = std::sync::mpsc::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    f.w().pause_refresh = Some((started, paused));
    let queue = d.clone();
    let worker = thread::spawn(move || queue.work_one(&previous));
    wait.recv_timeout(Duration::from_secs(10)).unwrap();
    f.w().pr_head = "bbbbbbb2".into();
    let next = f.pr();
    d.enqueue(next.clone());
    resume.send(()).unwrap();
    worker.join().unwrap();
    let queued = e(&en);
    assert_eq!(queued.sha, next.head);
    assert_eq!(queued.status, "queued");
    assert!(
        f.w().since.is_empty(),
        "obsolete worker should stop before checkout"
    );
    d.work_one(&next);
    assert_eq!(f.w().posts, ["COMMENT"]);
}

#[test]
fn audit_coverage_hold_does_not_modify_reviews_in_a_dry_run() {
    let (f, en, _dir) = setup();
    let en = with_cfg(&en, |c| c.dry_run = true);
    en.store.with("o/r#1", |e| e.approve_ids = vec![7]);
    f.w().reviews = vec![(7, "APPROVED".into())];
    let mut v = bad();
    v.meta.unseen.push("asset.bin".into());
    f.w().verdict = Some(v);
    en.review_one(&f.pr());
    assert!(f.w().dismissed.is_empty());
    assert!(f.w().posts.is_empty());
}

#[test]
fn audit_coverage_paths_are_not_quota_messages() {
    let (f, en, _dir) = setup();
    let en = with_cfg(&en, |c| c.review.max_attempts = 1);
    f.w().incomplete = true;
    f.w().fail_msg = "incomplete review coverage, missing files: src/quota.rs".into();
    en.review_one(&f.pr());
    let entry = e(&en);
    assert_eq!(entry.status, "failed");
    assert_eq!(entry.attempts, 1);
    assert_eq!(entry.waits, 0);
    assert!(entry.coverage_blocked);
}

#[test]
fn repeated_automatic_pushes_wait_for_one_stable_head_without_spending_requests() {
    let (f, engine, dir) = setup();
    let d = Daemon::with_db(
        "github",
        with_cfg(&engine, |_| {}),
        dir.path().join("nod.db"),
    );
    let first = f.pr();
    d.enqueue(first.clone());
    f.w().pr_head = "bbbbbbbb".into();
    let second = f.pr();
    assert!(d.enqueue_new(second.clone()));
    let until = e(&engine).debounce_until;
    assert!(until > util::now());
    assert!(!d.enqueue_new(second.clone()));
    assert_eq!(e(&engine).debounce_until, until);
    f.w().pr_head = "cccccccc".into();
    assert!(d.enqueue_new(f.pr()));
    for pr in [first, second, f.pr()] {
        d.work_one(&pr);
    }
    assert!(f.w().asked.is_empty());
    d.requeue_unfinished();
    assert!(engine.collect_todo().unwrap().is_empty());
    engine
        .store
        .with("o/r#1", |e| e.debounce_until = util::now() - 1.);
    d.poll_once().unwrap();
    assert_eq!(e(&engine).debounce_until, 0.);
    d.work_one(&f.pr());
    assert_eq!(f.w().asked.len(), 1);
    assert_eq!(e(&engine).sha, "cccccccc");
}

#[test]
fn repeated_head_moved_stops_after_max_retries_and_handles_moved_or_closed_pr() {
    let (f, en, _dir) = setup();
    let pr = f.pr();
    f.w().head_moved = true;

    for expected_tries in 1..crate::engine::HEAD_MOVED_MAX_RETRIES {
        en.review_one(&pr);
        let entry = e(&en);
        assert_eq!(entry.status, "retry");
        assert_eq!(entry.head_moved_retries, expected_tries);
        assert_eq!(entry.attempts, 0);
        assert_eq!(entry.waits, 0);
        assert!(entry.error.is_none());
        en.store.with("o/r#1", |e| e.retry_at = 0.0);
    }

    en.review_one(&pr);
    let entry = e(&en);
    let expected_msg = crate::i18n::t(&en.cfg.language, "review.head_moved");
    assert_eq!(entry.status, "failed");
    assert_eq!(
        entry.head_moved_retries,
        crate::engine::HEAD_MOVED_MAX_RETRIES
    );
    assert_eq!(entry.attempts, 1);
    assert_eq!(entry.waits, 0);
    assert!(entry.coverage_blocked);
    assert_eq!(entry.error.as_deref(), Some(expected_msg.as_str()));
    assert_eq!(entry.rounds.len(), 1);
    assert_eq!(
        entry.rounds[0].error.as_deref(),
        Some(expected_msg.as_str())
    );

    // If the host metadata already moved, reset the consecutive counter and retry.
    en.store.with("o/r#1", |e| {
        e.reset_for_retry();
        e.head_moved_retries = 2;
    });
    f.w().pr_head = "bbbbbbbb".into();
    en.review_one(&pr);
    let entry = e(&en);
    assert_eq!(entry.status, "retry");
    assert_eq!(entry.head_moved_retries, 0);
    assert_eq!(entry.attempts, 0);
    assert!(entry.error.is_none());

    // If the PR closed while head changed during checkout, mark it closed.
    en.store.with("o/r#1", |e| e.retry_at = 0.0);
    f.w().pr_state = "closed".into();
    en.review_one(&pr);
    assert_eq!(e(&en).status, "closed");
}
