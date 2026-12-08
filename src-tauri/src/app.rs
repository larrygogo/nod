//! The desktop app: window, tray, commands the window calls, and start-up.

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use ts_rs::TS;

use crate::config::{self, Config};
use crate::i18n::reason_text;
use crate::record::Entry;
use crate::supervisor::{self, Status, Supervisor};
use crate::{doctor, legacy, migrate, osnotify, paths, tray, util, worker};

/// Started at login: stay in the tray.
pub const ARG_HIDDEN: &str = "--hidden";

pub struct AppState {
    sup: Arc<Supervisor>,
    /// What the start-up clean-up of the command-line edition did (shown once in the window).
    legacy: Mutex<Vec<String>>,
}

fn lang() -> String {
    config::load_saved(false)
        .map(|c| c.language)
        .unwrap_or_else(|_| "zh-CN".into())
}

/// Show the window, creating it if needed. The window is destroyed when closed (not hidden), so the web view's memory
/// (well over 100 MB) is given back while Nod sits in the tray.
pub fn show_main(app: &AppHandle) {
    let w = match app.get_webview_window("main") {
        Some(w) => w,
        None => {
            let Some(conf) = app.config().app.windows.iter().find(|w| w.label == "main") else {
                return;
            };
            // Title bar per platform (the window side is TitleBar in ui/app.tsx):
            // - Windows: no system frame; the window draws its bar and buttons (Windows keeps the shadow, the
            //   rounded corners and edge resizing for frameless windows).
            // - macOS: the system traffic lights stay, over the page, centred in the window's 40 px bar.
            // - Linux: the native title bar. Window managers differ too much (tiling, GNOME, KDE) for a frameless
            //   window to resize and snap reliably everywhere.
            let built = tauri::WebviewWindowBuilder::from_config(app, conf).and_then(|b| {
                #[cfg(target_os = "macos")]
                let b = b
                    .title_bar_style(tauri::TitleBarStyle::Overlay)
                    .hidden_title(true)
                    .traffic_light_position(tauri::LogicalPosition::new(16.0, 14.0));
                #[cfg(windows)]
                let b = b.decorations(false);
                b.build()
            });
            match built {
                Ok(w) => w,
                Err(e) => {
                    crate::error!("cannot open the window: {e}");
                    return;
                }
            }
        }
    };
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
}

fn quit(app: &AppHandle) {
    app.state::<AppState>().sup.stop();
    app.exit(0);
}

