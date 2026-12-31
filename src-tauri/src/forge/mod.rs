//! Code hosts ("forges"): GitHub, GitLab, Gitee, Gitea/Forgejo and external plugins, behind one trait so the engine does
//! not care where a pull request lives (and can be tested without the network).

pub mod external;
pub mod gitea;
pub mod gitee;
pub mod github;
pub mod github_auth;
pub mod gitlab;
pub mod http;
pub(crate) mod parts;
pub mod registry;

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    pub run_key: Option<String>,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub author: String,
    pub url: String,
    pub head: String,
    pub base: String,
    /// Target tip reported by the host. Some forges only report the ref.
    pub base_sha: String,
    pub draft: bool,
    /// open | closed | merged
    pub state: String,
    pub body: String,
}

impl Pr {
    pub fn tracking_key(&self) -> String {
        self.run_key.clone().unwrap_or_else(|| self.key())
    }

    pub fn key(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }
}

/// What a notification shows about the PR right now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrStatus {
    pub state: String,
    pub draft: bool,
    pub decision: String,
    pub head: String,
    pub ci: String,
    pub title: String,
    pub url: String,
    pub author: String,
    #[serde(default)]
    pub additions: Option<u64>,
    #[serde(default)]
    pub deletions: Option<u64>,
    #[serde(default)]
    pub changed_files: Option<u64>,
    #[serde(default)]
    pub head_ref: String,
    #[serde(default)]
    pub base_ref: String,
    /// Whether your own approval still stands on the code host (GitHub: your latest approve/request-changes review is
    /// an approval, not dismissed by a new commit or by hand). None where the host does not say (Gitea, Gitee): then
    /// `decision` and Nod's own record stand in.
    #[serde(default)]
    pub mine_approved: Option<bool>,
}

pub type DiffLines = HashMap<String, HashSet<u64>>;

/// Resolve a code-host account token at the forge boundary.
///
/// Persisted account data stays in the configuration domain. Keychain access is
/// deliberately kept here with the code-host adapters that consume the token.
pub fn account_token(account: &crate::config::ForgeAccount) -> String {
    if !account.token.is_empty() {
        return account.token.clone();
    }
    crate::secrets::get(&account.secret_name()).unwrap_or_default()
}

/// How much of a PR's discussion is given to the reviewer (the newest part).
pub const DISCUSSION_CHARS: usize = 12000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReviewReceipt {
    pub url: String,
    pub id: u64,
    pub event: String,
}

impl ReviewReceipt {
    /// GitHub and Gitea both expose atomic reviews with these fields. Never
    /// infer success from an ordinary comment, a similar message or a timestamp.
    pub fn match_page(
        found: &mut Option<Self>,
        rows: &[Value],
        pr: &Pr,
        me: &str,
        marker: &str,
    ) -> Result<()> {
        for row in rows {
            if !row["user"]["login"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.eq_ignore_ascii_case(me))
                || row["commit_id"] != pr.head
                || row["body"].as_str().and_then(|s| s.lines().last()) != Some(marker)
            {
                continue;
            }
            let event = match row["state"].as_str() {
                Some("APPROVED") => "APPROVE",
                Some("COMMENTED" | "COMMENT") => "COMMENT",
                _ => anyhow::bail!("cannot confirm the review state"),
            };
            anyhow::ensure!(found.is_none(), "multiple matching reviews");
            *found = Some(Self {
                id: row["id"]
                    .as_u64()
                    .filter(|id| *id != 0)
                    .ok_or_else(|| anyhow!("missing review ID"))?,
                url: row["html_url"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("missing review URL"))?
                    .into(),
                event: event.into(),
            });
        }
        Ok(())
    }
}

/// Only an explicit rejection can permit a second POST after an attempted write.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rejection {
    InlineLocation,
    Approval,
    RetryLater,
    Other,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "review rejected ({self:?})")
    }
}

impl std::error::Error for Rejection {}

