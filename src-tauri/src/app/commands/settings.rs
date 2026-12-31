//! The settings: read, check and save the window's draft, export and import, the plugin catalog, old-data import.

use crate::config::{self, Config};
use crate::{migrate, paths, util};
use serde_json::{json, Value};
use tauri::State;

use crate::app::{lang, AppState};

/// The saved configuration for the window, without secrets (`secrets` says which ones are set). A file that cannot be
/// read is reported next to the defaults instead of failing, so the window can still open Settings and repair it.
#[tauri::command]
pub(crate) fn get_config() -> Value {
    match crate::config_store::load_saved(false) {
        Ok(c) => {
            json!({"config": crate::vault::redacted(&c), "secrets": crate::vault::present(&c), "error": null})
        }
        Err(e) => json!({"config": Config::default(), "secrets": {}, "error": format!("{e:#}")}),
    }
}

/// A configuration from the window, with the secrets it was not shown filled back in from the keychain (except the
/// ones the user cleared, keychain names in `clear`).
pub(crate) fn from_window(mut v: Value, clear: &[String]) -> Result<Config, String> {
    // Only the window's explicit "use /v1beta" action sets this transient
    // list. Never read it from imported TOML or persist it with the config.
    let native: Vec<String> = v
        .as_object_mut()
        .and_then(|obj| obj.remove("_geminiNative"))
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let mut c: Config = serde_json::from_value(v).map_err(|e| e.to_string())?;
    c.upgrade();
    let current = crate::config_store::load_saved(false).unwrap_or_default();
    crate::vault::keep_window_keys(&mut c, &current, clear, &native);
    Ok(c)
}

/// The plugin catalog in `lang` (the window's current language, which may not be saved yet).
#[tauri::command]
pub(crate) fn catalog(lang: Option<String>) -> Vec<crate::plugins::form::Plugin> {
    crate::catalog::catalog(&lang.unwrap_or_else(self::lang))
}

/// Keep a copy of a saved configuration that cannot be read before it is replaced, so nothing is lost silently.
pub(crate) fn back_up_broken_config() {
    if let (Some(text), Err(_)) = (
        crate::db::config_text(),
        crate::config_store::load_saved(false),
    ) {
        let key = format!("config.broken-{}", util::now() as u64);
        if crate::db::set_value(&key, &text).is_ok() {
            crate::warn!("unreadable configuration kept in the database as {key}");
        }
    }
}

pub(crate) fn parse_config(v: Value, clear: &[String]) -> Result<Config, String> {
    let c = from_window(v, clear)?;
    c.validate_api_selection().map_err(|e| e.to_string())?;
    c.validate().map_err(|e| format!("{e:#}"))
}

fn forget_removed_github_accounts(previous: &Config, next: &Config) {
    // a removed GitHub account takes its sign-in with it (re-adding the same id must not revive it)
    let ids: Vec<String> = next.accounts().into_iter().map(|a| a.id).collect();
    for a in previous.accounts() {
        if a.kind == "github" && !ids.contains(&a.id) {
            crate::forge::github_auth::forget(&a.id);
        }
    }
}

/// Save: secrets go to the keychain, everything else to the database; then reviewing restarts with the new settings.
/// Returns the secret fields that had to stay in the file because the keychain is unavailable.
#[tauri::command]
pub(crate) async fn save_config(
    state: State<'_, AppState>,
    cfg: Value,
    clear: Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let c = parse_config(cfg, &clear.unwrap_or_default())?;
    let previous = crate::config_store::load_saved(false).unwrap_or_default();
    back_up_broken_config();
    let (disk, kept) = crate::vault::stash(&c, &previous);
    crate::config_store::save(&disk).map_err(|e| format!("{e:#}"))?;
    forget_removed_github_accounts(&previous, &c);
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())?;
    Ok(kept)
}

/// "Export": the saved settings as a TOML file in Downloads, shown in the file manager. Secrets in the keychain are not
/// in it. Returns where it went.
#[tauri::command]
pub(crate) fn export_config() -> Result<String, String> {
    let c = crate::config_store::load_saved(false).map_err(|e| format!("{e:#}"))?;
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
pub(crate) async fn import_config(
    state: State<'_, AppState>,
    text: String,
) -> Result<Vec<String>, String> {
    let mut c = config::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{e:#}"))?;
    let previous = crate::config_store::load_saved(false).unwrap_or_default();
    crate::vault::keep_unchanged(&mut c, &previous, &[]);
    c.validate_api_selection().map_err(|e| e.to_string())?;
    let c = c.validate().map_err(|e| format!("{e:#}"))?;
    back_up_broken_config();
    let (disk, kept) = crate::vault::stash(&c, &previous);
    crate::config_store::save(&disk).map_err(|e| format!("{e:#}"))?;
    forget_removed_github_accounts(&previous, &c);
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())?;
    Ok(kept)
}

#[tauri::command]
pub(crate) async fn import_old(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let msgs = migrate::run(None).map_err(|e| format!("{e:#}"))?;
        sup.restart();
        Ok(msgs)
    })
    .await
    .map_err(|e| e.to_string())?
}
