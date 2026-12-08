//! GitHub sign-in (device flow) and the session of each GitHub account.

use serde::Serialize;
use serde_json::Value;
use tauri::State;
use ts_rs::TS;

use crate::app::AppState;

/// The GitHub account the window is editing (possibly not saved yet): id, address and settings are all sign-in needs.
pub(crate) fn github_account(account: Value) -> Result<crate::config::ForgeAccount, String> {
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
pub(crate) fn github_session(account: Value) -> Result<GithubSession, String> {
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
pub(crate) async fn github_login_start(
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
pub(crate) async fn github_login_poll(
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
pub(crate) async fn github_logout(
    state: State<'_, AppState>,
    account: Value,
) -> Result<(), String> {
    let a = github_account(account)?;
    crate::forge::github_auth::forget(&a.id);
    crate::info!("github: account {} signed out", a.id);
    // the worker must stop acting as this user right away, not when its cached token runs out
    let sup = state.sup.clone();
    tauri::async_runtime::spawn_blocking(move || sup.restart())
        .await
        .map_err(|e| e.to_string())
}
