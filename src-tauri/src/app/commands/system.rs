//! The app itself: pause, restart the reviewing process, start at login, updates, open folders and links.

use crate::paths;
use serde_json::{json, Value};
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;

use crate::app::AppState;

#[tauri::command]
pub(crate) fn set_paused(state: State<AppState>, paused: bool) {
    let sup = state.sup.clone();
    std::thread::spawn(move || sup.set_paused(paused));
}

#[tauri::command]
pub(crate) async fn restart_worker(state: State<'_, AppState>) -> Result<(), String> {
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn set_autostart(app: AppHandle, on: bool) -> Result<(), String> {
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

#[tauri::command]
pub(crate) fn update_status() -> crate::update::State {
    crate::update::state()
}

#[tauri::command]
pub(crate) async fn check_update(app: AppHandle) -> crate::update::State {
    crate::update::check(&app).await
}

#[tauri::command]
pub(crate) async fn install_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let sup = state.sup.clone();
    crate::update::install(&app, &sup).await
}

#[tauri::command]
pub(crate) fn open_location(which: String) -> Result<(), String> {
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
pub(crate) fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("only web links can be opened".into());
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn locations() -> Value {
    json!({
        "database": crate::db::path(),
        "data": paths::data_dir(),
        "log": paths::data_dir().join("autoreview.log"),
    })
}
