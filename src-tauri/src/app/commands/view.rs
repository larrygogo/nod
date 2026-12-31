//! What the window shows: the overview and one row per reviewed pull request.

use crate::config;
use crate::i18n::reason_text;
use crate::migrate;
use crate::record::Entry;
use crate::supervisor::{self, Status};
use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;
use ts_rs::TS;

use crate::app::AppState;

#[derive(Serialize, TS)]
pub(crate) struct Row {
    /// Code-host account id and its kind (github, gitee, …).
    pub(crate) account: String,
    pub(crate) platform: String,
    /// Engine that produced the verdict.
    pub(crate) engine: String,
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) author: String,
    pub(crate) status: String,
    /// The pull request itself, apart from Nod's review: open | draft | merged | closed ("" = not known yet).
    pub(crate) pr_state: String,
    pub(crate) event: Option<String>,
    pub(crate) summary: Option<String>,
    pub(crate) findings: Vec<FindingView>,
    pub(crate) reasons: Vec<String>,
    pub(crate) review_url: Option<String>,
    pub(crate) error: Option<String>,
    /// While reviewing: the engine at it and its model ("" = the engine's own default).
    pub(crate) running_engine: String,
    pub(crate) running_model: String,
    /// A retry waits for the engine's quota until this time (unix seconds); 0 = not waiting for quota.
    pub(crate) wait_until: f64,
    /// An interrupted review continues by itself at this time (unix seconds); 0 = no such pause.
    pub(crate) retry_at: f64,
    /// While waiting: the engine cannot run (signed out, not installed) rather than out of quota.
    pub(crate) wait_signin: bool,
    /// The commit this record is about (short), and in full (what "Approve" in the window approves).
    pub(crate) sha: String,
    pub(crate) head: String,
    /// The outcome of the last "Approve now" (an error, or why it was refused), and whether one is running.
    pub(crate) action_msg: String,
    pub(crate) direct_busy: bool,
    /// Approvals Nod gave on this PR (its own or "Approve now") that "Withdraw approval" can dismiss.
    pub(crate) my_approvals: bool,
    /// Every review of this PR, newest first.
    pub(crate) rounds: Vec<RoundView>,
    /// This commit was not approved, but an earlier approval of yours (Nod's, or "Approve now") still counts on the
    /// code host, so the PR can be merged on it.
    pub(crate) earlier_approved: bool,
    /// The comments for this commit are on GitHub (posted while the approval waited for CI).
    pub(crate) commented: bool,
    /// The approval on record is yours by hand ("Approve now"), after Nod itself did not approve: its reasons are why
    /// Nod held back, not why the PR is unapproved.
    pub(crate) direct: bool,
    /// The AI verdict itself blocked approval (high/medium PR finding, not recommended, or unable), as opposed to
    /// policy/allowlist/CI rules alone.
    pub(crate) ai_blocked: bool,
    /// On an "always approve" rule as the config stands now: approving it is the rule, not overruling the AI.
    pub(crate) always: bool,
    pub(crate) at: f64,
    pub(crate) queued_at: f64,
    pub(crate) has_summary: bool,
    pub(crate) delivery_checks: Vec<supervisor::DeliveryCheck>,
    pub(crate) execution: Option<supervisor::ExecutionView>,
    pub(crate) checks: Vec<String>,
    pub(crate) disputed: bool,
    pub(crate) manual_review: bool,
    pub(crate) native_gemini_required: Vec<String>,
    pub(crate) linked: Option<crate::record::linked::LinkedReview>,
    pub(crate) linked_members: Vec<(String, String, Vec<crate::record::linked::ContractFact>)>,
}

/// A finding as the window shows it.
#[derive(Serialize, TS)]
pub(crate) struct FindingView {
    pub(crate) feedback: Option<crate::feedback::FeedbackView>,
    pub(crate) issue_id: String,
    pub(crate) status: String,
    pub(crate) severity: String,
    pub(crate) title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub(crate) body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub(crate) verification: Option<String>,
    pub(crate) path: String,
    pub(crate) line: u64,
    pub(crate) introduced_by_pr: bool,
    /// Task names of the checks that reported it, in a split review.
    pub(crate) found_by: Vec<String>,
}

