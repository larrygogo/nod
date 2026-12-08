//! The tray's "recent reviews" submenu: the same words for a review as the window's list.

use crate::supervisor;

use crate::app::commands::view::*;

/// The five latest reviews for the tray menu: the outcome in words and the title, with the review's (or PR's) link.
pub(crate) fn recent_items(lang: &str) -> Vec<(String, String)> {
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
pub(crate) fn tray_word(lang: &str, r: &Row) -> &'static str {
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
pub(crate) fn tray_items_say_what_the_window_says() {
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
