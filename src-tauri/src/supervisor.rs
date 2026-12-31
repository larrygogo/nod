//! Runs the worker child process: start, stop, restart after settings change, pause, and automatic restart with
//! back-off when it dies. Also computes the status shown in the tray and window.

use std::collections::VecDeque;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::forge::{is_network, is_rate_limited};
use crate::record::Entry;
use crate::review::TaskNote;
use crate::util::now;
use crate::{config, worker};

/// Called with (title, body, url) for each notification line the worker prints.
pub type OnNotify = Arc<dyn Fn(String, String, String) + Send + Sync>;

struct Running {
    child: Child,
    /// Closing it tells the worker to stop (it exits when stdin ends).
    stdin: Option<ChildStdin>,
    started: Instant,
    generation: u64,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    generation: u64,
    /// Why the last worker stopped on its own (shown until the next one runs fine).
    last_exit: Option<String>,
    failures: u32,
    retry_at: Option<Instant>,
    /// A start is on its way: the app just opened (the worker starts after the legacy clean-up) or a restart is
    /// stopping the old worker. Shown as "starting", not as an error.
    starting: bool,
}

pub struct Supervisor {
    inner: Mutex<Inner>,
    on_notify: OnNotify,
}

#[derive(Debug, Clone, Serialize, PartialEq, ts_rs::TS)]
pub struct Status {
    /// setup | paused | starting | idle | reviewing | error
    #[ts(type = "\"setup\" | \"paused\" | \"starting\" | \"idle\" | \"reviewing\" | \"error\"")]
    pub state: &'static str,
    /// For "error": a plain explanation, the technical detail, and what the fix button does (see doctor::FIX_*).
    pub title: Option<String>,
    pub error: Option<String>,
    pub action: Option<&'static str>,
    pub last_poll: f64,
    pub active: usize,
}

/// A plain explanation of a worker error, and the fix the window can offer.
#[cfg(test)]
pub fn explain(lang: &str, raw: &str) -> (String, Option<&'static str>) {
    explain_for(lang, raw, None)
}

/// Like [`explain`], knowing the kind of code host that failed ("github", "gitee", …) when the heartbeat says which
/// account it was. Without it, a sign-in error is attributed by its wording.
pub fn explain_for(lang: &str, raw: &str, kind: Option<&str>) -> (String, Option<&'static str>) {
    use crate::doctor::FIX_SETTINGS;
    let l = |zh: &str, en: &str| if lang == "en" { en } else { zh }.to_string();
    let r = raw.to_lowercase();
    if r.contains("another nod process") {
        (l("另一个 Nod 正在审查（可能是旧版命令行程序），这里先不重复审查", "Another Nod is already reviewing (perhaps the old command-line edition); this one waits"), None)
    } else if r.contains("configuration") || r.contains("must be") || r.contains("toml") {
        (
            l(
                "配置有误，请在设置里改正",
                "The settings are invalid; fix them in Settings",
            ),
            Some(FIX_SETTINGS),
        )
    } else if r.contains(crate::forge::github_auth::SIGNIN_REQUIRED)
        || (kind == Some("github")
            && (r.contains("401") || r.contains("unauthorized") || r.contains("bad credentials")))
    {
        (
            l(
                "GitHub 还没登录或登录已失效，请在「插件」里登录 GitHub",
                "Not signed in to GitHub, or the sign-in expired; sign in under Plugins",
            ),
            Some("plugins"),
        )
    } else if r.contains("401") || r.contains("unauthorized") || r.contains("bad credentials") {
        // a token-based code host (Gitee, Gitea, a third-party plugin): the fix is a new token
        (
            l(
                "代码平台的令牌无效或已过期，请在「插件」里重新填写",
                "A code host's token is invalid or expired; enter a new one under Plugins",
            ),
            Some("plugins"),
        )
    } else if is_rate_limited(raw) {
        (
            l(
                "GitHub 暂时限流（这个账号短时间内请求太多），Nod 按要求暂停一会儿，会自动继续",
                "GitHub is rate limiting this account for now (too many requests in a short time); Nod pauses as asked and carries on by itself",
            ),
            None,
        )
    } else if is_network(raw) {
        (
            l(
                "连不上 GitHub（网络或代理问题），会自动重试",
                "Cannot reach GitHub (network or proxy); retrying automatically",
            ),
            None,
        )
    } else if r.starts_with("no poll for") || r.starts_with("no successful poll") {
        (
            l(
                "有一阵子没能检查 GitHub 了",
                "GitHub has not been checked for a while",
            ),
            None,
        )
    } else {
        (l("后台审查出错了", "Reviewing ran into a problem"), None)
    }
}