fn redact_sensitive(s: &str) -> String {
    if crate::sensitive::detect(s).is_empty() {
        s.to_owned()
    } else {
        "[redacted]".to_owned()
    }
}

fn matches_trailing_id(s: &str, want: &str) -> bool {
    let digits_start = s
        .bytes()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |i| i + 1);
    &s[digits_start..] == want
        && (digits_start == 0
            || matches!(
                s.as_bytes()[digits_start - 1],
                b'-' | b'_' | b'/' | b'#' | b'='
            ))
}

fn review_url_matches_id(url: &str, id: u64) -> bool {
    let want = id.to_string();
    let trimmed = url.trim().trim_end_matches('/');
    // GitHub/Gitea put review ids in `#pullrequestreview-<id>`, GitLab in `#note_<id>`.
    let (without_frag, frag) = trimmed
        .rsplit_once('#')
        .map_or((trimmed, None), |(base, f)| (base, Some(f)));
    if let Some(f) = frag {
        return matches_trailing_id(f.split('?').next().unwrap_or(f), &want);
    }
    if let Some((path, query)) = without_frag.split_once('?') {
        if path.bytes().next_back().is_some_and(|b| b.is_ascii_digit())
            && matches_trailing_id(path, &want)
        {
            return true;
        }
        if query.split('&').any(|pair| {
            matches!(
                pair.split_once('='),
                Some(("review" | "review_id" | "note_id", v)) if v == want
            )
        }) {
            return true;
        }
        return false;
    }
    matches_trailing_id(without_frag, &want)
}

impl From<&crate::review::Finding> for FindingView {
    fn from(f: &crate::review::Finding) -> Self {
        let detail = |s: &str| {
            (!s.trim().is_empty() && crate::sensitive::detect(s).is_empty()).then(|| s.to_owned())
        };
        FindingView {
            feedback: None,
            issue_id: f.issue_id.clone(),
            status: f.status.clone(),
            severity: f.severity.clone(),
            title: redact_sensitive(&f.title),
            body: detail(&f.body),
            verification: detail(&f.verification),
            path: f.path.clone(),
            line: f.line,
            introduced_by_pr: f.introduced_by_pr,
            found_by: f.found_by.clone(),
        }
    }
}

/// One review of a PR (a round), as the window shows it.
#[derive(Serialize, TS)]
pub(crate) struct RoundView {
    /// The local run id used to attach the task journal to this round detail.
    pub(crate) run_id: String,
    /// The commit, short.
    pub(crate) sha: String,
    pub(crate) at: f64,
    pub(crate) engine: String,
    pub(crate) summary: String,
    /// Advisory checks for this run, included only when the detail view needs them.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub(crate) verification_notes: Option<Vec<String>>,
    pub(crate) event: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) comment_url: Option<String>,
    pub(crate) direct: bool,
    pub(crate) withdrawn: bool,
    pub(crate) model: String,
    pub(crate) error: Option<String>,
    pub(crate) tries: u32,
    pub(crate) findings: Vec<FindingView>,
    /// Input tokens of the review, how many of them came from the endpoint's prompt cache, and its output tokens; none
    /// = not known.
    pub(crate) input_tokens: Option<u64>,
    pub(crate) duration_s: Option<u64>,
    pub(crate) cached_tokens: Option<u64>,
    pub(crate) output_tokens: Option<u64>,
    pub(crate) partial_usage: bool,
    pub(crate) has_summary: bool,
    pub(crate) comments_pending: bool,
    // Match the run, even when reviewing the same commit again.
    pub(crate) current: bool,
    /// Task and Agent records for this round. Loaded by the detailed review command.
    pub(crate) execution: Option<supervisor::ExecutionView>,
}

/// A round's token counts (input, cached, output). Rounds recorded before they kept them still have them on the
/// verdict, when it is theirs.
fn tokens(e: &Entry, r: &crate::record::Round) -> (Option<u64>, Option<u64>, Option<u64>, bool) {
    match &e.verdict {
        Some(v)
            if r.input_tokens.is_none()
                && r.output_tokens.is_none()
                && r.error.is_none()
                && r.sha == e.verdict_sha
                && r.engine == v.meta.engine
                && r.summary == v.summary =>
        {
            (
                v.meta.input_tokens,
                v.meta.cached_tokens,
                v.meta.output_tokens,
                v.meta.partial_usage,
            )
        }
        _ => (
            r.input_tokens,
            r.cached_tokens,
            r.output_tokens,
            r.partial_usage,
        ),
    }
}