pub trait Forge: Send + Sync {
    fn current_user(&self) -> Result<String>;
    fn fetch_pr(&self, repo: &str, number: u64) -> Result<Pr>;
    /// Open PRs where you are a requested reviewer; `teams` also includes requests to teams you belong to.
    fn requested_prs(&self, teams: bool) -> Result<Vec<(String, u64)>>;
    /// success | failure | pending | none
    fn ci_state(&self, pr: &Pr) -> Result<String>;
    fn pr_status(&self, repo: &str, number: u64) -> Result<PrStatus>;
    fn discussion(&self, pr: &Pr) -> Result<String>;
    /// The current account's marked comment and its text, without the marker.
    fn find_progress(&self, _pr: &Pr, _me: &str) -> Result<Option<(u64, String)>> {
        Ok(None)
    }
    /// Create a progress comment or edit the given id. Optional for external hosts.
    fn progress_comment(&self, _pr: &Pr, _id: Option<u64>, _text: &str) -> Result<Option<u64>> {
        Ok(None)
    }
    fn diff_lines(&self, pr: &Pr) -> Result<DiffLines>;
    /// Returns (html_url, review id).
    fn post_review(&self, pr: &Pr, review: &Value) -> Result<(String, u64)> {
        // Standalone adapter calls retain their original commit markers.
        // The engine uses post_parts with durable checkpoints for these hosts.
        self.post_parts(
            pr,
            review,
            &mut parts::Writer {
                id: "",
                progress: parts::Progress::default(),
                save: &mut |_| Ok(()),
                check: &|_| Ok(()),
            },
        )
    }
    /// Durable delivery is supported for atomic reviews with lookup or for
    /// hosts implementing the per-request protocol below.
    fn review_endpoint(&self) -> Option<&str> {
        None
    }
    fn supports_review_marker(&self) -> bool {
        true
    }
    fn multipart(&self) -> bool {
        false
    }
    fn post_parts(
        &self,
        _pr: &Pr,
        _review: &Value,
        _writer: &mut parts::Writer<'_>,
    ) -> Result<(String, u64)> {
        anyhow::bail!("multi-request reviews are unavailable for this host")
    }
    fn lookup_review(&self, _pr: &Pr, _me: &str, _marker: &str) -> Result<Option<ReviewReceipt>> {
        Ok(None)
    }
    /// Whether this review created an approval that Nod can track for withdrawal.
    /// Some hosts keep a single vote per user, which may already exist.
    fn owns_approval(&self, _id: u64) -> bool {
        true
    }
    /// (id, state) of every review on the PR.
    fn list_reviews(&self, pr: &Pr) -> Result<Vec<(u64, String)>>;
    fn dismiss_review(&self, pr: &Pr, id: u64, message: &str) -> Result<()>;
    /// Where to fetch the repository from, and how to authenticate.
    fn remote(&self, repo: &str) -> Result<Remote>;
    /// The ref that holds the head of pull request `number` (fetched into the local mirror).
    fn head_ref(&self, number: u64) -> String {
        format!("refs/pull/{number}/head")
    }
    /// The author's avatar as a validated `data:image/...;base64,...` URI, when the host exposes one.
    fn author_avatar(&self, _login: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

const PROGRESS_MARK: &str = "<!-- nod:review-progress -->";

fn is_progress(body: &str) -> bool {
    body.trim_start().starts_with(PROGRESS_MARK)
}

fn progress_text(body: &str) -> Option<String> {
    Some(
        body.trim_start()
            .strip_prefix(PROGRESS_MARK)?
            .trim()
            .replace("\r\n", "\n"),
    )
}

fn my_progress(comments: &[Value], me: &str) -> Option<(u64, String)> {
    comments.iter().find_map(|c| {
        let author = c["user"]["login"].as_str()?;
        if !author.eq_ignore_ascii_case(me) {
            return None;
        }
        Some((c["id"].as_u64()?, progress_text(c["body"].as_str()?)?))
    })
}

/// GitHub and Gitea use issue comments for PRs. Gitee has a separate pull comment endpoint.
fn write_progress(
    pr: &Pr,
    resource: &str,
    id: Option<u64>,
    text: &str,
    send: impl FnOnce(&str, &str, &Value) -> Result<Value>,
) -> Result<Option<u64>> {
    let base = format!("/repos/{}/{resource}", pr.repo);
    let data = serde_json::json!({"body": format!("{PROGRESS_MARK}\n{text}")});
    if let Some(id) = id {
        send("PATCH", &format!("{base}/comments/{id}"), &data)?;
        return Ok(Some(id));
    }
    let created = send("POST", &format!("{base}/{}/comments", pr.number), &data)?;
    let id = created["id"]
        .as_u64()
        .ok_or_else(|| anyhow!("missing progress comment id"))?;
    Ok(Some(id))
}

/// GitHub asked to slow down (its secondary limit, or the hourly allowance used up): Nod pauses and carries on by
/// itself, nothing to fix.
pub fn is_rate_limited(raw: &str) -> bool {
    let r = raw.to_lowercase();
    raw.contains(github::RATE_LIMITED)
        || r.contains("secondary rate limit")
        || r.contains("api rate limit exceeded")
}

/// Whether an error is a network hiccup that the next poll may well not have.
pub fn is_network(raw: &str) -> bool {
    let r = raw.to_lowercase();
    [
        "timeout",
        "timed out",
        "eof",
        "connection",
        "dial tcp",
        "tls",
        "network",
        "resolve",
        "no such host",
        "cannot reach github",
    ]
    .iter()
    .any(|k| r.contains(k))
}

/// How to get a repository's code.
#[derive(Debug, Clone, PartialEq)]
pub enum Remote {
    /// Plain git over HTTPS; `header` (e.g. `Authorization: Bearer …`) is passed to git through the environment, never
    /// on the command line or in the repository's config.
    Git { url: String, header: Option<String> },
}

/// `owner/repo#12` (any number of path segments) as stored in state files.
pub fn split_key(key: &str) -> Result<(String, u64)> {
    let (repo, n) = key
        .rsplit_once('#')
        .ok_or_else(|| anyhow!("bad key {key:?}"))?;
    let n: u64 = n.parse().map_err(|_| anyhow!("bad PR number in {key:?}"))?;
    let valid_seg = |seg: &str| {
        !matches!(seg, "" | "." | "..")
            && !seg
                .chars()
                .any(|c| matches!(c, '?' | '#' | '@' | '\\') || c.is_whitespace() || c.is_control())
    };
    if repo.split('/').count() < 2 || !repo.split('/').all(valid_seg) {
        return Err(anyhow!("bad key {key:?}"));
    }
    Ok((repo.to_string(), n))
}

/// Pasted text cut down to the PR reference in it: surrounding spaces, quotes, brackets and punctuation go; a link
/// inside a sentence ("please look at https://… thanks") is picked out; `github.com/o/r/pull/1` gets its scheme.
pub fn clean_ref(text: &str) -> String {
    let trim = |s: &str| {
        s.trim_matches(|c: char| {
            c.is_whitespace()
                || "\"'`<>()[]{}“”‘’「」『』（）【】《》,，.。;；:：!！?？、".contains(c)
        })
        .to_string()
    };
    let t = text.trim();
    // ASCII lowercasing keeps byte offsets, so the index found in `low` is valid in `t`
    let low = t.to_ascii_lowercase();
    if let Some(i) = low.find("https://").or_else(|| low.find("http://")) {
        let url: String = t[i..]
            .chars()
            .take_while(|c| {
                !c.is_whitespace() && !"\"'`<>“”‘’「」（）【】《》，。；！？、".contains(*c)
            })
            .collect();
        return trim(&url);
    }
    let t = trim(t);
    // a link without its scheme: host/owner/repo/pull/12
    let first = t.split('/').next().unwrap_or("");
    if first.contains('.') && t.split('/').count() >= 5 {
        return format!("https://{t}");
    }
    // owner/repo#12 with stray spaces ("owner/repo #12")
    t.split_whitespace().collect()
}

/// Host, repository path and local number of a pull or merge request.
pub fn parse_url(s: &str) -> Option<(String, String, u64)> {
    parse_link(s).map(|(host, repo, number, _)| (host, repo, number))
}

/// The last field identifies MR links for routing accounts on the same host.
/// Ignore tabs after the number, query parameters and fragments.
fn parse_link(s: &str) -> Option<(String, String, u64, bool)> {
    let s = clean_ref(s);
    let rest = s
        .split_once("://")
        .map(|(scheme, r)| (scheme.to_ascii_lowercase(), r));
    let rest = match rest {
        Some((sc, r)) if sc == "https" || sc == "http" => r,
        _ => return None,
    };
    let rest = rest.split(['?', '#']).next()?.trim_end_matches('/');
    let (host, path) = rest.split_once('/')?;
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let at = (0..parts.len().saturating_sub(1)).rev().find(|&i| {
        matches!(parts[i], "pull" | "pulls" | "merge_requests")
            && parts[i + 1].parse::<u64>().is_ok()
    })?;
    let n: u64 = parts[at + 1].parse().ok()?;
    let mr = parts[at] == "merge_requests";
    let end = if mr && at > 0 && parts[at - 1] == "-" {
        at - 1
    } else {
        at
    };
    (end >= 2).then(|| (host.to_lowercase(), parts[..end].join("/"), n, mr))
}
#[cfg(test)]
pub fn parse_key(s: &str) -> Result<(String, u64)> {
    let s = s.trim().trim_end_matches('/');
    let (repo, num) = if let Some(rest) = s.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 4 && parts[2] == "pull" {
            (format!("{}/{}", parts[0], parts[1]), parts[3])
        } else {
            return Err(anyhow!(
                "expected owner/repo#123 or a pull request URL, got {s:?}"
            ));
        }
    } else if let Some((r, n)) = s.split_once('#') {
        (r.to_string(), n)
    } else {
        return Err(anyhow!(
            "expected owner/repo#123 or a pull request URL, got {s:?}"
        ));
    };
    let ok = repo.split('/').count() == 2
        && repo
            .split('/')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)));
    let n: u64 = num.parse().map_err(|_| anyhow!("bad PR number in {s:?}"))?;
    if !ok {
        return Err(anyhow!(
            "expected owner/repo#123 or a pull request URL, got {s:?}"
        ));
    }
    Ok((repo, n))
}