pub fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => show_main(app),
        "update" => {
            let a = app.clone();
            tauri::async_runtime::spawn(async move {
                let sup = a.state::<AppState>().sup.clone();
                if let Err(e) = crate::update::install(&a, &sup).await {
                    crate::osnotify::show("Nod", &e, "");
                }
            });
        }
        "pause" => {
            let sup = app.state::<AppState>().sup.clone();
            let p = !supervisor::paused();
            std::thread::spawn(move || sup.set_paused(p));
        }
        "quit" => quit(app),
        id if id.starts_with("recent:") => {
            // recent:<index>:<url>
            if let Some(url) = id.splitn(3, ':').nth(2) {
                let _ = tauri_plugin_opener::open_url(url, None::<&str>);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- data for the window

#[derive(Serialize, TS)]
pub(crate) struct Row {
    /// Code-host account id and its kind (github, gitee, …).
    account: String,
    platform: String,
    /// Engine that produced the verdict.
    engine: String,
    key: String,
    title: String,
    url: String,
    author: String,
    status: String,
    /// The pull request itself, apart from Nod's review: open | draft | merged | closed ("" = not known yet).
    pr_state: String,
    event: Option<String>,
    summary: Option<String>,
    findings: Vec<FindingView>,
    reasons: Vec<String>,
    review_url: Option<String>,
    error: Option<String>,
    /// While reviewing: the engine at it and its model ("" = the engine's own default).
    running_engine: String,
    running_model: String,
    /// A retry waits for the engine's quota until this time (unix seconds); 0 = not waiting for quota.
    wait_until: f64,
    /// While waiting: the engine cannot run (signed out, not installed) rather than out of quota.
    wait_signin: bool,
    /// The commit this record is about (short), and in full (what "Approve" in the window approves).
    sha: String,
    head: String,
    /// The outcome of the last "Approve now" (an error, or why it was refused), and whether one is running.
    action_msg: String,
    direct_busy: bool,
    /// Approvals Nod gave on this PR (its own or "Approve now") that "Withdraw approval" can dismiss.
    my_approvals: bool,
    /// Every review of this PR, newest first.
    rounds: Vec<RoundView>,
    /// This commit was not approved, but an earlier approval of yours (Nod's, or "Approve now") still counts on the
    /// code host, so the PR can be merged on it.
    earlier_approved: bool,
    /// The comments for this commit are on GitHub (posted while the approval waited for CI).
    commented: bool,
    /// The approval on record is yours by hand ("Approve now"), after Nod itself did not approve: its reasons are why
    /// Nod held back, not why the PR is unapproved.
    direct: bool,
    /// The AI verdict itself blocked approval (high/medium PR finding, not recommended, or unable), as opposed to
    /// policy/allowlist/CI rules alone.
    ai_blocked: bool,
    /// On an "always approve" rule as the config stands now: approving it is the rule, not overruling the AI.
    always: bool,
    at: f64,
}

/// A finding as the window shows it.
#[derive(Serialize, TS)]
pub(crate) struct FindingView {
    severity: String,
    title: String,
    path: String,
    line: u64,
    introduced_by_pr: bool,
}

impl From<&crate::review::Finding> for FindingView {
    fn from(f: &crate::review::Finding) -> Self {
        FindingView {
            severity: f.severity.clone(),
            title: f.title.clone(),
            path: f.path.clone(),
            line: f.line,
            introduced_by_pr: f.introduced_by_pr,
        }
    }
}

/// One review of a PR (a round), as the window shows it.
#[derive(Serialize, TS)]
pub(crate) struct RoundView {
    /// The commit, short.
    sha: String,
    at: f64,
    engine: String,
    summary: String,
    event: Option<String>,
    url: Option<String>,
    comment_url: Option<String>,
    direct: bool,
    withdrawn: bool,
    model: String,
    error: Option<String>,
    tries: u32,
    findings: Vec<FindingView>,
}

/// The PR's own state from the last refresh; a review that stopped because the PR went away says "closed".
fn pr_state(e: &Entry) -> String {
    match e.last_pr_status.as_ref() {
        Some(s) if s.state == "open" && s.draft => "draft".into(),
        Some(s) if !s.state.is_empty() => s.state.clone(),
        _ if e.status == "closed" => "closed".into(),
        _ => String::new(),
    }
}

fn row(lang: &str, acc: &(String, String), key: &str, e: &Entry) -> Row {
    Row {
        account: acc.0.clone(),
        platform: acc.1.clone(),
        engine: e
            .verdict
            .as_ref()
            .map(|v| v.meta.engine.clone())
            .filter(|x| !x.is_empty())
            // a verdict from before engines were named
            .unwrap_or_else(|| {
                if e.verdict.is_some() {
                    crate::reviewer::registry::BUILTIN[0].id.into()
                } else {
                    String::new()
                }
            }),
        key: key.to_string(),
        title: e.title.clone(),
        url: e.url.clone(),
        author: e.author.clone(),
        status: e.status.clone(),
        pr_state: pr_state(e),
        event: e.event.clone(),
        summary: e.verdict.as_ref().map(|v| v.summary.clone()),
        findings: e
            .verdict
            .as_ref()
            .map(|v| v.findings.iter().map(FindingView::from).collect())
            .unwrap_or_default(),
        reasons: e.reasons.iter().map(|r| reason_text(lang, r)).collect(),
        review_url: e.review_url.clone(),
        error: e.error.clone(),
        wait_until: if e.waits > 0 && e.status == "retry" {
            e.retry_at
        } else {
            0.0
        },
        running_engine: e.running.as_ref().map(|r| r.0.clone()).unwrap_or_default(),
        running_model: e.running.as_ref().map(|r| r.1.clone()).unwrap_or_default(),
        wait_signin: e.waits > 0
            && e.status == "retry"
            && e.error.as_deref().is_some_and(|m| {
                crate::reviewer::classify(m, 0.0) == crate::reviewer::Trouble::Unavailable
            }),
        sha: e.sha.chars().take(7).collect(),
        head: e.sha.clone(),
        action_msg: e.action_msg.clone(),
        direct_busy: e.direct_busy,
        my_approvals: !e.approve_ids.is_empty() || e.direct_approve_id.is_some(),
        rounds: e
            .rounds
            .iter()
            .rev()
            .map(|r| RoundView {
                sha: r.sha.chars().take(7).collect(),
                at: r.at,
                engine: r.engine.clone(),
                summary: r.summary.clone(),
                event: r.event.clone(),
                url: r.url.clone(),
                comment_url: r.comment_url.clone(),
                direct: r.direct,
                withdrawn: r.withdrawn,
                model: r.model.clone(),
                error: r.error.clone(),
                tries: r.tries,
                findings: r.findings.iter().map(FindingView::from).collect(),
            })
            .collect(),
        earlier_approved: e.earlier_approval_counts(),
        commented: !e.sha.is_empty() && e.comment_sha == e.sha,
        direct: e.status == "direct_approved"
            || (e.event.as_deref() == Some("APPROVE")
                && e.direct_approve_id.is_some_and(|id| {
                    e.review_url
                        .as_deref()
                        .is_some_and(|u| u.ends_with(&id.to_string()))
                })),
        ai_blocked: e.verdict.as_ref().is_some_and(|v| {
            !v.approve_recommended
                || !v.unable_reason.is_empty()
                || v.findings
                    .iter()
                    .any(|f| f.introduced_by_pr && (f.severity == "high" || f.severity == "medium"))
        }),
        always: false,
        at: e.posted_at.max(e.queued_at).max(e.direct_at),
    }
}

/// Whether a PR is on an "always approve" rule. `@me` is left unmatched: your own PRs cannot be approved by you.
fn on_always(cfg: &config::Config, key: &str, author: &str) -> bool {
    let repo = key.rsplit_once('#').map_or(key, |(r, _)| r);
    cfg.approve
        .always
        .iter()
        .any(|r| r.matches(repo, author, ""))
}

#[derive(Serialize, TS)]
pub(crate) struct Overview {
    version: &'static str,
    configured: bool,
    status: Status,
    rows: Vec<Row>,
    legacy: Vec<String>,
    old_install: bool,
    autostart: bool,
}

#[tauri::command]
fn overview(app: AppHandle, state: State<AppState>) -> Overview {
    let lang = lang();
    let cfg = config::load_saved(false).unwrap_or_default();
    let mut rows: Vec<Row> = supervisor::load_all()
        .iter()
        .filter(|(_, _, e)| !e.title.is_empty())
        .map(|(acc, k, e)| Row {
            always: on_always(&cfg, k, &e.author),
            ..row(&lang, acc, k, e)
        })
        .collect();
    rows.sort_by(|a, b| b.at.total_cmp(&a.at));
    rows.truncate(100);
    let configured = supervisor::configured();
    Overview {
        version: env!("CARGO_PKG_VERSION"),
        configured,
        status: state.sup.status(),
        rows,
        legacy: state.legacy.lock().unwrap().clone(),
        old_install: !configured && migrate::old_install_found(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

/// The saved configuration for the window, without secrets (`secrets` says which ones are set). A file that cannot be
/// read is reported next to the defaults instead of failing, so the window can still open Settings and repair it.
#[tauri::command]
fn get_config() -> Value {
    match config::load_saved(false) {
        Ok(c) => {
            json!({"config": crate::vault::redacted(&c), "secrets": crate::vault::present(&c), "error": null})
        }
        Err(e) => json!({"config": Config::default(), "secrets": {}, "error": format!("{e:#}")}),
    }
}

/// A configuration from the window, with the secrets it was not shown filled back in from the keychain (except the
/// ones the user cleared, keychain names in `clear`).
fn from_window(v: Value, clear: &[String]) -> Result<Config, String> {
    let mut c: Config = serde_json::from_value(v).map_err(|e| e.to_string())?;
    c.upgrade();
    let current = config::load_saved(false).unwrap_or_default();
    crate::vault::keep_unchanged(&mut c, &current, clear);
    Ok(c)
}

/// The Feishu app of the window's settings (not saved yet, perhaps), with its secret from the keychain when the window
/// does not hold it.
fn feishu_app(cfg: Value, clear: &[String]) -> Result<(String, String, String), String> {
    let mut c = from_window(cfg, clear)?;
    crate::vault::hydrate(&mut c);
    let f = &c.notify.feishu;
    let domain = if f.domain.trim().is_empty() {
        "https://open.feishu.cn".to_string()
    } else {
        f.domain.trim().to_string()
    };
    Ok((domain, f.app_id.trim().to_string(), c.feishu_secret()))
}

/// Find the recipient by signing in to Feishu (device flow): the window opens the returned page and polls.
#[tauri::command]
async fn feishu_login_start(
    cfg: Value,
    clear: Option<Vec<String>>,
) -> Result<crate::notify::feishu_auth::DeviceCode, String> {
    let (domain, id, secret) = feishu_app(cfg, &clear.unwrap_or_default())?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::notify::feishu_auth::start(&domain, &id, &secret).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// One poll. `state`: pending | slow_down | done (`open_id`, `name`) | expired | denied | failed (`message`).
#[derive(Serialize, TS)]
pub(crate) struct FeishuPoll {
    state: String,
    open_id: String,
    name: String,
    message: String,
}

#[tauri::command]
async fn feishu_login_poll(
    cfg: Value,
    clear: Option<Vec<String>>,
    device_code: String,
) -> Result<FeishuPoll, String> {
    use crate::notify::feishu_auth::{poll, Poll};
    let (domain, id, secret) = feishu_app(cfg, &clear.unwrap_or_default())?;
    tauri::async_runtime::spawn_blocking(move || {
        let p = |state: &str| FeishuPoll {
            state: state.into(),
            open_id: String::new(),
            name: String::new(),
            message: String::new(),
        };
        Ok(
            match poll(&domain, &id, &secret, &device_code).map_err(|e| format!("{e:#}"))? {
                Poll::Pending => p("pending"),
                Poll::SlowDown => p("slow_down"),
                Poll::Done(open_id, name) => FeishuPoll {
                    open_id,
                    name,
                    ..p("done")
                },
                Poll::Failed(m) if m == "expired" || m == "denied" => p(&m),
                Poll::Failed(m) => FeishuPoll {
                    message: m,
                    ..p("failed")
                },
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The names of the window's Feishu app and recipient, so the window shows them instead of IDs (and learns them for
/// settings made before names were kept).
#[tauri::command]
async fn feishu_who(
    cfg: Value,
    clear: Option<Vec<String>>,
) -> Result<crate::notify::feishu_auth::Who, String> {
    let recipient = cfg["notify"]["feishu"]["recipient"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let (domain, id, secret) = feishu_app(cfg, &clear.unwrap_or_default())?;
    if id.is_empty() || secret.is_empty() {
        return Ok(Default::default());
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::notify::feishu_auth::who(&domain, &id, &secret, &recipient)
    })
    .await
    .map_err(|e| e.to_string())
}

/// Connect a Feishu app without typing its ID and secret: the window opens the returned page (pick an app or create
/// one) and polls.
#[tauri::command]
async fn feishu_connect_start() -> Result<crate::notify::feishu_auth::DeviceCode, String> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::notify::feishu_auth::connect_start().map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// One poll. `state`: pending | slow_down | done | expired | denied | failed (`message`). When done: the app and its
/// secret (the window puts them into the settings, saved to the keychain like a typed one), who connected it, and
/// their name when the app may read it.
#[derive(Serialize, TS)]
pub(crate) struct FeishuConnect {
    state: String,
    app_id: String,
    app_secret: String,
    domain: String,
    open_id: String,
    name: String,
    /// the app's name, from its bot
    app_name: String,
    message: String,
}

#[tauri::command]
async fn feishu_connect_poll(device_code: String) -> Result<FeishuConnect, String> {
    use crate::notify::feishu_auth::{connect_poll, who, ConnectPoll};
    tauri::async_runtime::spawn_blocking(move || {
        let p = |state: &str| FeishuConnect {
            state: state.into(),
            app_id: String::new(),
            app_secret: String::new(),
            domain: String::new(),
            open_id: String::new(),
            name: String::new(),
            app_name: String::new(),
            message: String::new(),
        };
        Ok(
            match connect_poll(&device_code).map_err(|e| format!("{e:#}"))? {
                ConnectPoll::Pending => p("pending"),
                ConnectPoll::SlowDown => p("slow_down"),
                ConnectPoll::Done(c) => {
                    crate::info!("feishu: connected app {}", c.app_id);
                    let w = who(
                        &c.domain,
                        &c.app_id,
                        &c.secret,
                        &format!("open_id:{}", c.open_id),
                    );
                    FeishuConnect {
                        name: w.recipient_name,
                        app_name: w.app_name,
                        app_id: c.app_id,
                        app_secret: c.secret,
                        domain: c.domain,
                        open_id: c.open_id,
                        ..p("done")
                    }
                }
                ConnectPoll::Failed(m) if m == "expired" || m == "denied" => p(&m),
                ConnectPoll::Failed(m) => FeishuConnect {
                    message: m,
                    ..p("failed")
                },
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The plugin catalog in `lang` (the window's current language, which may not be saved yet).
#[tauri::command]
fn catalog(lang: Option<String>) -> Vec<crate::plugins::form::Plugin> {
    crate::catalog::catalog(&lang.unwrap_or_else(self::lang))
}

/// Keep a copy of a saved configuration that cannot be read before it is replaced, so nothing is lost silently.
fn back_up_broken_config() {
    if let (Some(text), Err(_)) = (crate::db::config_text(), config::load_saved(false)) {
        let key = format!("config.broken-{}", util::now() as u64);
        if crate::db::set_value(&key, &text).is_ok() {
            crate::warn!("unreadable configuration kept in the database as {key}");
        }
    }
}

fn parse_config(v: Value, clear: &[String]) -> Result<Config, String> {
    from_window(v, clear)?
        .validate()
        .map_err(|e| format!("{e:#}"))
}

/// Save: secrets go to the keychain, everything else to the database; then reviewing restarts with the new settings.
/// Returns the secret fields that had to stay in the file because the keychain is unavailable.
#[tauri::command]
async fn save_config(
    state: State<'_, AppState>,
    cfg: Value,
    clear: Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let c = parse_config(cfg, &clear.unwrap_or_default())?;
    let previous = config::load_saved(false).unwrap_or_default();
    back_up_broken_config();
    let (disk, kept) = crate::vault::stash(&c, &previous);
    config::save(&disk).map_err(|e| format!("{e:#}"))?;
    // a removed GitHub account takes its sign-in with it (re-adding the same id must not revive it)
    let ids: Vec<String> = c.accounts().into_iter().map(|a| a.id).collect();
    for a in previous.accounts() {
        if a.kind == "github" && !ids.contains(&a.id) {
            crate::forge::github_auth::forget(&a.id);
        }
    }
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())?;
    Ok(kept)
}

/// "Export": the saved settings as a TOML file in Downloads, shown in the file manager. Secrets in the keychain are not
/// in it. Returns where it went.
#[tauri::command]
fn export_config() -> Result<String, String> {
    let c = config::load_saved(false).map_err(|e| format!("{e:#}"))?;
    let dir = [paths::home_dir().join("Downloads"), paths::home_dir()]
        .into_iter()
        .find(|d| d.is_dir())
        .unwrap_or_else(paths::home_dir);
    let day = chrono::Local::now().format("%Y%m%d");
    let mut p = dir.join(format!("nod-config-{day}.toml"));
    let mut n = 1;
    while p.exists() {
        n += 1;
        p = dir.join(format!("nod-config-{day}-{n}.toml"));
    }
    std::fs::write(&p, config::dumps(&c)).map_err(|e| e.to_string())?;
    let _ = tauri_plugin_opener::reveal_item_in_dir(&p);
    Ok(p.display().to_string())
}

/// "Import": settings from an exported (or hand-written) TOML file replace the saved ones, like saving them in the
/// window: secrets written in it go to the keychain, keychain secrets it leaves out stay. Reviewing restarts.
#[tauri::command]
async fn import_config(state: State<'_, AppState>, text: String) -> Result<Vec<String>, String> {
    let mut c = config::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{e:#}"))?;
    let previous = config::load_saved(false).unwrap_or_default();
    crate::vault::keep_unchanged(&mut c, &previous, &[]);
    let c = c.validate().map_err(|e| format!("{e:#}"))?;
    back_up_broken_config();
    let (disk, kept) = crate::vault::stash(&c, &previous);
    config::save(&disk).map_err(|e| format!("{e:#}"))?;
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())?;
    Ok(kept)
}

/// Check everything the configuration uses (git, each enabled account, each engine).
#[tauri::command]
async fn check_tools(
    cfg: Value,
    live: bool,
    clear: Option<Vec<String>>,
) -> Result<Vec<doctor::Check>, String> {
    let c = from_window(cfg, &clear.unwrap_or_default())?;
    tauri::async_runtime::spawn_blocking(move || doctor::all(&c, live))
        .await
        .map_err(|e| e.to_string())
}

/// The GitHub account the window is editing (possibly not saved yet): id, address and settings are all sign-in needs.
fn github_account(account: Value) -> Result<crate::config::ForgeAccount, String> {
    let a: crate::config::ForgeAccount =
        serde_json::from_value(account).map_err(|e| format!("bad account: {e}"))?;
    if a.kind != "github" {
        return Err(format!("{} is not a GitHub account", a.id));
    }
    Ok(a)
}

/// Who is signed in on a GitHub account, if anyone.
#[derive(Serialize, TS)]
pub(crate) struct GithubSession {
    signed_in: bool,
    login: String,
    /// The account has an OAuth App client ID (its own, or Nod's).
    has_client_id: bool,
}

#[tauri::command]
fn github_session(account: Value) -> Result<GithubSession, String> {
    let a = github_account(account)?;
    let cid = crate::forge::github::client_id(&a);
    let hosts = crate::forge::github_auth::Hosts::new(&a.url);
    // tokens for another address or App, or ones that ran out completely, do not count as signed in
    let t = crate::forge::github_auth::load(&a.id)
        .filter(|t| t.fits(&hosts, &cid) && !t.dead(crate::util::now()));
    Ok(GithubSession {
        signed_in: t.is_some(),
        login: t.map(|t| t.login).unwrap_or_default(),
        has_client_id: !cid.is_empty(),
    })
}

/// Start the device flow: the window shows the code and opens the verification page.
#[tauri::command]
async fn github_login_start(
    account: Value,
) -> Result<crate::forge::github_auth::DeviceCode, String> {
    let a = github_account(account)?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::forge::github_auth::start(
            &crate::forge::github_auth::Hosts::new(&a.url),
            &crate::forge::github::client_id(&a),
        )
        .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// One poll of the device flow. `state`: pending | slow_down (wait `interval` from now on) | done | expired | denied
/// | failed (`message` says why).
#[derive(Serialize, TS)]
pub(crate) struct GithubPoll {
    #[ts(type = "\"pending\" | \"slow_down\" | \"done\" | \"expired\" | \"denied\" | \"failed\"")]
    state: String,
    interval: u64,
    login: String,
    message: String,
}

#[tauri::command]
async fn github_login_poll(
    state: State<'_, AppState>,
    account: Value,
    device_code: String,
) -> Result<GithubPoll, String> {
    use crate::forge::github_auth::{self as auth, Poll};
    let a = github_account(account)?;
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let hosts = auth::Hosts::new(&a.url);
        let cid = crate::forge::github::client_id(&a);
        let p = |state: &str| GithubPoll {
            state: state.into(),
            interval: 0,
            login: String::new(),
            message: String::new(),
        };
        Ok(
            match auth::poll(&hosts, &cid, &device_code).map_err(|e| format!("{e:#}"))? {
                Poll::Pending => p("pending"),
                Poll::SlowDown(i) => GithubPoll {
                    interval: i,
                    ..p("slow_down")
                },
                Poll::Failed(m) if m == "expired" || m == "denied" => p(&m),
                Poll::Failed(m) => GithubPoll {
                    message: m,
                    ..p("failed")
                },
                Poll::Done(t) => {
                    let mut t = t.bind(&hosts, &cid);
                    auth::save(&a.id, &t)
                        .map_err(|e| format!("could not store the sign-in: {e:#}"))?;
                    // who signed in: shown on the plugin page and in the self-check
                    let gh = crate::forge::github::Gh::new(&a);
                    gh.session.invalidate();
                    if let Ok(me) = crate::forge::Forge::current_user(&gh) {
                        t.login = me;
                        let _ = auth::save(&a.id, &t);
                    }
                    crate::info!("github: account {} signed in as {}", a.id, t.login);
                    // start reviewing as this user now: the worker may be backing off after "not signed in", and
                    // after a switch its idea of "me" belongs to the previous account
                    sup.restart();
                    GithubPoll {
                        login: t.login,
                        ..p("done")
                    }
                }
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn github_logout(state: State<'_, AppState>, account: Value) -> Result<(), String> {
    let a = github_account(account)?;
    crate::forge::github_auth::forget(&a.id);
    crate::info!("github: account {} signed out", a.id);
    // the worker must stop acting as this user right away, not when its cached token runs out
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())
}

/// The last model list fetched for an engine (instant, for the model picker); `null` before the first.
#[tauri::command]
fn engine_models_cached(engine: String) -> Option<crate::reviewer::models::Listed> {
    crate::reviewer::models::cached(&engine)
}

/// Fetch an engine's model list now, with the window's unsaved settings (an API engine's address and key, an
/// engine's command), and keep it. A failure keeps the last list and says why.
#[tauri::command]
async fn engine_models(
    cfg: Value,
    engine: String,
    clear: Option<Vec<String>>,
) -> Result<crate::reviewer::models::Listed, String> {
    let mut c = from_window(cfg, &clear.unwrap_or_default())?;
    crate::vault::hydrate(&mut c);
    tauri::async_runtime::spawn_blocking(move || crate::reviewer::models::refresh(&c, &engine))
        .await
        .map_err(|e| e.to_string())
}

/// Check one plugin: a code-host account (`account` = its id in `cfg.forges`, or the implicit GitHub account) or a
/// review engine.
#[tauri::command]
async fn check_plugin(
    cfg: Value,
    kind: String,
    id: String,
    clear: Option<Vec<String>>,
    // false: only what the machine can answer by itself (installed, signed in), no model call. The Plugins page checks
    // everything in use this way each time it opens; the Self-test button asks for the full check.
    live: Option<bool>,
) -> Result<Vec<doctor::Check>, String> {
    let c = from_window(cfg, &clear.unwrap_or_default())?;
    let live = live.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || {
        let mut ctx = doctor::Ctx::new(&c.language);
        match kind.as_str() {
            "forge" => {
                let acc = c
                    .accounts()
                    .into_iter()
                    .find(|a| a.id == id)
                    .ok_or_else(|| format!("no account {id}"))?;
                doctor::forge_check(&mut ctx, &acc, &c);
            }
            "engine" => doctor::engine_check(&mut ctx, &c, &id, live),
            _ => return Err(format!("cannot check {kind}")),
        }
        Ok(ctx.done())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Send a test message through one channel.
#[tauri::command]
async fn test_notification(
    cfg: Value,
    channel: String,
    clear: Option<Vec<String>>,
) -> Result<String, String> {
    let c = from_window(cfg, &clear.unwrap_or_default())?;
    if channel == "system" {
        osnotify::show(
            &crate::i18n::t(&c.language, "card.test_title"),
            &crate::i18n::t(&c.language, "sys.test_body"),
            "",
        );
        return Ok("sent".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        crate::notify::make_one(&c, "", &channel)
            .and_then(|n| n.test())
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What a fix button does.
#[derive(Debug, PartialEq)]
pub enum Fix {
    /// Run this command line in a new terminal window, with these extra environment variables.
    Terminal(String, Vec<(String, String)>),
    Url(String),
}

/// Run a command in a new terminal window, so the user can sign in interactively.
fn open_terminal(cmdline: &str, env: &[(String, String)]) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // A console of its own (not `start`, which takes a quoted first argument as the title and an unquoted one as
        // the program to run). raw_arg: cmd parses its command line itself; Rust's quoting would get in the way.
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        std::process::Command::new("cmd")
            .raw_arg(format!("/k {cmdline}"))
            .envs(env.iter().map(|(k, v)| (k, v)))
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        // Terminal.app does not inherit our environment: set the variables in the script itself.
        let prefix: String = env
            .iter()
            .map(|(k, v)| format!("{k}={} ", quote_arg(v)))
            .collect();
        let esc = format!("{prefix}{cmdline}")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        std::process::Command::new("osascript")
            .args([
                "-e",
                &format!("tell application \"Terminal\" to do script \"{esc}\""),
                "-e",
                "tell application \"Terminal\" to activate",
            ])
            .spawn()
            .map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let script = format!("{cmdline}; exec \"${{SHELL:-sh}}\"");
        let tries: [&[&str]; 5] = [
            &["x-terminal-emulator", "-e", "sh", "-c"],
            &["gnome-terminal", "--", "sh", "-c"],
            &["konsole", "-e", "sh", "-c"],
            &["xfce4-terminal", "-x", "sh", "-c"],
            &["xterm", "-e", "sh", "-c"],
        ];
        for t in tries {
            if util::which(t[0]).is_some() {
                return std::process::Command::new(t[0])
                    .args(&t[1..])
                    .arg(&script)
                    .envs(env.iter().map(|(k, v)| (k, v)))
                    .spawn()
                    .map(|_| ());
            }
        }
        Err(std::io::Error::other("no terminal emulator found"))
    }
}

fn quote_arg(s: &str) -> String {
    if !s.is_empty() && !s.contains([' ', '"', '\'', '&', '(', ')', ';', '$', '|', '<', '>']) {
        s.to_string()
    } else if cfg!(windows) {
        format!("\"{}\"", s.replace('"', ""))
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The terminal command (or web page) for a fix action.
pub fn fix_target(action: &str, cfg: &Config) -> Option<Fix> {
    let zh = cfg.language != "en";
    Some(match action {
        doctor::FIX_CLAUDE_LOGIN => {
            let dir = crate::review::expand_path(&cfg.review.claude_config_dir);
            let env = if dir.is_empty() {
                vec![]
            } else {
                vec![("CLAUDE_CONFIG_DIR".to_string(), dir)]
            };
            Fix::Terminal(quote_arg(&cfg.review.claude), env)
        }
        doctor::FIX_CODEX_LOGIN => Fix::Terminal(
            format!("{} login", quote_arg(&cfg.review.codex.exe)),
            vec![],
        ),
        doctor::FIX_ANTIGRAVITY_LOGIN => {
            Fix::Terminal(quote_arg(&cfg.review.antigravity.exe), vec![])
        }
        doctor::FIX_KIMI_LOGIN => {
            Fix::Terminal(format!("{} login", quote_arg(&cfg.review.kimi.exe)), vec![])
        }
        doctor::FIX_INSTALL_CODEX => Fix::Url("https://developers.openai.com/codex/cli".into()),
        doctor::FIX_INSTALL_ANTIGRAVITY => Fix::Url("https://antigravity.google/docs/cli".into()),
        doctor::FIX_INSTALL_KIMI => {
            Fix::Url("https://moonshotai.github.io/kimi-code/en/guides/getting-started".into())
        }
        doctor::FIX_INSTALL_GIT => Fix::Url("https://git-scm.com/downloads".into()),
        doctor::FIX_INSTALL_CLAUDE => {
            Fix::Url("https://docs.claude.com/en/docs/claude-code/setup".into())
        }
        doctor::FIX_FEISHU_DOCS => Fix::Url(format!(
            "https://github.com/larrygogo/nod/blob/main/docs/feishu-setup{}.md",
            if zh { ".zh-CN" } else { "" }
        )),
        _ => return None,
    })
}

/// Start a fix: one of a fixed set of commands, completed only from the saved configuration (the claude path).
#[tauri::command]
fn fix(action: String) -> Result<(), String> {
    let c = config::load_saved(false).unwrap_or_default();
    match fix_target(&action, &c) {
        Some(Fix::Terminal(cmd, env)) => open_terminal(&cmd, &env).map_err(|e| e.to_string()),
        Some(Fix::Url(url)) => {
            tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
        }
        None => Err(format!("unknown action {action}")),
    }
}

#[tauri::command]
fn set_paused(state: State<AppState>, paused: bool) {
    let sup = state.sup.clone();
    std::thread::spawn(move || sup.set_paused(paused));
}

#[tauri::command]
async fn restart_worker(state: State<'_, AppState>) -> Result<(), String> {
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_autostart(app: AppHandle, on: bool) -> Result<(), String> {
    if paths::isolated() {
        // the login entry is shared with the installed copy: turning it on would start this copy against the real
        // installation, turning it off would remove the installed copy's entry
        return Err(
            "NOD_HOME / NOD_CONFIG_DIR are set: not changing the start-at-sign-in entry".into(),
        );
    }
    let a = app.autolaunch();
    if on { a.enable() } else { a.disable() }.map_err(|e| e.to_string())
}

/// Review a PR nobody asked you to review (a link handed over in chat): checked here so a mistake shows at once,
/// then queued for the account's worker, which wakes up for it and applies the usual approval rules.
/// "Approve" in the window: approve exactly `sha` of `key` as you, like the button on the Feishu card. The account's
/// worker does it (it owns the PR's record) and is woken at once; the outcome shows on the record.
#[tauri::command]
fn approve_pr(account: String, key: String, sha: String) -> Result<(), String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "-_.#/".contains(c);
    if key.is_empty()
        || !key.chars().all(ok)
        || sha.len() < 7
        || !sha.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err("bad PR or commit".into());
    }
    hand_to_worker(&account, &format!("{key} {sha}"))
}

/// "Withdraw approval" in the window: dismiss the approvals Nod gave on `key` (its own and "Approve now").
#[tauri::command]
fn withdraw_approval(account: String, key: String) -> Result<(), String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "-_.#/".contains(c);
    if key.is_empty() || !key.chars().all(ok) {
        return Err("bad PR".into());
    }
    hand_to_worker(&account, &format!("withdraw {key}"))
}

/// One request for the account's worker (see `Daemon::take_approvals`), and wake it.
fn hand_to_worker(account: &str, line: &str) -> Result<(), String> {
    crate::db::hand_over(
        &crate::db::path(),
        account,
        crate::db::kind::APPROVE,
        &[line.to_string()],
    )
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn update_status() -> crate::update::State {
    crate::update::state()
}

#[tauri::command]
async fn check_update(app: AppHandle) -> crate::update::State {
    crate::update::check(&app).await
}

#[tauri::command]
async fn install_update(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let sup = state.sup.clone();
    crate::update::install(&app, &sup).await
}

#[tauri::command]
async fn track_pr(
    pr: String,
    again: Option<bool>,
    engine: Option<String>,
    model: Option<String>,
) -> Result<String, String> {
    let c = config::load_saved(false).map_err(|e| format!("{e:#}"))?;
    let (acc, r, n) = crate::forge::resolve(&c, &pr).map_err(|e| format!("{e:#}"))?;
    let key = format!("{r}#{n}");
    let (cc, acc2, r2) = (c.clone(), acc.clone(), r.clone());
    let zh = c.language != "en";
    let msg = move |z: &str, e: &str| if zh { z.to_string() } else { e.to_string() };
    let problem =
        tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, String> {
            let forge = crate::forge::make(&acc2, &cc).map_err(|e| format!("{e:#}"))?;
            let p = forge.fetch_pr(&r2, n).map_err(|e| format!("{e:#}"))?;
            let me = forge.current_user().unwrap_or_default();
            let s = &cc.scope;
            let in_scope = crate::config::selected(&s.repos, &s.exclude_repos, |pat| {
                crate::config::repo_matches(pat, &r2, &me)
            });
            Ok(if p.state != "open" {
                Some(if p.state == "merged" {
                    msg("这个 PR 已经合并了", "This PR is already merged")
                } else {
                    msg("这个 PR 已经关闭了", "This PR is closed")
                })
            } else if p.draft {
                Some(msg(
                    "这个 PR 还是草稿，转为正式 PR 后再审查",
                    "This PR is a draft; review it once it is ready for review",
                ))
            } else if !in_scope {
                Some(msg(
                "这个仓库不在审查范围内，先在「设置 → 审查」里加上它",
                "This repository is outside the review scope; add it under Settings → Review first",
            ))
            } else {
                None
            })
        })
        .await
        .map_err(|e| e.to_string())??;
    if let Some(p) = problem {
        return Err(p);
    }
    // "!": review it again if its last review of this commit failed or is waiting for the engine;
    // "!!" ("Review again"): review this commit from scratch whatever happened before
    let mark = if again == Some(true) { "!!" } else { "!" };
    // an engine picked for this review (and its model): it goes first
    let pick = match engine.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => crate::daemon::pick_suffix(e, model.as_deref().unwrap_or("").trim()),
        None => String::new(),
    };
    // queued for the account's worker, which wakes now instead of at its next poll
    crate::db::hand_over(
        &crate::db::path(),
        &acc.id,
        crate::db::kind::TRACK,
        &[format!("{key}{mark}{pick}")],
    )
    .map_err(|e| format!("{e:#}"))?;
    Ok(key)
}

#[tauri::command]
async fn dry_run(pr: String) -> Result<Value, String> {
    let c = config::load_saved(false).map_err(|e| format!("{e:#}"))?;
    let (acc, r, n) = crate::forge::resolve(&c, &pr).map_err(|e| format!("{e:#}"))?;
    let key = format!("{r}#{n}");
    let text = pr.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let mut cmd = supervisor::worker_command(&[worker::ARG_DRY_RUN, &text]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        // the child stops when its stdin closes: keep it open until it is done
        let _keep = child.stdin.take();
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let v = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v["type"] == "result")
            .ok_or_else(|| {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if err.is_empty() {
                    "the review did not produce a result".to_string()
                } else {
                    err
                }
            })?;
        let e: Entry = serde_json::from_value(v["entry"].clone()).unwrap_or_default();
        serde_json::to_value(row(&lang(), &(acc.id.clone(), acc.kind.clone()), &key, &e))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn import_old(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let msgs = migrate::run(None).map_err(|e| format!("{e:#}"))?;
        sup.restart();
        Ok(msgs)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_location(which: String) -> Result<(), String> {
    let p = match which.as_str() {
        "plugins" => crate::plugins::external::plugins_dir(),
        "log" => paths::data_dir().join("autoreview.log"),
        _ => paths::data_dir(),
    };
    if which == "log" && p.exists() {
        tauri_plugin_opener::reveal_item_in_dir(&p).map_err(|e| e.to_string())
    } else {
        let _ = std::fs::create_dir_all(&p);
        tauri_plugin_opener::open_path(&p, None::<&str>).map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("only web links can be opened".into());
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn locations() -> Value {
    json!({
        "database": crate::db::path(),
        "data": paths::data_dir(),
        "log": paths::data_dir().join("autoreview.log"),
    })
}

// ---------------------------------------------------------------- start-up

/// Apps started from Finder, the Dock or at login get a minimal PATH, so `git` and `claude` installed by
/// Homebrew, npm or the Claude installer would not be found. Take PATH from the user's login shell instead.
#[cfg(unix)]
fn adopt_login_shell_path() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let out = util::run_raw(
        &[
            &shell,
            "-ilc",
            "printf '__RW_PATH__%s__RW_PATH__' \"$PATH\"",
        ],
        util::RunOpts {
            timeout: Duration::from_secs(5),
            ..Default::default()
        },
    );
    if let Ok(o) = out {
        if let Some(p) = o
            .stdout
            .split("__RW_PATH__")
            .nth(1)
            .filter(|p| !p.is_empty())
        {
            std::env::set_var("PATH", p);
        }
    }
}

/// The five latest reviews for the tray menu: the outcome in words and the title, with the review's (or PR's) link.
fn recent_items(lang: &str) -> Vec<(String, String)> {
    let mut rows: Vec<Row> = supervisor::load_all()
        .iter()
        .filter(|(_, _, e)| !e.title.is_empty())
        .map(|(acc, k, e)| row(lang, acc, k, e))
        .collect();
    rows.sort_by(|a, b| b.at.total_cmp(&a.at));
    rows.into_iter()
        .take(5)
        .map(|r| {
            (
                format!("{} · {}", tray_word(lang, &r), r.title),
                r.review_url.unwrap_or(r.url),
            )
        })
        .filter(|(_, url)| url.starts_with("https://") || url.starts_with("http://"))
        .collect()
}

/// A review's outcome in the window's words (ui/pages/reviews.tsx `statusLabel`, same order of checks), so the tray
/// never says something the window does not: words, not a ✓ / • / ✕ the reader has to decode.
fn tray_word(lang: &str, r: &Row) -> &'static str {
    let en = lang == "en";
    let w = |zh: &'static str, e: &'static str| if en { e } else { zh };
    let done = r.status == "posted" || r.status == "closed";
    match r.status.as_str() {
        _ if done && r.direct => w("已直接通过", "Approved directly"),
        "retry" if r.wait_until > 0.0 && r.wait_signin => w("等引擎登录", "Engine signed out"),
        "retry" if r.wait_until > 0.0 => w("等引擎额度", "Waiting for quota"),
        _ if done && r.earlier_approved => w("已 approve", "Approved"),
        _ if done && r.event.as_deref() == Some("APPROVE") => w("已 approve", "Approved"),
        _ if done && r.event.is_some() => w("未 approve", "Not approved"),
        "closed" if r.commented => w("未 approve", "Not approved"),
        "closed" if r.summary.is_some() && r.pr_state == "merged" => {
            w("合并前未发出", "Merged before posting")
        }
        "closed" if r.summary.is_some() => w("关闭前未发出", "Closed before posting"),
        "closed" => w("未发评审", "Not posted"),
        "queued" => w("排队中", "Queued"),
        "reviewing" => w("审查中", "Reviewing"),
        "reviewed" => w("已审完", "Reviewed"),
        "awaiting_ci" => w("等 CI", "Waiting for CI"),
        "direct_approved" => w("已直接通过", "Approved directly"),
        "failed" => w("失败", "Failed"),
        "retry" => w("将重试", "Will retry"),
        "withdrawn" => w("已撤回 approve", "Approval withdrawn"),
        "aborted" => w("已中止", "Stopped"),
        "stale" => w("已过期", "Outdated"),
        "out_of_scope" => w("不在范围内", "Out of scope"),
        "dry-run" => w("未发出", "Dry run"),
        "posted" => w("已发布", "Posted"),
        _ => w("审查中", "Reviewing"),
    }
}

#[cfg(test)]
#[test]
fn tray_items_say_what_the_window_says() {
    let r = |status: &str, event: Option<&str>| Row {
        account: String::new(),
        platform: String::new(),
        engine: String::new(),
        key: String::new(),
        title: String::new(),
        url: String::new(),
        author: String::new(),
        status: status.into(),
        pr_state: "open".into(),
        event: event.map(Into::into),
        summary: None,
        findings: vec![],
        reasons: vec![],
        review_url: None,
        error: None,
        wait_until: 0.0,
        running_engine: String::new(),
        running_model: String::new(),
        wait_signin: false,
        sha: String::new(),
        head: String::new(),
        action_msg: String::new(),
        direct_busy: false,
        my_approvals: false,
        rounds: vec![],
        earlier_approved: false,
        commented: false,
        direct: false,
        ai_blocked: false,
        always: false,
        at: 0.0,
    };
    assert_eq!(
        tray_word("zh-CN", &r("posted", Some("APPROVE"))),
        "已 approve"
    );
    assert_eq!(
        tray_word("zh-CN", &r("posted", Some("COMMENT"))),
        "未 approve"
    );
    // an earlier approval still counts on the code host
    assert_eq!(
        tray_word(
            "zh-CN",
            &Row {
                earlier_approved: true,
                ..r("posted", Some("COMMENT"))
            }
        ),
        "已 approve"
    );
    // out of quota: hours of waiting must not read as "Reviewing"
    assert_eq!(
        tray_word(
            "en",
            &Row {
                wait_until: 1.0,
                ..r("retry", None)
            }
        ),
        "Waiting for quota"
    );
    // signed out: waiting on the user, not on time
    assert_eq!(
        tray_word(
            "zh-CN",
            &Row {
                wait_until: 1.0,
                wait_signin: true,
                ..r("retry", None)
            }
        ),
        "等引擎登录"
    );
    assert_eq!(tray_word("en", &r("retry", None)), "Will retry");
    assert_eq!(tray_word("en", &r("aborted", None)), "Stopped");
    // you approved by hand after Nod held back, then the PR was merged
    assert_eq!(
        tray_word(
            "en",
            &Row {
                direct: true,
                ..r("closed", Some("APPROVE"))
            }
        ),
        "Approved directly"
    );
    assert_eq!(
        tray_word("en", &r("direct_approved", None)),
        "Approved directly"
    );
    assert_eq!(tray_word("en", &r("awaiting_ci", None)), "Waiting for CI");
    // comments went up while waiting for CI, then the PR was merged
    assert_eq!(
        tray_word(
            "en",
            &Row {
                commented: true,
                ..r("closed", None)
            }
        ),
        "Not approved"
    );
    assert_eq!(
        tray_word(
            "en",
            &Row {
                summary: Some("x".into()),
                pr_state: "merged".into(),
                ..r("closed", None)
            }
        ),
        "Merged before posting"
    );
}

fn status_loop(app: AppHandle, t: tray::Tray) {
    std::thread::Builder::new()
        .name("status".into())
        .spawn(move || {
            let mut last: Option<(Status, String)> = None;
            let mut last_recent: Option<(Vec<(String, String)>, String)> = None;
            let mut last_update: Option<(Option<String>, String)> = None;
            loop {
                let s = app.state::<AppState>().sup.status();
                let l = lang();
                let cur = (s.clone(), l.clone());
                if last.as_ref() != Some(&cur) {
                    t.update(&l, &s);
                    let _ = app.emit("status", &s);
                    last = Some(cur);
                }
                let up = crate::update::state().available;
                if last_update.as_ref() != Some(&(up.clone(), l.clone())) {
                    t.set_update(&l, up.as_deref());
                    last_update = Some((up, l.clone()));
                }
                let recent = recent_items(&l);
                if last_recent.as_ref() != Some(&(recent.clone(), l.clone())) {
                    t.set_recent(&l, &recent);
                    last_recent = Some((recent, l.clone()));
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .unwrap();
}

pub fn run(hidden: bool) {
    #[cfg(unix)]
    adopt_login_shell_path();
    util::setup_logging(false, true);

    let mut builder = tauri::Builder::default();
    // A side-by-side development instance (scratch directories) must not hand itself over to the installed app.
    // Its reviewing still cannot overlap: each data directory has its own lock.
    if !paths::isolated() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app)
        }));
    }
    let app = builder
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![ARG_HIDDEN]),
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            approve_pr,
            withdraw_approval,
            update_status,
            check_update,
            install_update,
            overview,
            get_config,
            save_config,
            export_config,
            import_config,
            check_tools,
            check_plugin,
            engine_models,
            engine_models_cached,
            github_session,
            github_login_start,
            github_login_poll,
            feishu_login_start,
            feishu_login_poll,
            feishu_connect_start,
            feishu_connect_poll,
            feishu_who,
            github_logout,
            catalog,
            test_notification,
            fix,
            set_paused,
            restart_worker,
            set_autostart,
            track_pr,
            dry_run,
            import_old,
            open_location,
            open_url,
            locations,
        ])
        .setup(move |app| {
            // The app used to be called revwarden: carry its settings, records and secrets over before anything
            // reads them (the window decides between setup and overview from the configuration).
            let (renamed, old_autostart) = crate::rename::run();
            for m in &renamed {
                crate::info!("rename: {m}");
            }
            if old_autostart {
                if let Err(e) = app.handle().autolaunch().enable() {
                    crate::warn!("rename: could not turn on start at sign-in: {e}");
                }
            }
            let sup = Supervisor::new(Arc::new(|title, body, url| {
                osnotify::show(&title, &body, &url)
            }));
            app.manage(AppState {
                sup: sup.clone(),
                legacy: Mutex::new(vec![]),
            });
            let handle = app.handle().clone();
            let t = tray::build(&handle, &lang())?;
            status_loop(handle.clone(), t);
            if !paths::isolated() {
                crate::update::start(handle.clone());
            }
            // Remove the command-line edition's service (it holds the lock), then start reviewing.
            std::thread::spawn(move || {
                match legacy::remove_service() {
                    Ok(msgs) => {
                        // The old service started reviewing at sign-in; users who upgrade skip the setup (they are
                        // configured), so keep that behaviour by turning start-at-sign-in on in its place.
                        if !msgs.is_empty() && !paths::isolated() {
                            match handle.autolaunch().enable() {
                                Ok(()) => crate::info!("legacy: start at sign-in turned on in place of the old service"),
                                Err(e) => crate::warn!("legacy: could not turn on start at sign-in: {e}"),
                            }
                        }
                        *handle.state::<AppState>().legacy.lock().unwrap() = msgs;
                    }
                    Err(e) => crate::warn!("legacy clean-up: {e:#}"),
                }
                sup.start();
            });
            if !hidden || !supervisor::configured() {
                show_main(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Nod");

    app.run(|app, ev| match ev {
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            // the window was closed: keep reviewing in the tray (Quit in the tray menu exits with a code)
            api.prevent_exit();
        }
        RunEvent::Exit => app.state::<AppState>().sup.stop(),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_actions() {
        let mut c = Config::default();
        assert_eq!(
            fix_target(doctor::FIX_CLAUDE_LOGIN, &c),
            Some(Fix::Terminal("claude".into(), vec![]))
        );
        c.review.claude = "/opt/my tools/claude".into();
        c.review.claude_config_dir = "/p/alt".into();
        let Some(Fix::Terminal(cmd, env)) = fix_target(doctor::FIX_CLAUDE_LOGIN, &c) else {
            panic!("terminal expected")
        };
        assert!(cmd.starts_with(['"', '\'']) && cmd.contains("my tools"));
        assert_eq!(
            env,
            vec![("CLAUDE_CONFIG_DIR".to_string(), "/p/alt".to_string())]
        );
        assert!(
            matches!(fix_target(doctor::FIX_FEISHU_DOCS, &c), Some(Fix::Url(u)) if u.ends_with("feishu-setup.zh-CN.md"))
        );
        assert!(fix_target("nope", &c).is_none());
    }

    /// The Windows fix must open a console running exactly the command (regression: `start Nod …` ran a
    /// program called Nod instead).
    /// Ignored by default: it really opens a console window, which pops up on the desktop at every `cargo test`.
    /// Run it on purpose with `cargo test windows_terminal_runs_the_command -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "opens a real console window"]
    fn windows_terminal_runs_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("ran.txt");
        let cmd = format!("echo %RW_TEST%> \"{}\" & exit", out.display());
        open_terminal(&cmd, &[("RW_TEST".into(), "hello there".into())]).unwrap();
        for _ in 0..100 {
            if out.exists() && std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        assert_eq!(text.trim(), "hello there");
    }

    #[test]
    fn rows_translate_reasons() {
        let e = Entry {
            title: "t".into(),
            reasons: vec!["ci_failed".into()],
            queued_at: 5.0,
            posted_at: 9.0,
            ..Default::default()
        };
        let r = row("en", &("github".into(), "github".into()), "a/b#1", &e);
        assert_eq!(r.reasons, vec!["CI failed"]);
        assert_eq!(r.at, 9.0);
    }
}