/// The PR's own state from the last refresh; a review that stopped because the PR went away says "closed".
pub(crate) fn pr_state(e: &Entry) -> String {
    match e.last_pr_status.as_ref() {
        Some(s) if s.state == "open" && s.draft => "draft".into(),
        Some(s) if !s.state.is_empty() => s.state.clone(),
        _ if e.status == "closed" => "closed".into(),
        _ => String::new(),
    }
}

pub(crate) fn row(lang: &str, acc: &(String, String), key: &str, e: &Entry) -> Row {
    project_row(lang, acc, key, e, Projection::Detail)
}

#[derive(PartialEq)]
pub(crate) enum Projection {
    Tray,
    List,
    Detail,
}

pub(crate) fn project_row(
    lang: &str,
    acc: &(String, String),
    key: &str,
    e: &Entry,
    projection: Projection,
) -> Row {
    let detail = projection == Projection::Detail;
    let current = e
        .rounds
        .iter()
        .rposition(|r| r.error.is_none() && r.sha == e.sha && r.run_id == e.run_id);
    // Counts, attribution and the presence of an AI summary drive the overview metrics.
    let finding = |f: &crate::review::Finding| {
        if detail {
            FindingView::from(f)
        } else {
            FindingView {
                feedback: None,
                issue_id: String::new(),
                status: String::new(),
                severity: f.severity.clone(),
                introduced_by_pr: f.introduced_by_pr,
                title: String::new(),
                body: None,
                verification: None,
                path: String::new(),
                line: 0,
                found_by: vec![],
            }
        }
    };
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
        has_summary: e.verdict.as_ref().is_some_and(|v| !v.summary.is_empty()),
        summary: e
            .verdict
            .as_ref()
            .filter(|_| detail)
            .map(|v| redact_sensitive(&v.summary)),
        findings: e
            .verdict
            .as_ref()
            .filter(|_| projection != Projection::Tray)
            .map(|v| v.findings.iter().map(finding).collect())
            .unwrap_or_default(),
        reasons: if matches!(e.status.as_str(), "posted" | "closed")
            && e.event.as_deref() == Some("APPROVE")
            && e.verdict_sha == e.sha
            && !e.coverage_blocked
            && e.verdict.as_ref().is_some_and(|v| v.dispute_only())
        {
            vec![crate::i18n::t(lang, "review.always_disputed")]
        } else {
            e.reasons.iter().map(|r| reason_text(lang, r)).collect()
        },
        review_url: e.review_url.clone(),
        error: e.error.clone(),
        wait_until: if e.waits > 0 && e.status == "retry" {
            e.retry_at
        } else {
            0.0
        },
        retry_at: if e.waits == 0 && e.waiting() && e.error.is_some() {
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
        rounds: if projection == Projection::Tray {
            Vec::new()
        } else {
            e.rounds
                .iter()
                .enumerate()
                .rev()
                .map(|(i, r)| {
                    let (input_tokens, cached_tokens, output_tokens, partial_usage) = tokens(e, r);
                    RoundView {
                        run_id: r.run_id.clone(),
                        sha: r.sha.chars().take(7).collect(),
                        at: r.at,
                        engine: r.engine.clone(),
                        has_summary: !r.summary.is_empty(),
                        summary: if detail {
                            redact_sensitive(&r.summary)
                        } else {
                            String::new()
                        },
                        verification_notes: (detail && !r.verification_notes.is_empty()).then(
                            || {
                                r.verification_notes
                                    .iter()
                                    .map(|s| redact_sensitive(s))
                                    .collect()
                            },
                        ),
                        event: r.event.clone(),
                        url: r.url.as_ref().filter(|_| detail).cloned(),
                        comment_url: r.comment_url.as_ref().filter(|_| detail).cloned(),
                        comments_pending: r.comments_pending,
                        direct: r.direct,
                        withdrawn: r.withdrawn,
                        model: r.model.clone(),
                        error: r.error.clone(),
                        tries: r.tries,
                        findings: r.findings.iter().map(finding).collect(),
                        input_tokens,
                        duration_s: r.duration_s,
                        cached_tokens,
                        output_tokens,
                        partial_usage,
                        current: current == Some(i),
                        execution: None,
                    }
                })
                .collect()
        },
        earlier_approved: e.earlier_approval_counts(),
        commented: !e.sha.is_empty() && e.comment_sha == e.sha,
        direct: e.status == "direct_approved"
            || (e.event.as_deref() == Some("APPROVE")
                && e.direct_approve_id.is_some_and(|id| {
                    e.review_url
                        .as_deref()
                        .is_some_and(|u| review_url_matches_id(u, id))
                })),
        ai_blocked: e.verdict.as_ref().is_some_and(|v| {
            !v.approve_recommended
                || !v.unable_reason.is_empty()
                || v.findings
                    .iter()
                    .any(|f| f.introduced_by_pr && (f.severity == "high" || f.severity == "medium"))
        }),
        always: false,
        delivery_checks: Vec::new(),
        execution: None,
        checks: Vec::new(),
        manual_review: e.status == "failed"
            && e.coverage_blocked
            && e.verdict_sha == e.sha
            && e.verdict.as_ref().is_some_and(|v| {
                v.partial()
                    && !v.meta.task_failed
                    && e.error.as_deref() == Some(v.unable_reason.as_str())
            }),
        // A failed task or missing coverage must still be shown even if
        // another pair of reviewers also disagreed. Recognize old verdicts
        // that predate the flag only by their exact host-generated reason.
        disputed: e.status == "failed"
            && e.coverage_blocked
            && e.verdict_sha == e.sha
            && e.verdict.as_ref().is_some_and(|v| {
                e.error.as_deref() == Some(v.unable_reason.as_str())
                    && (v.dispute_only()
                        || (!v.meta.task_failed
                            && !v.meta.disputed
                            && v.meta.required_gaps.len() == 1
                            && v.meta.unseen.is_empty()
                            && v.meta.unseen_minor.is_empty()
                            && matches!(
                                v.unable_reason.as_str(),
                                "Conflicting issue evidence. Check the original findings."
                                    | "问题归属或处理状态存在冲突，请核对原始证据。"
                            )))
            }),
        native_gemini_required: Vec::new(),
        linked: e.linked.as_ref().map(|g| {
            let mut l = g.clone();
            l.facts.clear();
            l.edges.clear();
            l
        }),
        linked_members: Vec::new(),
        queued_at: e.queued_at,
        at: e.posted_at.max(e.queued_at).max(e.direct_at),
    }
}