/// Right-side line numbers inside diff hunks (added or context lines) — the only lines GitHub accepts comments on.
pub fn commentable_lines(patch: &str) -> HashSet<u64> {
    right_side_lines(patch).map(|(number, _)| number).collect()
}

/// The text retains its diff prefix so callers can distinguish additions from context.
pub(crate) fn right_side_lines(patch: &str) -> impl Iterator<Item = (u64, &str)> {
    let mut cur: Option<u64> = None;
    patch.lines().filter_map(move |raw| {
        if let Some(rest) = raw.strip_prefix("@@ -") {
            // @@ -a,b +c,d @@
            cur = rest
                .split_once(" +")
                .and_then(|(_, r)| r.split([',', ' ']).next())
                .and_then(|n| n.parse().ok());
            return None;
        }
        if raw.starts_with("diff --git ") {
            cur = None;
        }
        let c = cur?;
        if !raw.starts_with(['+', ' ']) {
            return None;
        }
        cur = c.checked_add(1);
        Some((c, raw))
    })
}

/// Only the newest run of each check. A re-run, or a run cancelled because a newer one started on the same commit,
/// leaves the older run behind; GitHub's own checks list shows just the newest one per check, and so does this.
/// Runs are told apart by name and the app that made them, newest by the larger id. Runs without a name are kept.
pub fn latest_runs(runs: &[Value]) -> Vec<&Value> {
    let mut newest: HashMap<(String, i64), usize> = HashMap::new();
    let mut out: Vec<&Value> = vec![];
    for r in runs {
        let Some(name) = r["name"].as_str() else {
            out.push(r);
            continue;
        };
        let key = (name.to_string(), r["app"]["id"].as_i64().unwrap_or(0));
        let id = r["id"].as_i64().unwrap_or(0);
        match newest.get(&key) {
            Some(&i) if out[i]["id"].as_i64().unwrap_or(0) >= id => {}
            Some(&i) => out[i] = r,
            None => {
                newest.insert(key, out.len());
                out.push(r);
            }
        }
    }
    out
}

