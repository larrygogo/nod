//! Plugin checks, model lists, manual model calls and test notifications.

use crate::{doctor, osnotify};
use serde_json::Value;

use super::settings::*;

/// Check everything the configuration uses (git, each enabled account, each engine).
#[tauri::command]
pub(crate) async fn check_tools(
    cfg: Value,
    live: bool,
    clear: Option<Vec<String>>,
) -> Result<Vec<doctor::Check>, String> {
    let c = from_window(cfg, &clear.unwrap_or_default())?;
    tauri::async_runtime::spawn_blocking(move || doctor::all(&c, live))
        .await
        .map_err(|e| e.to_string())
}

/// The last model list fetched for an engine (instant, for the model picker); `null` before the first.
#[tauri::command]
pub(crate) fn engine_models_cached(engine: String) -> Option<crate::reviewer::models::Listed> {
    crate::reviewer::models::cached(&engine)
}

/// Fetch an engine's model list now, with the window's unsaved settings (an API engine's address and key, an
/// engine's command), and keep it. A failure keeps the last list and says why.
#[tauri::command]
pub(crate) async fn engine_models(
    cfg: Value,
    engine: String,
    clear: Option<Vec<String>>,
) -> Result<crate::reviewer::models::Listed, String> {
    // from_window has already restored only the keys allowed for this
    // destination. Do not refill a cleared or moved key for discovery.
    let c = from_window(cfg, &clear.unwrap_or_default())?;
    tauri::async_runtime::spawn_blocking(move || crate::reviewer::models::refresh(&c, &engine))
        .await
        .map_err(|e| e.to_string())
}

/// Test only the selected row, using the same unsaved settings and secret bindings as a plugin check.
#[tauri::command]
pub(crate) async fn test_model(
    cfg: Value,
    engine: String,
    model: String,
    clear: Option<Vec<String>>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let c = from_window(cfg, &clear.unwrap_or_default())?;
        crate::reviewer::probe::test_model(&c, &engine, &model).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Check one plugin: a code-host account (`account` = its id in `cfg.forges`, or the implicit GitHub account) or a
/// review engine.
#[tauri::command]
pub(crate) async fn check_plugin(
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
pub(crate) async fn test_notification(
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
