//! The desktop app: start-up, the window, the tray menu's actions and the status loop. The commands the window calls
//! are in `commands`, by subject.

use crate::config;
use crate::supervisor::{self, Status, Supervisor};
use crate::{legacy, osnotify, paths, tray, util};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, RunEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

pub(crate) mod commands;
mod recent;

use commands::*;
use recent::recent_items;

/// Started at login: stay in the tray.
pub const ARG_HIDDEN: &str = "--hidden";

pub struct AppState {
    pub(crate) sup: Arc<Supervisor>,
    /// What the start-up clean-up of the command-line edition did (shown once in the window).
    pub(crate) legacy: Mutex<Vec<String>>,
}

/// Default zoom of the window's web view: 13 px body text reads like 15 px.
const UI_ZOOM: f64 = 1.15;

pub(crate) fn lang() -> String {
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
                Ok(w) => {
                    // The page is designed at 13 px; shown at 100 % it reads small on a desktop. Zooming the whole web
                    // view (not CSS zoom) keeps media queries in step, like the browser's own zoom.
                    let _ = w.set_zoom(UI_ZOOM);
                    w
                }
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

fn status_loop(app: AppHandle, t: tray::Tray) {
    std::thread::Builder::new()
        .name("status".into())
        .spawn(move || {
            let mut last: Option<(Status, String)> = None;
            let mut last_version = String::new();
            let mut last_update: Option<(Option<String>, String)> = None;
            loop {
                let Ok(reviews) = supervisor::Reviews::open() else {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                };
                let s = app.state::<AppState>().sup.status(&reviews);
                let l = reviews.cfg.language.clone();
                let recent = (reviews.version != last_version).then(|| recent_items(&reviews));
                let version = reviews.version.clone();
                drop(reviews);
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
                if let Some(Ok(items)) = recent {
                    t.set_recent(&l, &items);
                    last_version = version;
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
            view::overview,
            view::author_avatar,
            view::review_detail,
            view::preview_review_rules,
            view::review_feedback,
            view::review_lessons,
            view::revoke_lesson,
            settings::get_config,
            settings::catalog,
            settings::save_config,
            settings::export_config,
            settings::import_config,
            settings::import_old,
            feishu::feishu_login_start,
            feishu::feishu_login_poll,
            feishu::feishu_who,
            feishu::feishu_connect_start,
            feishu::feishu_connect_poll,
            github::github_session,
            github::github_login_start,
            github::github_login_poll,
            github::github_logout,
            plugins::check_tools,
            plugins::engine_models_cached,
            plugins::engine_models,
            plugins::test_model,
            plugins::check_plugin,
            plugins::test_notification,
            fix::fix,
            prs::approve_pr,
            prs::withdraw_approval,
            prs::resolve_delivery,
            prs::track_pr,
            prs::linked_review,
            prs::linked_receipt,
            prs::release_linked,
            prs::dry_run,
            system::set_paused,
            system::restart_worker,
            system::set_autostart,
            system::update_status,
            system::check_update,
            system::install_update,
            system::open_location,
            system::open_url,
            system::locations,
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
            #[cfg(windows)]
            if let Err(error) = crate::recovery::arm() {
                crate::warn!("could not start desktop recovery: {error}");
            }
            let sup = Supervisor::new(Arc::new(|title, body, url| {
                osnotify::show(&title, &body, &url)
            }));
            app.manage(AppState {
                sup: sup.clone(),
                legacy: Mutex::new(vec![]),
            });
            let handle = app.handle().clone();
            let t = tray::build(&handle, &lang(), on_menu, show_main)?;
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
    /// The commands registered in `run`, read from this file (the handler list is a macro, not a value).
    fn registered() -> Vec<String> {
        let src = include_str!("mod.rs");
        let list = src
            .split_once("generate_handler![")
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| list)
            .expect("the handler list");
        list.split(',')
            .map(|s| s.trim().rsplit("::").next().unwrap_or("").to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// Every command the window calls is registered: a command left out when moving it only fails when clicked.
    #[test]
    fn every_command_the_window_calls_is_registered() {
        let api = include_str!("../../../ui/api.ts");
        let called: Vec<&str> = regex_lite::Regex::new(r#"invoke(?:<[^(]*>)?\(\s*"([a-z_]+)""#)
            .unwrap()
            .captures_iter(api)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        assert!(called.len() > 20, "found only {called:?} in ui/api.ts");
        let have = registered();
        let missing: Vec<_> = called
            .iter()
            .filter(|c| !have.iter().any(|h| h == *c))
            .collect();
        assert!(
            missing.is_empty(),
            "called by the window but not registered: {missing:?}"
        );
    }
}