/// Which account a PR typed by hand belongs to: a link picks the account on that host; `repo#123` means the first
/// enabled account. GitLab's `group/project!123` picks the first enabled GitLab account.
pub fn resolve(
    cfg: &crate::config::Config,
    text: &str,
) -> Result<(crate::config::ForgeAccount, String, u64)> {
    let accounts: Vec<_> = cfg.accounts().into_iter().filter(|a| a.enabled).collect();
    let host_of = |a: &crate::config::ForgeAccount| {
        let u = a.url.trim();
        if u.is_empty() {
            registry::builtin(&a.kind)
                .map(|b| b.default_host.to_string())
                .unwrap_or_default()
        } else {
            u.trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .split('/')
                .next()
                .unwrap_or("")
                .to_string()
        }
    };
    if let Some((host, repo, n, mr)) = parse_link(text) {
        let (acc, repo) = accounts
            .iter()
            .filter(|a| host_of(a).eq_ignore_ascii_case(&host) && (a.kind == "gitlab") == mr)
            .filter_map(|a| {
                // Self-managed GitLab may be mounted at e.g. https://example.org/gitlab.
                let path = if mr {
                    gitlab::project_path(&a.url, &repo)?
                } else {
                    &repo
                };
                path.contains('/').then_some((a, path))
            })
            .min_by_key(|(_, path)| path.len())
            .ok_or_else(|| anyhow!("no enabled code host account for {host}"))?;
        return Ok((acc.clone(), repo.into(), n));
    }
    let key = clean_ref(text);
    if let Some((repo, iid)) = key.rsplit_once('!') {
        let (repo, n) = split_key(&format!("{repo}#{iid}"))?;
        let acc = accounts
            .iter()
            .find(|a| a.kind == "gitlab")
            .ok_or_else(|| anyhow!("no enabled GitLab account"))?;
        return Ok((acc.clone(), repo, n));
    }
    let (repo, n) = split_key(&key).map_err(|_| {
        anyhow!(
            "expected owner/repo#123, group/project!123 or a PR/MR link, got {:?}",
            text.trim()
        )
    })?;
    let acc = accounts
        .first()
        .ok_or_else(|| anyhow!("no enabled code host account"))?;
    Ok((acc.clone(), repo, n))
}

