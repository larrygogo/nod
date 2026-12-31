//! Acting on pull requests from the window: approve or withdraw by hand, review one by hand, a dry run.

use crate::engine::linked::{self, LinkedPreview};
use crate::record::Entry;
use crate::supervisor;
use crate::{util, worker};
use serde_json::Value;
use std::process::Stdio;

use super::view::*;
use crate::app::lang;

/// Review a PR nobody asked you to review (a link handed over in chat): checked here so a mistake shows at once,
/// then queued for the account's worker, which wakes up for it and applies the usual approval rules.
/// "Approve" in the window: approve exactly `sha` of `key` as you, like the button on the Feishu card. The account's
/// worker does it (it owns the PR's record) and is woken at once; the outcome shows on the record.
#[tauri::command]
pub(crate) fn approve_pr(account: String, key: String, sha: String) -> Result<(), String> {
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
pub(crate) fn withdraw_approval(account: String, key: String) -> Result<(), String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "-_.#/".contains(c);
    if key.is_empty() || !key.chars().all(ok) {
        return Err("bad PR".into());
    }
    hand_to_worker(&account, &format!("withdraw {key}"))
}

#[tauri::command]
pub(crate) fn resolve_delivery(
    account: String,
    key: String,
    id: String,
    resume: bool,
) -> Result<(), String> {
    if key.is_empty()
        || key.chars().any(|c| c.is_whitespace() || c.is_control())
        || crate::forge::split_key(&key).is_err()
        || id.len() != 32
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("bad PR or delivery ID".into());
    }
    let action = if resume { "resume" } else { "handled" };
    hand_to_worker(&account, &format!("delivery {key} {id} {action}"))
}

/// One request for the account's worker (see `Daemon::take_approvals`), and wake it.
pub(crate) fn hand_to_worker(account: &str, line: &str) -> Result<(), String> {
    crate::db::hand_over(
        &crate::db::path(),
        account,
        crate::db::kind::APPROVE,
        &[line.to_string()],
    )
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn track_pr(
    pr: String,
    account: Option<String>,
    again: Option<bool>,
    engine: Option<String>,
    model: Option<String>,
) -> Result<String, String> {
    let c = crate::config_store::load_saved(false).map_err(|e| format!("{e:#}"))?;
    let mut routing = c.clone();
    if let Some(id) = account {
        let selected = c
            .accounts()
            .into_iter()
            .find(|item| item.enabled && item.id == id)
            .ok_or_else(|| format!("Account unavailable: {id}"))?;
        routing.forges = vec![selected];
    }
    let (acc, r, n) = crate::forge::resolve(&routing, &pr).map_err(|e| format!("{e:#}"))?;
    let key = format!("{r}#{n}");
    if crate::db::open()
        .and_then(|c| crate::db::review(&c, &acc.id, &key))
        .and_then(|row| row.map(|s| crate::record::parse_entry(&s)).transpose())
        .map_err(|e| e.to_string())?
        .is_some_and(|e| e.linked.is_some())
    {
        return Err(if c.language == "en" {
            "Review the linked group again or release it first."
        } else {
            "请在评审详情中复审整组或先解除联审。"
        }
        .into());
    }
    let (cc, mut acc2, r2) = (c.clone(), acc.clone(), r.clone());
    let zh = c.language != "en";
    let msg = move |z: &str, e: &str| if zh { z.to_string() } else { e.to_string() };
    let problem =
        tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, String> {
            // Only look up a stored token for the saved account, never for an edited plugin form.
            if acc2.kind == "gitlab" {
                let token = crate::forge::account_token(&acc2);
                acc2.token = token;
            }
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
pub(crate) async fn dry_run(pr: String) -> Result<Value, String> {
    let c = crate::config_store::load_saved(false).map_err(|e| format!("{e:#}"))?;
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
        let out = util::reader(child.stdout.take().unwrap(), util::STDOUT_LIMIT);
        let err = util::reader(child.stderr.take().unwrap(), util::STDERR_LIMIT);
        child.wait().map_err(|e| e.to_string())?;
        let text = util::collect_output(out).map_err(|e| e.to_string())?;
        let stderr = util::collect_output(err).map_err(|e| e.to_string())?;
        let v = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v["type"] == "result")
            .ok_or_else(|| {
                let err = stderr.trim().to_string();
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

/// Preview and submission both resolve the saved account and re-fetch
/// members. The client cannot supply a plan, identity or authoritative SHA.
#[tauri::command]
pub(crate) async fn linked_review(
    account: String,
    links: Vec<String>,
    fields: Vec<String>,
    version: String,
) -> Result<LinkedPreview, String> {
    tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<LinkedPreview> {
        let mut c = crate::vault::load()?;
        let acc = c
            .accounts()
            .into_iter()
            .find(|a| a.enabled && a.id == account)
            .ok_or_else(|| anyhow::anyhow!("Account unavailable"))?;
        c.forges = vec![acc.clone()];
        c.validate_account(&acc)?;
        let forge = crate::forge::make(&acc, &c)?;
        let mut p = linked::preview(
            &c,
            &account,
            forge.as_ref(),
            &crate::db::open()?,
            &links,
            fields,
        )?;
        if !version.is_empty() && p.issues.is_empty() {
            if p.version != version {
                p.issues.push(
                    if c.language == "en" {
                        "The preview changed. Check it before starting."
                    } else {
                        "预览版本已变化，请核对后再启动。"
                    }
                    .into(),
                );
            } else {
                p.ticket = uuid::Uuid::new_v4().to_string();
                let request = linked::Request {
                    id: p.ticket.clone(),
                    plan: p.plan.clone(),
                    release: false,
                };
                crate::db::hand_over(
                    &crate::db::path(),
                    &account,
                    crate::db::kind::LINKED,
                    &[serde_json::to_string(&request)?],
                )?;
            }
        }
        Ok(p)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn linked_receipt(ticket: String) -> Option<String> {
    uuid::Uuid::parse_str(&ticket).ok()?;
    crate::db::value(&format!("linked/{ticket}"))
}

#[tauri::command]
pub(crate) fn release_linked(account: String, key: String, id: String) -> Result<String, String> {
    let run = || -> anyhow::Result<String> {
        let row = crate::db::review(&crate::db::open()?, &account, &key)?
            .ok_or_else(|| anyhow::anyhow!("Review unavailable"))?;
        let group = crate::record::parse_entry(&row)?
            .linked
            .filter(|g| g.id == id && g.plan.account == account)
            .ok_or_else(|| anyhow::anyhow!("Group changed"))?;
        let request = linked::Request {
            id: id.clone(),
            plan: group.plan,
            release: true,
        };
        crate::db::remove_value(&format!("linked/{id}"))?;
        crate::db::hand_over(
            &crate::db::path(),
            &account,
            crate::db::kind::LINKED,
            &[serde_json::to_string(&request)?],
        )?;
        Ok(id)
    };
    run().map_err(|e| e.to_string())
}