pub fn paused() -> bool {
    crate::db::value("paused").as_deref() == Some("1")
}

fn set_paused_file(p: bool) {
    if let Err(e) = crate::db::set_value("paused", if p { "1" } else { "0" }) {
        crate::warn!("saving paused failed: {e:#}");
    }
}

pub fn configured() -> bool {
    crate::config_store::exists()
}

/// The worker's command line: this same program with the internal worker argument.
pub fn worker_command(args: &[&str]) -> Command {
    let exe = std::env::current_exe().unwrap_or_else(|_| "nod".into());
    let mut c = Command::new(exe);
    c.args(args);
    crate::util::hide(&mut c);
    c
}

impl Supervisor {
    pub fn new(on_notify: OnNotify) -> Arc<Supervisor> {
        let s = Arc::new(Supervisor {
            inner: Mutex::new(Inner {
                starting: true,
                ..Inner::default()
            }),
            on_notify,
        });
        let me = s.clone();
        thread::Builder::new()
            .name("supervisor".into())
            .spawn(move || loop {
                me.tick();
                thread::sleep(Duration::from_secs(1));
            })
            .unwrap();
        s
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start the worker if it should run and is not running.
    pub fn start(&self) {
        // Checked under the lock: `set_paused` writes the flag before it stops the worker (which takes the lock), so a
        // start racing with a pause either sees the flag or is stopped right after.
        let mut g = self.lock();
        g.starting = false;
        if !configured() || paused() || g.running.is_some() {
            return;
        }
        g.generation += 1;
        let generation = g.generation;
        let mut cmd = worker_command(&[worker::ARG_WORKER]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                crate::info!("worker started pid={}", child.id());
                let stdin = child.stdin.take();
                if let Some(out) = child.stdout.take() {
                    let cb = self.on_notify.clone();
                    thread::spawn(move || {
                        for line in crate::util::bounded_lines(out, 256 * 1024) {
                            let Ok(line) = line else { continue };
                            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                                if v["type"] == "notify" {
                                    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
                                    cb(s("title"), s("body"), s("url"));
                                }
                            }
                        }
                    });
                }
                if let Some(err) = child.stderr.take() {
                    let me_tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
                    let tail = me_tail.clone();
                    thread::spawn(move || {
                        for line in crate::util::bounded_lines(err, crate::util::LOG_LINE_LIMIT) {
                            let line = line.unwrap_or_else(|e| e.to_string());
                            let mut t = tail.lock().unwrap();
                            t.push_back(line);
                            if t.len() > 5 {
                                t.pop_front();
                            }
                        }
                        let text: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
                        STDERR_TAIL
                            .lock()
                            .unwrap()
                            .replace((generation, text.join("\n")));
                    });
                }
                g.running = Some(Running {
                    child,
                    stdin,
                    started: Instant::now(),
                    generation,
                });
                g.retry_at = None;
            }
            Err(e) => {
                g.last_exit = Some(format!("cannot start the worker: {e}"));
                g.failures += 1;
                g.retry_at = Some(Instant::now() + backoff(g.failures));
            }
        }
    }

    /// Stop the worker: close its stdin (it stops its reviews and exits), then kill it if it lingers.
    pub fn stop(&self) {
        let r = self.lock().running.take();
        if let Some(mut r) = r {
            drop(r.stdin.take());
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(5) {
                if matches!(r.child.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            if matches!(r.child.try_wait(), Ok(None)) {
                crate::util::kill_tree(r.child.id());
                let _ = r.child.kill();
                let _ = r.child.wait();
            }
            crate::info!("worker stopped");
        }
        let mut g = self.lock();
        g.retry_at = None;
        g.failures = 0;
        g.last_exit = None;
    }

    /// Apply new settings.
    pub fn restart(&self) {
        self.lock().starting = true;
        self.stop();
        self.start();
    }

    pub fn set_paused(&self, p: bool) {
        set_paused_file(p);
        if p {
            self.stop();
        } else {
            self.start();
        }
    }

    /// Notice a worker that died, and restart it after a back-off.
    fn tick(&self) {
        let mut g = self.lock();
        if let Some(r) = g.running.as_mut() {
            if let Ok(Some(st)) = r.child.try_wait() {
                let ran = r.started.elapsed();
                let gen = r.generation;
                let child_pid = r.child.id();
                g.running = None;
                // give the stderr reader a moment to finish
                drop(g);
                thread::sleep(Duration::from_millis(200));
                let tail = STDERR_TAIL
                    .lock()
                    .unwrap()
                    .take()
                    .filter(|(x, _)| *x == gen)
                    .map(|(_, t)| t)
                    .unwrap_or_default();
                let mut g = self.lock();
                // The worker records its fatal error in heartbeat.json in full; stderr only has its last lines.
                let recorded = read_heartbeat()
                    .filter(|v| v["pid"].as_u64() == Some(child_pid as u64) && v["ok"] == false)
                    .and_then(|v| v["error"].as_str().map(str::to_string));
                let why = match recorded {
                    Some(e) => e,
                    None if tail.trim().is_empty() => format!("the worker exited ({st})"),
                    None => tail.trim().to_string(),
                };
                crate::warn!("worker exited after {}s: {why}", ran.as_secs());
                g.failures = if ran > Duration::from_secs(600) {
                    1
                } else {
                    g.failures + 1
                };
                g.last_exit = Some(why);
                g.retry_at = Some(Instant::now() + backoff(g.failures));
                return;
            }
            if r.started.elapsed() > Duration::from_secs(120) {
                g.failures = 0;
            }
            return;
        }
        if g.retry_at.is_some_and(|t| Instant::now() >= t) {
            g.retry_at = None;
            drop(g);
            self.start();
        }
    }

    pub fn status(&self, reviews: &Reviews) -> Status {
        let active = reviews.active;
        let hb = read_heartbeat();
        let last_poll = hb.as_ref().and_then(|v| v["at"].as_f64()).unwrap_or(0.0);
        let cfg = &reviews.cfg;
        let lang = &cfg.language;
        let kind = hb
            .as_ref()
            .and_then(|v| v["account"].as_str())
            .and_then(|id| reviews.kinds.get(id));
        let g = self.lock();
        // `from_heartbeat`: the error is the one the heartbeat records for that account, so its kind applies
        let base_with = |state, error: Option<String>, from_heartbeat: bool| {
            let (title, action) = match &error {
                Some(e) => {
                    let (t, a) =
                        explain_for(lang, e, kind.map(String::as_str).filter(|_| from_heartbeat));
                    (Some(t), a)
                }
                None => (None, None),
            };
            Status {
                state,
                title,
                error,
                action,
                last_poll,
                active,
            }
        };
        let base = |state, error: Option<String>| base_with(state, error, false);
        if !configured() {
            return base("setup", None);
        }
        if paused() {
            return base("paused", None);
        }
        let Some(r) = g.running.as_ref() else {
            if g.starting {
                return base("starting", None);
            }
            return base(
                "error",
                Some(
                    g.last_exit
                        .clone()
                        .unwrap_or_else(|| "the worker is not running".into()),
                ),
            );
        };
        let fresh = last_poll > now() - r.started.elapsed().as_secs_f64();
        let poll = cfg.daemon.poll_seconds;
        if let Some(v) = hb.as_ref().filter(|_| fresh) {
            let err = v["error"].as_str().unwrap_or_default();
            let fails = v["fails"].as_u64().unwrap_or(1);
            // one network hiccup is not worth a red icon; anything else, or a second failure, is. GitHub's rate limit
            // passes by itself: red only once it has lasted ten minutes.
            let red = if is_rate_limited(err) {
                fails as f64 * poll >= 600.0
            } else {
                fails >= 2 || !is_network(err)
            };
            if v["ok"] == false && red {
                return base_with("error", Some(err.to_string()), true);
            }
        }
        if !fresh {
            // no poll since this worker started
            return if r.started.elapsed().as_secs_f64() > poll * 3.0 + 60.0 {
                base("error", Some("no successful poll yet".into()))
            } else {
                base("starting", None)
            };
        }
        if now() - last_poll > poll * 3.0 + 120.0 {
            return base(
                "error",
                Some(format!(
                    "no poll for {} minutes",
                    ((now() - last_poll) / 60.0) as u64
                )),
            );
        }
        base(if active > 0 { "reviewing" } else { "idle" }, None)
    }
}

static STDERR_TAIL: Mutex<Option<(u64, String)>> = Mutex::new(None);

fn backoff(failures: u32) -> Duration {
    Duration::from_secs((5u64 << failures.min(6)).min(300))
}

fn read_heartbeat() -> Option<Value> {
    crate::db::value("heartbeat").and_then(|s| serde_json::from_str(&s).ok())
}

/// Read a consistent snapshot for a tray tick or a window refresh. Only the selected
/// records cross the SQLite boundary, and each is released after projection.
pub struct Reviews {
    conn: rusqlite::Connection,
    pub cfg: config::Config,
    kinds: std::collections::HashMap<String, String>,
    accounts: String,
    pub version: String,
    active: usize,
}

#[derive(serde::Serialize, ts_rs::TS)]
pub(crate) struct ExecutionTask {
    pub task: String,
    pub attempt: u32,
    pub state: String,
    pub engine: String,
    pub model: String,
    pub requests: u32,
    /// None for reviews from before Nod kept it.
    pub note: Option<TaskNote>,
}

#[derive(serde::Serialize, ts_rs::TS)]
pub(crate) struct ExecutionView {
    pub tasks: Vec<ExecutionTask>,
    // Top-level passes, including any requests made directly by a single reviewer.
    pub phases: Vec<ExecutionTask>,
    pub started: f64,
    pub requests: u32,
    pub limit: u32,
    pub attempts: u32,
    pub interrupted: u32,
    pub deadline: f64,
    pub active: bool,
}

#[derive(serde::Serialize, ts_rs::TS)]
pub(crate) struct DeliveryCheck {
    pub id: String,
    pub head: String,
    pub event: String,
}

impl Reviews {
    pub(crate) fn feedback(
        &self,
        account: &str,
        key: &str,
        entry: &crate::record::Entry,
        issue: &str,
    ) -> anyhow::Result<Option<crate::feedback::FeedbackView>> {
        crate::feedback::view(&self.conn, account, key, entry, issue)
    }

    pub fn open() -> anyhow::Result<Self> {
        Self::from_connection(crate::db::open()?)
    }

    fn from_connection(conn: rusqlite::Connection) -> anyhow::Result<Self> {
        use crate::db;
        // The private connection rolls back the read transaction on drop.
        conn.execute_batch("BEGIN DEFERRED")?;
        let version = db::view_version(&conn)?;
        let cfg = db::get(&conn, "config")
            .and_then(|text| config::parse(&text).ok())
            .unwrap_or_default();
        let kinds: std::collections::HashMap<_, _> =
            cfg.accounts().into_iter().map(|a| (a.id, a.kind)).collect();
        let accounts = serde_json::to_string(&kinds.keys().collect::<Vec<_>>())?;
        let active = db::active_count(&conn, &accounts)?;
        Ok(Self {
            conn,
            cfg,
            kinds,
            accounts,
            version,
            active,
        })
    }

    pub fn recent<T>(
        &self,
        limit: usize,
        mut project: impl FnMut(&(String, String), &str, &Entry) -> T,
    ) -> anyhow::Result<Vec<T>> {
        crate::db::recent(&self.conn, &self.accounts, limit, |account, key, text| {
            let kind = self.kinds.get(account)?;
            let entry = crate::record::parse_entry(text).ok()?;
            if entry.title.is_empty() {
                return None;
            }
            Some(project(&(account.to_owned(), kind.clone()), key, &entry))
        })
    }

    pub(crate) fn execution(
        &self,
        account: &str,
        key: &str,
        id: &str,
    ) -> anyhow::Result<Option<ExecutionView>> {
        use rusqlite::OptionalExtension;
        let mut view = self
            .conn
            .query_row(
                "SELECT requests,request_limit,started,deadline,state='active'
                 FROM review_runs WHERE account=?1 AND key=?2 AND id=?3",
                [account, key, id],
                |row| {
                    Ok(ExecutionView {
                        tasks: vec![],
                        phases: vec![],
                        requests: row.get(0)?,
                        limit: row.get(1)?,
                        attempts: 0,
                        interrupted: 0,
                        started: row.get(2)?,
                        deadline: row.get(3)?,
                        active: row.get(4)?,
                    })
                },
            )
            .optional()?;
        if let Some(row) = &mut view {
            // The run was matched against both account and PR above. Never
            // expose checkpoint contents or prompts. Notes were checked for secrets when written.
            let mut query = self.conn.prepare(
                "SELECT t.task_id,t.attempt,t.state,coalesce(t.engine,''),coalesce(t.model,''),t.requests,
                        n.note,n.result
                 FROM review_tasks t LEFT JOIN review_notes n ON n.run_id=t.run_id AND n.task_id=t.task_id
                 WHERE t.run_id=?1 ORDER BY t.rowid",
            )?;
            let tasks = query.query_map([id], |r| {
                Ok(ExecutionTask {
                    task: r.get(0)?,
                    attempt: r.get(1)?,
                    state: r.get(2)?,
                    engine: r.get(3)?,
                    model: r.get(4)?,
                    requests: r.get(5)?,
                    note: r
                        .get::<_, Option<String>>(6)?
                        .and_then(|text| serde_json::from_str::<TaskNote>(&text).ok())
                        .map(|note| {
                            Ok::<_, rusqlite::Error>(TaskNote {
                                result: r.get(7)?,
                                ..note
                            })
                        })
                        .transpose()?,
                })
            })?;
            for task in tasks {
                let task = task?;
                row.attempts += 1;
                row.interrupted += u32::from(task.state == "interrupted");
                if task.task.contains('/') {
                    row.tasks.push(task);
                } else {
                    row.phases.push(task);
                }
            }
        }
        Ok(view)
    }

    pub(crate) fn delivery_checks(
        &self,
        account: &str,
        key: &str,
    ) -> anyhow::Result<Vec<DeliveryCheck>> {
        let mut query = self.conn.prepare(
            "SELECT id,head,json_extract(intent,'$.event') FROM review_effects
             WHERE account=?1 AND key=?2 AND state='attention' ORDER BY rowid DESC",
        )?;
        let rows = query.query_map([account, key], |row| {
            Ok(DeliveryCheck {
                id: row.get(0)?,
                head: row.get(1)?,
                event: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn detail(&self, account: &str, key: &str) -> anyhow::Result<((String, String), Entry)> {
        let kind = self
            .kinds
            .get(account)
            .ok_or_else(|| anyhow::anyhow!("unknown account"))?;
        let text = crate::db::review(&self.conn, account, key)?
            .ok_or_else(|| anyhow::anyhow!("review no longer available"))?;
        Ok((
            (account.to_string(), kind.clone()),
            crate::record::parse_entry(&text)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_summary_belongs_to_one_account_pr_and_run() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::open_at(&tmp.path().join("nod.db")).unwrap();
        db.execute_batch(
            "INSERT INTO review_runs(id,account,key,head,branch,dry_run,generation,state,
                started,deadline,attempt_limit,request_limit,requests)
             VALUES('id','github','o/r#1','abc','main',0,2,'active',1,30,2,3,2);
             INSERT INTO review_tasks(run_id,task_id,attempt,generation,input_hash,state,started)
             VALUES('id','base',1,1,'a','interrupted',1),('id','base',2,2,'a','running',2),
                   ('id','base/plan',1,2,'secret','succeeded',3);
             INSERT INTO review_notes VALUES('id','base/plan','{\"title\":\"Login\",\"count\":2}','fine');",
        )
        .unwrap();
        let reviews = Reviews::from_connection(db).unwrap();
        let x = reviews.execution("github", "o/r#1", "id").unwrap().unwrap();
        assert_eq!(
            (x.requests, x.limit, x.attempts, x.interrupted),
            (2, 3, 3, 1)
        );
        assert_eq!(x.tasks.len(), 1);
        assert_eq!(x.phases.len(), 2);
        assert_eq!(x.phases[1].task, "base");
        assert_eq!(x.phases[1].attempt, 2);
        assert_eq!(x.started, 1.);
        assert_eq!(x.tasks[0].task, "base/plan");
        assert_eq!(x.tasks[0].state, "succeeded");
        let note = x.tasks[0].note.as_ref().unwrap();
        assert_eq!((note.title.as_str(), note.count), ("Login", 2));
        assert_eq!(note.result, "fine");
        assert!(x.phases[0].note.is_none());
        assert!(x.active);
        assert_eq!(x.deadline, 30.);
        assert!(reviews
            .execution("github", "o/r#1", "old")
            .unwrap()
            .is_none());
        assert!(reviews
            .execution("github", "o/r#2", "id")
            .unwrap()
            .is_none());
        assert!(reviews.execution("work", "o/r#1", "id").unwrap().is_none());
    }

    #[test]
    fn delivery_actions_show_only_the_requested_accounts_unresolved_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::open_at(&tmp.path().join("nod.db")).unwrap();
        for (id, account, key, state) in [
            ("mine", "github", "o/r#1", "attention"),
            ("other", "work", "o/r#1", "attention"),
            ("different", "github", "o/r#2", "attention"),
            ("done", "github", "o/r#1", "manual"),
            ("complete", "github", "o/r#1", "sent"),
            ("active", "github", "o/r#1", "sending"),
        ] {
            db.execute(
                "INSERT INTO review_effects(id,account,key,head,scope,intent,state)
                VALUES(?1,?2,?3,?1,'final','{\"event\":\"COMMENT\"}',?4)",
                [id, account, key, state],
            )
            .unwrap();
        }
        let reviews = Reviews::from_connection(db).unwrap();
        let pending = reviews.delivery_checks("github", "o/r#1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "mine");
        assert_eq!(pending[0].event, "COMMENT");
    }

    #[test]
    fn explains_errors() {
        let (t, a) = explain(
            "en",
            "GET /repos/o/r/pulls/1: Connection Failed: tls connection init failed: TLS handshake timeout",
        );
        assert!(t.starts_with("Cannot reach GitHub"));
        assert_eq!(a, None);
        let (t, a) = explain(
            "zh-CN",
            "github_signin_required: not signed in to GitHub; sign in on the GitHub page in Nod",
        );
        assert!(t.contains("登录 GitHub"), "{t}");
        assert_eq!(a, Some("plugins"));
        assert_eq!(
            explain(
                "zh-CN",
                "gitee-work: GET /user: HTTP 401: {\"message\":\"401 Unauthorized\"}"
            )
            .1,
            Some("plugins"),
            "a Gitee token problem is not a GitHub sign-in"
        );
        assert_eq!(
            explain(
                "en",
                "gitea: GET /user: HTTP 401: token is not valid for this high-security instance"
            )
            .1,
            Some("plugins")
        );
        // the account kind decides, whatever the message says
        assert_eq!(
            explain_for(
                "en",
                "gitee-work: HTTP 401 for owner/github-sync",
                Some("gitee")
            )
            .1,
            Some("plugins")
        );
        assert!(explain_for("en", "HTTP 401: Unauthorized", Some("github"))
            .0
            .contains("sign in under Plugins"));
        assert!(
            explain("en", "another Nod process is already reviewing (pid 3)")
                .0
                .starts_with("Another Nod")
        );
        assert_eq!(
            explain("en", "notify.webhook.url must be an http(s) URL").1,
            Some(crate::doctor::FIX_SETTINGS)
        );
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(10));
        assert_eq!(backoff(3), Duration::from_secs(40));
        assert_eq!(backoff(50), Duration::from_secs(300));
    }
}
