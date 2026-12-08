//! Feishu sign-in for the recipient, and connecting a Feishu app without typing its ID and secret.

use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use super::settings::*;

/// The Feishu app of the window's settings (not saved yet, perhaps), with its secret from the keychain when the window
/// does not hold it.
pub(crate) fn feishu_app(cfg: Value, clear: &[String]) -> Result<(String, String, String), String> {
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
pub(crate) async fn feishu_login_start(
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
pub(crate) async fn feishu_login_poll(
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
pub(crate) async fn feishu_who(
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
pub(crate) async fn feishu_connect_start() -> Result<crate::notify::feishu_auth::DeviceCode, String>
{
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
pub(crate) async fn feishu_connect_poll(device_code: String) -> Result<FeishuConnect, String> {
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