/// The accounts configured in `[[forges]]`, as forge implementations.
pub fn make(
    acc: &crate::config::ForgeAccount,
    cfg: &crate::config::Config,
) -> anyhow::Result<std::sync::Arc<dyn Forge>> {
    use std::sync::Arc;
    // Manual reviews and dry runs select a specific account independently of the daemon.
    cfg.validate_account(acc)?;
    if let Some(b) = registry::builtin(&acc.kind) {
        return Ok((b.make)(acc, cfg));
    }
    Ok(match acc.kind.as_str() {
        k if k.starts_with("ext:") => Arc::new(external::ExternalForge::new(acc)?),
        k => return Err(anyhow!("unknown code host kind {k:?}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks() {
        assert_eq!(
            commentable_lines("@@ -1,2 +1,3 @@\n a\n-b\n+c\n+d\n"),
            HashSet::from([1, 2, 3])
        );
        assert_eq!(
            commentable_lines("@@ -10 +20 @@ fn x\n+a\n"),
            HashSet::from([20])
        );
    }

    #[test]
    fn urls_and_keys() {
        assert_eq!(
            parse_url("https://github.com/acme/app/pull/12"),
            Some(("github.com".into(), "acme/app".into(), 12))
        );
        assert_eq!(
            parse_url("https://gitee.com/oschina/app/pulls/7"),
            Some(("gitee.com".into(), "oschina/app".into(), 7))
        );
        assert_eq!(
            parse_url("https://git.example.com/o/r/pulls/3/"),
            Some(("git.example.com".into(), "o/r".into(), 3))
        );
        assert_eq!(
            parse_url("https://gitlab.com/g/sub/p/-/merge_requests/8/diffs"),
            Some(("gitlab.com".into(), "g/sub/p".into(), 8))
        );
        assert_eq!(parse_url("https://x.com/o/r/issues/3"), None);
        // pasted the way people actually paste them
        let want = Some(("github.com".to_string(), "Acme/web-app".to_string(), 253));
        for s in [
            "  https://github.com/Acme/web-app/pull/253/changes  ",
            "https://github.com/Acme/web-app/pull/253/files#diff-abc",
            "https://github.com/Acme/web-app/pull/253/commits/0a1b2c",
            "https://github.com/Acme/web-app/pull/253?notification_referrer_id=x",
            "https://github.com/Acme/web-app/pull/253#issuecomment-1",
            "<https://github.com/Acme/web-app/pull/253>",
            "帮忙看下这个 https://github.com/Acme/web-app/pull/253 ，谢谢",
            "github.com/Acme/web-app/pull/253",
            "HTTPS://GitHub.com/Acme/web-app/pull/253",
        ] {
            assert_eq!(parse_url(s), want, "{s}");
        }
        assert_eq!(parse_url("https://github.com/o/r/pull/new"), None);
        assert_eq!(clean_ref("  Acme/web-app #253 "), "Acme/web-app#253");
        assert_eq!(clean_ref("`o/r#7`"), "o/r#7");
        assert_eq!(split_key("a/b/c#1").unwrap(), ("a/b/c".into(), 1));
        assert!(split_key("a#1").is_err());
        for bad in [
            "a/../b#1",
            "a/./b#1",
            "a/b?x=1#1",
            "a/b#frag#1",
            "u@a/b#1",
            "a/b\\c#1",
            "a/b c#1",
            "a/b\n#1",
        ] {
            assert!(split_key(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn gitlab_routes_links_and_iids_to_the_right_instance() {
        let mut cfg = crate::config::Config::default();
        cfg.forges = cfg.accounts();
        assert!(resolve(&cfg, "g/p!9").is_err());
        for (id, url) in [
            ("gl", ""),
            ("root", "https://code.example:8443"),
            ("work", "https://code.example:8443/gitlab/"),
        ] {
            cfg.forges.push(crate::config::ForgeAccount {
                id: id.into(),
                kind: "gitlab".into(),
                url: url.into(),
                enabled: true,
                ..Default::default()
            });
        }
        for (text, expected) in [
            ("gitlab.com/g/sub/p/-/merge_requests/9/diffs#note_7", "gl"),
            ("g/sub/p !9", "gl"),
            (
                "https://code.example:8443/gitlab/g/sub/p/-/merge_requests/9?x=1",
                "work",
            ),
            ("https://code.example:8443/g/sub/p/merge_requests/9", "root"),
            ("g/sub/p#9", "github"),
        ] {
            let (a, repo, n) = resolve(&cfg, text).unwrap();
            assert_eq!((a.id.as_str(), repo.as_str(), n), (expected, "g/sub/p", 9));
        }
        assert!(resolve(&cfg, "https://gitlab.com/g/-/merge_requests/9").is_err());
        assert!(resolve(&cfg, "https://github.com/g/p/-/merge_requests/9").is_err());
    }

    #[test]
    fn only_the_newest_run_of_each_check_counts() {
        let runs = vec![
            serde_json::json!({"id": 1, "name": "insights", "app": {"id": 15368}, "conclusion": "cancelled"}),
            serde_json::json!({"id": 2, "name": "rust", "app": {"id": 15368}, "conclusion": "success"}),
            serde_json::json!({"id": 3, "name": "insights", "app": {"id": 15368}, "conclusion": "success"}),
            serde_json::json!({"id": 4, "name": "insights", "app": {"id": 99}, "conclusion": "failure"}),
            serde_json::json!({"conclusion": "failure"}),
            serde_json::json!({"conclusion": "success"}),
        ];
        let ids: Vec<_> = latest_runs(&runs)
            .iter()
            .map(|r| (r["id"].as_i64(), r["conclusion"].as_str().unwrap()))
            .collect();
        assert_eq!(
            ids,
            vec![
                (Some(3), "success"),
                (Some(2), "success"),
                (Some(4), "failure"),
                (None, "failure"),
                (None, "success"),
            ]
        );
    }

    #[test]
    fn keys() {
        assert_eq!(parse_key("acme/app#12").unwrap(), ("acme/app".into(), 12));
        assert_eq!(
            parse_key("https://github.com/acme/app/pull/12").unwrap(),
            ("acme/app".into(), 12)
        );
        assert!(parse_key("app 12").is_err());
        assert!(parse_key("a/b/c#1").is_err());
    }
}