/// Whether a PR is on an "always approve" rule. `@me` is left unmatched: your own PRs cannot be approved by you.
pub(crate) fn on_always(cfg: &config::Config, key: &str, author: &str) -> bool {
    let repo = key.rsplit_once('#').map_or(key, |(r, _)| r);
    cfg.approve
        .always
        .iter()
        .any(|r| r.matches(repo, author, ""))
}

#[derive(Serialize, TS)]
pub(crate) struct Overview {
    pub(crate) revision: String,
    pub(crate) version: &'static str,
    pub(crate) configured: bool,
    pub(crate) status: Status,
    pub(crate) rows: Vec<Row>,
    pub(crate) legacy: Vec<String>,
    pub(crate) old_install: bool,
    pub(crate) autostart: bool,
}

#[tauri::command]
pub(crate) fn overview(
    app: AppHandle,
    state: State<AppState>,
    known_revision: Option<String>,
) -> Result<Overview, String> {
    let reviews = supervisor::Reviews::open().map_err(|e| e.to_string())?;
    let rows = if known_revision.as_ref() == Some(&reviews.version) {
        // The window already has this snapshot. Its status still changes on heartbeat / pause.
        Vec::new()
    } else {
        reviews
            .recent(usize::MAX, |acc, k, e| {
                let mut r = project_row(&reviews.cfg.language, acc, k, e, Projection::List);
                r.always = on_always(&reviews.cfg, k, &e.author);
                r
            })
            .map_err(|e| e.to_string())?
    };
    let status = state.sup.status(&reviews);
    let revision = reviews.version;
    let configured = supervisor::configured();
    Ok(Overview {
        revision,
        version: env!("CARGO_PKG_VERSION"),
        configured,
        status,
        rows,
        legacy: state.legacy.lock().unwrap().clone(),
        old_install: !configured && migrate::old_install_found(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
    })
}

#[tauri::command]
pub(crate) async fn author_avatar(
    account: String,
    author: String,
) -> Result<Option<String>, String> {
    if !crate::forge::http::valid_avatar_login(&author) {
        return Ok(None);
    }
    tauri::async_runtime::spawn_blocking(move || {
        let c = crate::config_store::load_saved(false).map_err(|e| format!("{e:#}"))?;
        let Some(mut acc) = c
            .accounts()
            .into_iter()
            .find(|a| a.enabled && a.id == account)
        else {
            return Ok(None);
        };
        let key = avatar_cache_key(&acc.id, &acc.url, &author);
        let dir = crate::paths::data_dir().join("avatars");
        let misses = avatar_misses();
        Ok(cached_avatar_at(
            &dir,
            &key,
            misses,
            crate::util::now(),
            || {
                if acc.kind == "gitlab" {
                    let token = crate::forge::account_token(&acc);
                    acc.token = token;
                }
                let forge = crate::forge::make(&acc, &c)?;
                forge.author_avatar(&author)
            },
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

const AVATAR_TTL_SECS: u64 = 7 * 86_400;
const AVATAR_MISS_SECS: f64 = 600.0;

fn avatar_cache_key(account: &str, url: &str, author: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(account.as_bytes());
    h.update(b"\0");
    h.update(url.trim().trim_end_matches('/').as_bytes());
    h.update(b"\0");
    h.update(author.to_ascii_lowercase().as_bytes());
    format!("{:x}", h.finalize())
}

fn avatar_misses() -> &'static std::sync::Mutex<std::collections::HashMap<String, f64>> {
    static MISSES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, f64>>> =
        std::sync::OnceLock::new();
    MISSES.get_or_init(Default::default)
}

fn cached_avatar_at(
    dir: &std::path::Path,
    key: &str,
    misses: &std::sync::Mutex<std::collections::HashMap<String, f64>>,
    now: f64,
    fetch: impl FnOnce() -> anyhow::Result<Option<String>>,
) -> Option<String> {
    let file = dir.join(format!("{key}.txt"));
    if let Ok(meta) = std::fs::metadata(&file) {
        let fresh = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age.as_secs() < AVATAR_TTL_SECS);
        if fresh {
            if let Ok(data) = std::fs::read_to_string(&file) {
                if data.starts_with("data:image/") {
                    misses.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
                    return Some(data);
                }
            }
        }
    }
    if misses
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .is_some_and(|&until| until > now)
    {
        return None;
    }
    match fetch() {
        Ok(Some(data)) if data.starts_with("data:image/") => {
            if std::fs::create_dir_all(dir).is_ok() {
                let tmp = dir.join(format!("{key}.{}.tmp", uuid::Uuid::new_v4()));
                if std::fs::write(&tmp, &data).is_ok() {
                    let _ = std::fs::rename(&tmp, &file);
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            misses.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
            Some(data)
        }
        Ok(_) | Err(_) => {
            let mut m = misses.lock().unwrap_or_else(|e| e.into_inner());
            if m.len() > 500 {
                m.retain(|_, &mut until| until > now);
            }
            m.insert(key.to_string(), now + AVATAR_MISS_SECS);
            None
        }
    }
}

#[tauri::command]
pub(crate) fn review_detail(account: String, key: String) -> Result<Row, String> {
    let reviews = supervisor::Reviews::open().map_err(|e| e.to_string())?;
    let (acc, entry) = reviews.detail(&account, &key).map_err(|e| e.to_string())?;
    let mut r = row(&reviews.cfg.language, &acc, &key, &entry);
    // Keep historical multi-Agent runs inspectable. The record already keeps a
    // run id for each round, so the task journal can be attached without
    // changing the review verdict format.
    for round in &mut r.rounds {
        if !round.run_id.is_empty() {
            round.execution = reviews
                .execution(&account, &key, &round.run_id)
                .map_err(|e| e.to_string())?;
        }
    }
    if let Some(g) = entry.linked.as_ref() {
        r.linked = Some(g.clone());
        for m in &g.plan.members {
            let peer = reviews
                .detail(&account, &m.key)
                .ok()
                .map(|(_, e)| e)
                .filter(|e| {
                    e.linked
                        .as_ref()
                        .is_some_and(|peer| peer.id == g.id && peer.plan == g.plan)
                });
            let (status, facts) = peer
                .map(|e| (e.status, e.linked.unwrap().facts))
                .unwrap_or_else(|| ("stale".into(), vec![]));
            r.linked_members.push((m.key.clone(), status, facts));
        }
    }
    if entry.verdict_sha == entry.sha
        && !matches!(entry.status.as_str(), "queued" | "reviewing" | "retry")
    {
        if let Some(v) = &entry.verdict {
            r.checks.clone_from(&v.meta.checks);
            r.native_gemini_required
                .clone_from(&v.meta.native_gemini_required);
            for (view, f) in r.findings.iter_mut().zip(&v.findings) {
                view.feedback = reviews
                    .feedback(&account, &key, &entry, &f.identity())
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    r.execution = reviews
        .execution(&account, &key, &entry.run_id)
        .map_err(|e| e.to_string())?;
    r.delivery_checks = reviews
        .delivery_checks(&account, &key)
        .map_err(|e| e.to_string())?;
    r.always = on_always(&reviews.cfg, &key, &entry.author);
    Ok(r)
}

#[tauri::command]
pub(crate) fn preview_review_rules(
    profile: config::quality::Quality,
    path: String,
    sample: String,
) -> Option<Vec<(String, config::Callers, String)>> {
    crate::engine::preview_rules(&profile, &path, &sample)
}

#[tauri::command]
pub(crate) fn review_feedback(
    request: crate::feedback::FeedbackRequest,
) -> Result<crate::feedback::FeedbackView, String> {
    crate::feedback::save(request).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn review_lessons(
    account: String,
    repo: String,
) -> Result<Vec<crate::feedback::Lesson>, String> {
    crate::db::open()
        .and_then(|c| crate::feedback::lessons(&c, &account, &repo, crate::util::now()))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn revoke_lesson(account: String, repo: String, event: String) -> Result<(), String> {
    crate::db::open()
        .and_then(|mut c| crate::feedback::revoke(&mut c, &account, &repo, &event))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_separate_reruns_and_only_project_finding_text_on_demand() {
        use crate::record::Round;
        let f: crate::review::Finding = serde_json::from_value(serde_json::json!({
            "issue_id": "f288ba63955c8aa6", "status": "partially_fixed",
            "path": "app.rs", "line": 9, "severity": "medium", "title": "Mismatch",
            "body": "What happened", "verification": "Checked the caller"
        }))
        .unwrap();
        let round = |run: &str| Round {
            run_id: run.into(),
            sha: "abcdef123".into(),
            findings: vec![f.clone()],
            ..Default::default()
        };
        let e = Entry {
            sha: "abcdef123".into(),
            run_id: "two".into(),
            rounds: vec![round("one"), round("two")],
            ..Default::default()
        };
        let acc = ("github".into(), "github".into());
        let list = project_row("en", &acc, "a/b#1", &e, Projection::List);
        let summary = &list.rounds[0].findings[0];
        assert!(summary.body.is_none() && summary.verification.is_none());
        assert!(summary.issue_id.is_empty() && summary.status.is_empty());
        let detail = row("en", &acc, "a/b#1", &e);
        assert!(detail.rounds[0].current);
        assert!(!detail.rounds[1].current);
        let item = &detail.rounds[0].findings[0];
        assert_eq!(item.issue_id, "f288ba63955c8aa6");
        assert_eq!(item.status, "partially_fixed");
        assert_eq!(item.body.as_deref(), Some("What happened"));
        assert_eq!(item.verification.as_deref(), Some("Checked the caller"));
        let mut secret = f;
        secret.body = format!("ghp_{}", "a".repeat(40));
        secret.title = format!("token sk-{}", "a".repeat(24));
        let view = FindingView::from(&secret);
        assert!(view.body.is_none());
        assert_eq!(view.title, "[redacted]");
    }

    #[test]
    fn verification_notes_stay_with_their_round_and_out_of_the_list() {
        use crate::record::Round;
        let e = Entry {
            sha: "head".into(),
            run_id: "new".into(),
            rounds: vec![
                Round::default(),
                Round {
                    sha: "head".into(),
                    run_id: "old".into(),
                    verification_notes: vec!["Check APNs".into()],
                    ..Default::default()
                },
                Round {
                    sha: "head".into(),
                    run_id: "new".into(),
                    verification_notes: vec![
                        "Check the archive".into(),
                        format!("ghp_{}", "a".repeat(40)),
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let acc = ("github".into(), "github".into());
        let list = project_row("en", &acc, "a/b#1", &e, Projection::List);
        assert!(list.rounds.iter().all(|r| r.verification_notes.is_none()));
        let detail = row("en", &acc, "a/b#1", &e);
        let rounds = &detail.rounds;
        assert!(rounds[0].current && !rounds[1].current);
        assert_eq!(
            rounds[0].verification_notes.as_ref().unwrap(),
            &["Check the archive", "[redacted]"]
        );
        assert_eq!(
            rounds[1].verification_notes.as_ref().unwrap(),
            &["Check APNs"]
        );
        assert!(rounds[2].verification_notes.is_none());
    }

    #[test]
    fn review_url_matches_id_checks_delimiter_and_redacts_summaries() {
        assert!(review_url_matches_id(
            "https://github.com/o/r/pull/1#pullrequestreview-1234",
            1234
        ));
        assert!(!review_url_matches_id(
            "https://github.com/o/r/pull/1#pullrequestreview-1234",
            34
        ));
        assert!(review_url_matches_id(
            "https://gitlab.com/o/r/-/merge_requests/1#note_53",
            53
        ));
        assert!(!review_url_matches_id(
            "https://gitlab.com/o/r/-/merge_requests/1#note_153",
            53
        ));
        assert!(review_url_matches_id(
            "https://gitea.example/o/r/pulls/3/reviews/41/",
            41
        ));
        assert!(review_url_matches_id(
            "https://example/o/r/pulls/3/reviews/1234?tab=diff",
            1234
        ));
        assert!(!review_url_matches_id(
            "https://example/o/r/pulls/3/reviews/1234?tab=34",
            34
        ));
        assert!(review_url_matches_id(
            "https://example/o/r/pulls/3?review=41",
            41
        ));

        let secret = format!("leaked ghp_{}", "a".repeat(40));
        let e = Entry {
            verdict: Some(crate::review::Verdict {
                summary: secret.clone(),
                ..Default::default()
            }),
            rounds: vec![crate::record::Round {
                summary: secret,
                ..Default::default()
            }],
            ..Default::default()
        };
        let r = row("en", &("github".into(), "github".into()), "a/b#1", &e);
        assert_eq!(r.summary.as_deref(), Some("[redacted]"));
        assert_eq!(r.rounds[0].summary, "[redacted]");
    }

    #[test]
    fn only_an_isolated_evidence_dispute_gets_the_manual_review_label() {
        let mut verdict = crate::review::Verdict::default();
        verdict.meta.disputed = true;
        verdict.require_manual("Disagreement".into());
        let mut e = Entry {
            status: "failed".into(),
            sha: "head".into(),
            verdict_sha: "head".into(),
            coverage_blocked: true,
            error: Some(verdict.unable_reason.clone()),
            verdict: Some(verdict),
            ..Default::default()
        };
        let project = |e: &Entry| row("en", &("github".into(), "github".into()), "a/b#1", e);
        assert!(project(&e).disputed);
        e.sha = "next".into();
        assert!(!project(&e).disputed);
        e.sha = "head".into();
        let v = e.verdict.as_mut().unwrap();
        v.require_manual("Missing evidence in another task".into());
        e.error = Some(v.unable_reason.clone());
        assert!(!project(&e).disputed);
        assert!(project(&e).manual_review);
        e.verdict.as_mut().unwrap().meta.task_failed = true;
        assert!(!project(&e).manual_review);
    }

    #[test]
    fn a_paused_review_shows_when_it_continues_and_a_quota_wait_stays_apart() {
        let mut e = Entry {
            status: "retry".into(),
            retry_at: crate::util::now() + 90.,
            error: Some("HTTP 503".into()),
            ..Default::default()
        };
        let project = |e: &Entry| {
            let r = row("en", &("github".into(), "github".into()), "a/b#1", e);
            (r.retry_at, r.wait_until)
        };
        assert_eq!(project(&e), (e.retry_at, 0.));
        e.waits = 1;
        assert_eq!(project(&e), (0., e.retry_at));
        e.waits = 0;
        e.status = "failed".into();
        assert_eq!(project(&e), (0., 0.));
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
        assert_eq!(r.queued_at, 5.0);
    }

    /// A round shows what came from the prompt cache; one recorded before rounds kept the counts takes them from its
    /// verdict, and no other round does.
    #[test]
    fn rounds_carry_their_cache_counts() {
        use crate::record::Round;
        let mut v: crate::review::Verdict = serde_json::from_value(serde_json::json!({
            "summary": "ok", "findings": [], "approve_recommended": true, "unable_reason": ""
        }))
        .unwrap();
        v.meta.engine = "api".into();
        v.meta.input_tokens = Some(1000);
        v.meta.cached_tokens = Some(900);
        v.meta.output_tokens = Some(80);
        let old = |sha: &str| Round {
            sha: sha.into(),
            engine: "api".into(),
            summary: "ok".into(),
            ..Default::default()
        };
        let e = Entry {
            title: "t".into(),
            verdict: Some(v),
            verdict_sha: "c2".into(),
            rounds: vec![
                old("c1"),
                Round {
                    input_tokens: Some(50),
                    cached_tokens: None,
                    ..old("c1")
                },
                old("c2"),
            ],
            ..Default::default()
        };
        let r = row("en", &("github".into(), "github".into()), "a/b#1", &e);
        let list = project_row(
            "en",
            &("github".into(), "github".into()),
            "a/b#1",
            &e,
            Projection::List,
        );
        assert!(list.has_summary && list.summary.is_none());
        assert!(list
            .rounds
            .iter()
            .all(|x| x.has_summary && x.summary.is_empty()));
        assert_eq!(list.rounds[0].input_tokens, Some(1000));
        assert_eq!(r.summary.as_deref(), Some("ok"));
        assert_eq!(r.rounds[0].summary, "ok");
        let got: Vec<_> = r
            .rounds
            .iter()
            .map(|x| (x.input_tokens, x.cached_tokens, x.output_tokens))
            .collect();
        assert_eq!(
            got,
            vec![
                (Some(1000), Some(900), Some(80)),
                (Some(50), None, None),
                (None, None, None)
            ]
        );
    }

    #[test]
    fn caches_avatars_and_backs_off_on_misses() {
        let dir = tempfile::tempdir().unwrap();
        let misses = std::sync::Mutex::new(std::collections::HashMap::new());
        let key = avatar_cache_key("gh", "https://github.com/", "Alice");
        assert_eq!(key, avatar_cache_key("gh", "https://github.com", "alice"));
        assert_ne!(
            key,
            avatar_cache_key("gh", "https://ghe.example.com", "alice")
        );
        let calls = std::cell::Cell::new(0);
        let miss = cached_avatar_at(dir.path(), &key, &misses, 100.0, || {
            calls.set(calls.get() + 1);
            Ok(None)
        });
        assert_eq!((miss, calls.get()), (None, 1));
        // Within negative-cache window, fetch is skipped.
        let miss2 = cached_avatar_at(dir.path(), &key, &misses, 200.0, || {
            calls.set(calls.get() + 1);
            Ok(Some("data:image/gif;base64,R0lG".into()))
        });
        assert_eq!((miss2, calls.get()), (None, 1));
        // After expiry, fetch runs and persists to disk.
        let hit = cached_avatar_at(dir.path(), &key, &misses, 800.0, || {
            calls.set(calls.get() + 1);
            Ok(Some("data:image/gif;base64,R0lG".into()))
        });
        assert_eq!(
            (hit.as_deref(), calls.get()),
            (Some("data:image/gif;base64,R0lG"), 2)
        );
        // Subsequent call reads from disk without fetching.
        let cached = cached_avatar_at(dir.path(), &key, &misses, 900.0, || {
            calls.set(calls.get() + 1);
            Ok(None)
        });
        assert_eq!(
            (cached.as_deref(), calls.get()),
            (Some("data:image/gif;base64,R0lG"), 2)
        );
    }
}
