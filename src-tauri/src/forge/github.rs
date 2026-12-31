//! GitHub (and GitHub Enterprise) over its REST and GraphQL APIs, signed in with Nod's OAuth App
//! (see `github_auth`). Acts as the signed-in user; reaches the repositories where the App is installed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use super::github_auth::{Hosts, Session, SIGNIN_REQUIRED};
use super::http::{basic, enc, fetch_avatar_data_url, origin_of, valid_avatar_login};
use super::registry::Builtin;
use super::{commentable_lines, DiffLines, Forge, Pr, PrStatus, Rejection, Remote, ReviewReceipt};
use crate::plugins::form::{f, p, Plugin, L};
use crate::util::now;

pub struct Gh {
    pub session: std::sync::Arc<Session>,
    /// A personal access token set on the account: used instead of the OAuth sign-in when present.
    pub pat: Option<String>,
}

/// What a `rate limit` error says first, so the daemon and the window can tell it from a real failure.
pub const RATE_LIMITED: &str = "GitHub rate limit";

fn review_rejection(text: &str) -> Rejection {
    let data: Value = serde_json::from_str(text).unwrap_or_default();
    let classify = |v: &Value| {
        let message = v
            .as_str()
            .or_else(|| v["message"].as_str())
            .unwrap_or_default();
        if matches!(
            message,
            "Can not approve your own pull request" | "Cannot approve your own pull request"
        ) {
            Rejection::Approval
        } else if matches!(
            message,
            "Pull request review thread line must be part of the diff"
                | "Line must be part of the diff"
                | "Position is invalid"
        ) || (v["code"] == "invalid"
            && matches!(
                v["field"].as_str(),
                Some("line" | "position" | "comments.line" | "comments.position")
            ))
        {
            Rejection::InlineLocation
        } else {
            Rejection::Other
        }
    };
    let Some(errors) = data["errors"].as_array().filter(|a| !a.is_empty()) else {
        return classify(&data);
    };
    let kind = classify(&errors[0]);
    if errors.iter().all(|e| classify(e) == kind) {
        kind
    } else {
        Rejection::Other
    }
}

/// How often the full "review requested from me" search runs anyway; between those, a changed notification inbox
/// (a review request among the changes) is what starts one. The search API is the most tightly limited part of
/// GitHub, and every other program signed in as the same user counts against the same limit.
const FULL_SEARCH_SECS: f64 = 600.0;

/// How long GitHub is left alone after it says "slow down" without saying for how long: doubled each time in a row.
const FIRST_PAUSE_SECS: f64 = 60.0;
const LONGEST_PAUSE_SECS: f64 = 900.0;

/// Responses kept for conditional requests. A 304 (unchanged) costs no rate limit.
const CACHED_RESPONSES: usize = 300;
const LARGEST_CACHED: usize = 2 << 20;

/// A GET response kept with its `ETag`.
#[derive(Clone)]
struct Kept {
    etag: String,
    body: String,
    link: Option<String>,
}

/// Who asked for my review, as of the last search, and what the notification inbox looked like then.
#[derive(Default)]
struct Requested {
    list: Vec<(String, u64)>,
    teams: bool,
    searched_at: f64,
    /// No look at the notifications before this (GitHub's `X-Poll-Interval`).
    next_look: f64,
    /// The token cannot read notifications (a fine-grained token, say): search every poll as before.
    no_inbox: bool,
}

/// What every `Gh` of one account shares in this process.
#[derive(Default)]
struct Shared {
    kept: Mutex<HashMap<String, Kept>>,
    /// (no request before this time, pauses in a row)
    paused: Mutex<(f64, u32)>,
    requested: Mutex<Requested>,
}

/// One page of a GET.
struct Page {
    v: Value,
    link: Option<String>,
    /// False when GitHub answered 304 and the kept copy was used.
    changed: bool,
    poll: Option<f64>,
}

/// The time an ISO 8601 timestamp from GitHub stands for (seconds since the epoch), 0 if unreadable.
fn epoch(s: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|t| t.timestamp() as f64)
        .unwrap_or(0.0)
}

/// How long to leave GitHub alone after a rate-limit answer: what it says (`Retry-After`, or the reset time when
/// the hourly allowance is used up), else a pause that doubles with each one in a row.
fn pause_for(
    retry_after: Option<&str>,
    remaining: Option<&str>,
    reset: Option<&str>,
    in_a_row: u32,
    at: f64,
) -> f64 {
    if let Some(s) = retry_after.and_then(|v| v.trim().parse::<f64>().ok()) {
        return s.clamp(1.0, 3600.0);
    }
    if remaining.map(str::trim) == Some("0") {
        if let Some(r) = reset.and_then(|v| v.trim().parse::<f64>().ok()) {
            return (r - at + 1.0).clamp(1.0, 3600.0);
        }
    }
    (FIRST_PAUSE_SECS * 2f64.powi(in_a_row.min(8) as i32)).min(LONGEST_PAUSE_SECS)
}

/// The App's client ID for an account: its own `client_id` setting (GitHub Enterprise), else Nod's App.
pub fn client_id(acc: &crate::config::ForgeAccount) -> String {
    acc.settings
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(super::github_auth::DEFAULT_CLIENT_ID)
        .to_string()
}

impl Gh {
    pub fn new(acc: &crate::config::ForgeAccount) -> Gh {
        let pat = crate::forge::account_token(acc);
        Gh {
            session: super::github_auth::shared(&acc.id, Hosts::new(&acc.url), &client_id(acc)),
            pat: Some(pat.trim().to_string()).filter(|t| !t.is_empty()),
        }
    }

    /// The token for this request: the account's personal access token, else the OAuth sign-in.
    fn token(&self) -> Result<String> {
        match &self.pat {
            Some(t) => Ok(t.clone()),
            None => self.session.token(),
        }
    }

    fn hosts(&self) -> &Hosts {
        &self.session.hosts
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else {
            format!("{}/{}", self.hosts().api, path.trim_start_matches('/'))
        }
    }

    /// What this account's `Gh`s share in this process (kept responses, the pause, the review requests).
    fn shared(&self) -> Arc<Shared> {
        use sha2::{Digest, Sha256};
        let token_hash: [u8; 32] = match &self.pat {
            Some(pat) => {
                let mut h = Sha256::new();
                h.update(b"pat\0");
                h.update(pat.as_bytes());
                h.finalize().into()
            }
            None => self.session.token_hash(),
        };
        type ByAccount = HashMap<(String, String, [u8; 32]), Arc<Shared>>; // (account, API address, token hash)
        static ALL: OnceLock<Mutex<ByAccount>> = OnceLock::new();
        ALL.get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry((
                self.session.account.clone(),
                self.hosts().api.clone(),
                token_hash,
            ))
            .or_default()
            .clone()
    }

    /// One request with the current token; a 401 re-reads the keychain once (the window may have signed in again).
    /// `etag` asks for the response only if it changed (a 304 then comes back as `Ok`).
    ///
    /// When GitHub says to slow down, nothing more is asked of it until the time it gave (or a pause that grows
    /// with each one in a row): asking again meanwhile only makes the limit last longer.
    fn call(
        &self,
        method: &str,
        url: &str,
        body: Option<&Value>,
        etag: Option<&str>,
    ) -> Result<ureq::Response> {
        let shared = self.shared();
        let refused = |message: String| {
            if method == "POST" && url.ends_with("/reviews") {
                anyhow!(Rejection::RetryLater).context(message)
            } else {
                anyhow!(message)
            }
        };
        let until = shared.paused.lock().unwrap_or_else(|e| e.into_inner()).0;
        if now() < until {
            return Err(refused(format!(
                "{RATE_LIMITED}: paused until {} (GitHub asked Nod to slow down)",
                crate::util::clock(until)
            )));
        }
        for attempt in 0..2 {
            let token = self.token().map_err(|e| refused(format!("{e:#}")))?;
            let mut req = crate::http_client::direct_agent()
                .request(method, url)
                .timeout(Duration::from_secs(120))
                .set("Accept", "application/vnd.github+json")
                .set("X-GitHub-Api-Version", "2022-11-28")
                .set("User-Agent", concat!("nod/", env!("CARGO_PKG_VERSION")))
                .set("Authorization", &format!("Bearer {token}"));
            if let Some(t) = etag {
                req = req.set("If-None-Match", t);
            }
            let r = match body {
                Some(b) => req.send_json(b.clone()),
                None => req.call(),
            };
            match r {
                Ok(resp) if matches!(resp.status(), 301 | 302 | 303 | 307 | 308) => {
                    return Err(refused(format!(
                        "{method} {}: unexpected redirect (HTTP {})",
                        path_of(url),
                        resp.status()
                    )));
                }
                Ok(resp) => {
                    shared.paused.lock().unwrap_or_else(|e| e.into_inner()).1 = 0;
                    return Ok(resp);
                }
                Err(ureq::Error::Status(401, _)) if self.pat.is_some() => {
                    return Err(refused("GitHub rejected the personal access token (HTTP 401); check it on the GitHub plugin page".into()));
                }
                Err(ureq::Error::Status(401, _)) if attempt == 0 => self.session.invalidate(),
                Err(ureq::Error::Status(401, _)) => {
                    return Err(refused(format!("{SIGNIN_REQUIRED}: GitHub no longer accepts the sign-in; sign in again in Nod")));
                }
                Err(ureq::Error::Status(code, resp)) => {
                    let header = |n: &str| resp.header(n).map(str::to_string);
                    let (retry, remaining, reset) = (
                        header("Retry-After"),
                        header("X-RateLimit-Remaining"),
                        header("X-RateLimit-Reset"),
                    );
                    let text = resp.into_string().unwrap_or_default();
                    let safe_text = redact_token(&text, &token);
                    if method == "POST" && url.ends_with("/reviews") && code == 422 {
                        return Err(anyhow!(review_rejection(&text)).context(format!(
                            "POST {}: HTTP 422: {}",
                            path_of(url),
                            crate::util::truncate(safe_text.trim(), 300)
                        )));
                    }
                    if code == 429 || (code == 403 && text.to_lowercase().contains("rate limit")) {
                        let at = now();
                        let mut p = shared.paused.lock().unwrap_or_else(|e| e.into_inner());
                        let secs = pause_for(
                            retry.as_deref(),
                            remaining.as_deref(),
                            reset.as_deref(),
                            p.1,
                            at,
                        );
                        *p = (at + secs, p.1 + 1);
                        let said = serde_json::from_str::<Value>(&text)
                            .ok()
                            .and_then(|v| v["message"].as_str().map(str::to_string))
                            .unwrap_or(text);
                        return Err(refused(format!(
                            "{RATE_LIMITED}: paused until {} ({method} {}: HTTP {code}: {})",
                            crate::util::clock(at + secs),
                            path_of(url),
                            crate::util::truncate(redact_token(&said, &token).trim(), 160)
                        )));
                    }
                    let hint = if text.contains("OAuth App access restrictions") {
                        " (this organization restricts third-party apps: request access for Nod under GitHub → Settings → Applications → Authorized OAuth Apps → Nod, and an owner approves it)"
                    } else if matches!(code, 403 | 404) && url.contains("/repos/") {
                        " (no access: check the repository, or whether its organization restricts third-party apps)"
                    } else {
                        ""
                    };
                    let message = format!(
                        "{method} {}: HTTP {code}: {}{hint}",
                        path_of(url),
                        crate::util::truncate(safe_text.trim(), 300)
                    );
                    return Err(if matches!(code, 400 | 403 | 404 | 409 | 413) {
                        refused(message)
                    } else {
                        anyhow!(message)
                    });
                }
                Err(e) => bail!(
                    "{method} {}: {}",
                    path_of(url),
                    redact_token(&e.to_string(), &token)
                ),
            }
        }
        unreachable!()
    }

    fn json(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        if method == "GET" {
            return Ok(self.page(&self.url(path))?.v);
        }
        let text = self
            .call(method, &self.url(path), body, None)?
            .into_string()?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).context("GitHub returned invalid JSON")
    }

    fn get(&self, path: &str) -> Result<Value> {
        self.json("GET", path, None)
    }

    /// A GET that sends the `ETag` of the copy kept from last time: when nothing changed GitHub answers 304, which
    /// does not count against the rate limit, and the kept copy is used.
    fn page(&self, url: &str) -> Result<Page> {
        let shared = self.shared();
        let kept = shared
            .kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(url)
            .cloned();
        let resp = self.call("GET", url, None, kept.as_ref().map(|k| k.etag.as_str()))?;
        let poll = resp
            .header("X-Poll-Interval")
            .and_then(|v| v.trim().parse::<f64>().ok());
        if resp.status() == 304 {
            if let Some(k) = kept {
                let v = serde_json::from_str(&k.body).context("GitHub returned invalid JSON")?;
                return Ok(Page {
                    v,
                    link: k.link,
                    changed: false,
                    poll,
                });
            }
        }
        let etag = resp.header("ETag").map(str::to_string);
        let link = resp.header("Link").and_then(next_link);
        let body = resp.into_string()?;
        let v = if body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&body).context("GitHub returned invalid JSON")?
        };
        if let Some(etag) = etag.filter(|_| body.len() <= LARGEST_CACHED) {
            let mut all = shared.kept.lock().unwrap_or_else(|e| e.into_inner());
            if all.len() >= CACHED_RESPONSES && !all.contains_key(url) {
                all.clear(); // simple and rare: the next round of requests fills it again
            }
            all.insert(
                url.to_string(),
                Kept {
                    etag,
                    body,
                    link: link.clone(),
                },
            );
        }
        Ok(Page {
            v,
            link,
            changed: true,
            poll,
        })
    }

    /// Every page of a list endpoint, following `Link: <…>; rel="next"`. `key` picks the list out of an object
    /// response (`items` for search, `check_runs` for checks); `None` for endpoints that return an array.
    fn get_all(&self, path: &str, key: Option<&str>) -> Result<Vec<Value>> {
        let mut out = vec![];
        let mut next = Some(self.url(path));
        let mut pages = 0;
        while let Some(url) = next.take() {
            pages += 1;
            if pages > 50 {
                break; // 5000 items: far beyond anything a review needs; never loop forever on a bad Link
            }
            let p = self.page(&url)?;
            if let Some(ref link) = p.link {
                if !same_api_origin(link, &self.hosts().api) {
                    bail!("unexpected GitHub pagination URL outside API origin");
                }
            }
            next = p.link;
            let list = match key {
                Some(k) => p.v[k].clone(),
                None => p.v,
            };
            out.extend(list.as_array().cloned().unwrap_or_default());
        }
        Ok(out)
    }

    /// Whether someone asked for my review since `since`, going by the notification inbox: looked at no more often
    /// than GitHub asks (`X-Poll-Interval`), and an unchanged inbox costs no rate limit. `None`: the token cannot
    /// read notifications.
    fn asked_since(&self, since: f64, r: &mut Requested) -> Result<Option<bool>> {
        let at = now();
        if at < r.next_look {
            return Ok(Some(false));
        }
        let p = match self.page(&self.url("notifications?all=true&per_page=50")) {
            Ok(p) => p,
            Err(e) => {
                let m = e.to_string();
                if m.starts_with(RATE_LIMITED) || crate::forge::is_network(&m) {
                    return Err(e);
                }
                crate::warn!(
                    "{}: cannot read GitHub notifications, searching every poll instead: {m}",
                    self.session.account
                );
                return Ok(None);
            }
        };
        r.next_look = at + p.poll.unwrap_or(60.0).clamp(10.0, 600.0);
        if !p.changed {
            return Ok(Some(false));
        }
        // a minute of slack: the inbox and the search are not updated at the same instant
        Ok(Some(p.v.as_array().into_iter().flatten().any(|n| {
            n["reason"] == "review_requested"
                && epoch(n["updated_at"].as_str().unwrap_or_default()) >= since - 60.0
        })))
    }

    /// The open PRs whose review is requested from me (`teams`: or from a team I am in), every page.
    fn search_requested(&self, teams: bool) -> Result<Vec<(String, u64)>> {
        // `user-review-requested` = you personally; `review-requested` also matches teams you belong to.
        let who = if teams {
            "review-requested"
        } else {
            "user-review-requested"
        };
        let q = format!("is:pr is:open {who}:@me archived:false");
        // all pages: someone asked to review 60 PRs must not see the last ten ignored
        let items = self.get_all(
            &format!("search/issues?q={}&per_page=100", enc(&q)),
            Some("items"),
        )?;
        Ok(items
            .iter()
            .filter_map(|it| {
                let url = it["repository_url"].as_str()?;
                let parts: Vec<&str> = url.rsplitn(3, '/').collect();
                Some((
                    format!("{}/{}", parts.get(1)?, parts.first()?),
                    it["number"].as_u64()?,
                ))
            })
            .collect())
    }

    fn graphql(&self, query: &str, vars: Value) -> Result<Value> {
        let resp = self.call(
            "POST",
            &self.hosts().graphql,
            Some(&json!({"query": query, "variables": vars})),
            None,
        )?;
        let v: Value = resp.into_json().context("GitHub returned invalid JSON")?;
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            let msg: Vec<&str> = errs.iter().filter_map(|e| e["message"].as_str()).collect();
            bail!("GitHub GraphQL: {}", msg.join("; "));
        }
        Ok(v["data"].clone())
    }
}

/// The path of an API URL, for error messages.
pub(super) fn path_of(url: &str) -> &str {
    url.split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..]))
        .unwrap_or(url)
}

fn redact_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.to_string();
    }
    let encoded = enc(token);
    text.replace(&encoded, "***").replace(token, "***")
}

/// Ensure pagination links stay on the same scheme, host, port, and API path prefix.
fn same_api_origin(next: &str, api: &str) -> bool {
    let Some(next_origin) = origin_of(next) else {
        return false;
    };
    let Some(api_origin) = origin_of(api) else {
        return false;
    };
    if next_origin != api_origin {
        return false;
    }
    let api_prefix = api
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, p)| p))
        .unwrap_or("")
        .trim_end_matches('/');
    if api_prefix.is_empty() {
        return true;
    }
    let next_path = next
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, p)| p))
        .unwrap_or("")
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    next_path == api_prefix || next_path.starts_with(&format!("{api_prefix}/"))
}

/// The `rel="next"` target of a `Link` header.
fn next_link(h: &str) -> Option<String> {
    h.split(',').find_map(|part| {
        let (url, rel) = part.split_once(';')?;
        rel.contains("rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string()
        })
    })
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_string()
}

const PR_STATUS_QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      state isDraft reviewDecision headRefOid title url author { login }
      additions deletions changedFiles headRefName baseRefName merged
      latestOpinionatedReviews(first: 100) { nodes { state author { login } } }
    }
  }
  viewer { login }
}";

/// Your latest approve / request-changes review on the PR is an approval that still counts. GitHub turns it into
/// DISMISSED when a new commit dismisses stale approvals or someone dismisses it by hand; a later plain comment does
/// not count (it is not an opinionated review).
fn mine_approved(data: &Value) -> bool {
    let me = data["viewer"]["login"].as_str().unwrap_or_default();
    !me.is_empty()
        && data["repository"]["pullRequest"]["latestOpinionatedReviews"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| {
                n["author"]["login"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case(me))
                    && n["state"] == "APPROVED"
            })
}

impl Forge for Gh {
    fn current_user(&self) -> Result<String> {
        Ok(s(&self.get("user")?, "login"))
    }

    fn fetch_pr(&self, repo: &str, number: u64) -> Result<Pr> {
        let d = self.get(&format!("repos/{repo}/pulls/{number}"))?;
        let state = if d["merged"].as_bool() == Some(true) {
            "merged".into()
        } else {
            s(&d, "state")
        };
        Ok(Pr {
            run_key: None,
            repo: repo.into(),
            number,
            title: s(&d, "title"),
            author: d["user"]["login"].as_str().unwrap_or_default().into(),
            url: s(&d, "html_url"),
            head: d["head"]["sha"].as_str().unwrap_or_default().into(),
            base: d["base"]["ref"].as_str().unwrap_or_default().into(),
            base_sha: d["base"]["sha"].as_str().unwrap_or_default().into(),
            draft: d["draft"].as_bool().unwrap_or(false),
            state,
            body: s(&d, "body"),
        })
    }

    /// The full search runs every `FULL_SEARCH_SECS`, or sooner when a review request shows up in the
    /// notification inbox; in between the last list stands.
    fn requested_prs(&self, teams: bool) -> Result<Vec<(String, u64)>> {
        let shared = self.shared();
        let mut r = shared.requested.lock().unwrap_or_else(|e| e.into_inner());
        let at = now();
        let due = r.no_inbox
            || r.teams != teams
            || r.searched_at == 0.0
            || at - r.searched_at >= FULL_SEARCH_SECS;
        if !due {
            let since = r.searched_at;
            match self.asked_since(since, &mut r)? {
                Some(false) => return Ok(r.list.clone()),
                Some(true) => {}
                None => r.no_inbox = true,
            }
        }
        let list = self.search_requested(teams)?;
        r.list = list.clone();
        r.teams = teams;
        r.searched_at = at;
        Ok(list)
    }

    fn ci_state(&self, pr: &Pr) -> Result<String> {
        let runs = self.get_all(
            &format!(
                "repos/{}/commits/{}/check-runs?per_page=100",
                pr.repo, pr.head
            ),
            Some("check_runs"),
        )?;
        let status = self.get(&format!("repos/{}/commits/{}/status", pr.repo, pr.head))?;
        let mut states = vec![];
        for r in super::latest_runs(&runs) {
            let concl = r["conclusion"].as_str().unwrap_or("");
            states.push(if r["status"].as_str() != Some("completed") {
                "pending"
            } else if ["success", "neutral", "skipped"].contains(&concl) {
                "success"
            } else {
                "failure"
            });
        }
        for st in status["statuses"].as_array().into_iter().flatten() {
            states.push(match st["state"].as_str() {
                Some("success") => "success",
                Some("pending") => "pending",
                _ => "failure",
            });
        }
        Ok(if states.is_empty() {
            "none"
        } else if states.contains(&"failure") {
            "failure"
        } else if states.contains(&"pending") {
            "pending"
        } else {
            "success"
        }
        .into())
    }

    fn pr_status(&self, repo: &str, number: u64) -> Result<PrStatus> {
        let (owner, name) = repo
            .split_once('/')
            .ok_or_else(|| anyhow!("bad repository {repo:?}"))?;
        // "Could not resolve to a Repository" reads like a DNS failure to the network classifier: say what it means
        let not_found = || {
            anyhow!(
                "{repo}#{number} not found (no access: check the repository, or whether its organization restricts third-party apps)"
            )
        };
        let data = self
            .graphql(
                PR_STATUS_QUERY,
                json!({"owner": owner, "name": name, "number": number}),
            )
            .map_err(|e| {
                if e.to_string().contains("Could not resolve to a") {
                    not_found()
                } else {
                    e
                }
            })?;
        let d = &data["repository"]["pullRequest"];
        if d.is_null() {
            return Err(not_found());
        }
        let state = if d["merged"].as_bool() == Some(true) {
            "merged".to_string()
        } else {
            s(d, "state").to_lowercase()
        };
        let mut st = PrStatus {
            state: state.clone(),
            draft: d["isDraft"].as_bool().unwrap_or(false),
            decision: s(d, "reviewDecision"),
            head: s(d, "headRefOid"),
            ci: String::new(),
            title: s(d, "title"),
            url: s(d, "url"),
            author: d["author"]["login"].as_str().unwrap_or_default().into(),
            additions: d["additions"].as_u64(),
            deletions: d["deletions"].as_u64(),
            changed_files: d["changedFiles"].as_u64(),
            head_ref: s(d, "headRefName"),
            base_ref: s(d, "baseRefName"),
            mine_approved: Some(mine_approved(&data)),
        };
        if state == "open" {
            let pr = Pr {
                run_key: None,
                repo: repo.into(),
                number,
                title: st.title.clone(),
                author: st.author.clone(),
                url: st.url.clone(),
                head: st.head.clone(),
                base: st.base_ref.clone(),
                base_sha: String::new(),
                draft: st.draft,
                state,
                body: String::new(),
            };
            st.ci = self.ci_state(&pr)?;
        }
        Ok(st)
    }

    fn find_progress(&self, pr: &Pr, me: &str) -> Result<Option<(u64, String)>> {
        let path = format!(
            "repos/{}/issues/{}/comments?per_page=100",
            pr.repo, pr.number
        );
        Ok(super::my_progress(&self.get_all(&path, None)?, me))
    }

    fn progress_comment(&self, pr: &Pr, id: Option<u64>, text: &str) -> Result<Option<u64>> {
        super::write_progress(pr, "issues", id, text, |method, path, data| {
            self.json(method, path, Some(data))
        })
    }

    fn discussion(&self, pr: &Pr) -> Result<String> {
        let mut parts: Vec<(f64, String)> = vec![];
        let base = format!("repos/{}", pr.repo);
        let cut = |v: &Value, n: usize| crate::util::truncate(v["body"].as_str().unwrap_or(""), n);
        let stamp = |v: &Value, k1: &str, k2: &str| {
            epoch(
                v[k1]
                    .as_str()
                    .or_else(|| v[k2].as_str())
                    .unwrap_or_default(),
            )
        };
        for c in self.get_all(
            &format!("{base}/issues/{}/comments?per_page=100", pr.number),
            None,
        )? {
            if super::is_progress(c["body"].as_str().unwrap_or_default()) {
                continue;
            }
            parts.push((
                stamp(&c, "created_at", "updated_at"),
                format!(
                    "[comment] {}: {}",
                    c["user"]["login"].as_str().unwrap_or(""),
                    cut(&c, 600)
                ),
            ));
        }
        for r in self.get_all(
            &format!("{base}/pulls/{}/reviews?per_page=100", pr.number),
            None,
        )? {
            if !r["body"].as_str().unwrap_or("").is_empty() {
                parts.push((
                    stamp(&r, "submitted_at", "created_at"),
                    format!(
                        "[review {}] {}: {}",
                        r["state"].as_str().unwrap_or(""),
                        r["user"]["login"].as_str().unwrap_or(""),
                        cut(&r, 600)
                    ),
                ));
            }
        }
        for c in self.get_all(
            &format!("{base}/pulls/{}/comments?per_page=100", pr.number),
            None,
        )? {
            parts.push((
                stamp(&c, "created_at", "updated_at"),
                format!(
                    "[inline id={} reply_to={}] {} {}:{}: {}",
                    c["id"],
                    c["in_reply_to_id"],
                    c["user"]["login"].as_str().unwrap_or(""),
                    c["path"].as_str().unwrap_or(""),
                    c["line"],
                    cut(
                        &c,
                        if c["in_reply_to_id"].is_number() {
                            900
                        } else {
                            300
                        }
                    )
                ),
            ));
        }
        parts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let lines: Vec<String> = parts.into_iter().map(|(_, line)| line).collect();
        Ok(crate::util::keep_last(
            &lines.join("\n"),
            super::DISCUSSION_CHARS,
        ))
    }

    fn diff_lines(&self, pr: &Pr) -> Result<DiffLines> {
        let mut out = DiffLines::new();
        for f in self.get_all(
            &format!("repos/{}/pulls/{}/files?per_page=100", pr.repo, pr.number),
            None,
        )? {
            out.insert(
                s(&f, "filename"),
                commentable_lines(f["patch"].as_str().unwrap_or("")),
            );
        }
        Ok(out)
    }

    fn post_review(&self, pr: &Pr, review: &Value) -> Result<(String, u64)> {
        let v = self.json(
            "POST",
            &format!("repos/{}/pulls/{}/reviews", pr.repo, pr.number),
            Some(review),
        )?;
        anyhow::ensure!(
            v["commit_id"].as_str().is_none_or(|head| head == pr.head),
            "GitHub returned a different review commit"
        );
        if let Some(state) = v["state"].as_str() {
            anyhow::ensure!(
                matches!(
                    (state, review["event"].as_str()),
                    ("APPROVED", Some("APPROVE")) | ("COMMENTED", Some("COMMENT"))
                ),
                "GitHub returned an unexpected review state"
            );
        }
        let id = v["id"]
            .as_u64()
            .filter(|id| *id != 0)
            .ok_or_else(|| anyhow!("GitHub did not return a review id"))?;
        Ok((s(&v, "html_url"), id))
    }

    fn review_endpoint(&self) -> Option<&str> {
        Some(&self.hosts().api)
    }

    fn lookup_review(&self, pr: &Pr, me: &str, marker: &str) -> Result<Option<ReviewReceipt>> {
        let path = self.url(&format!("repos/{}/pulls/{}/reviews?", pr.repo, pr.number));
        let mut next = Some(format!("{path}per_page=100"));
        let mut found = None;
        for _ in 0..50 {
            let Some(url) = next.take() else { break };
            anyhow::ensure!(url.starts_with(&path), "unexpected review pagination URL");
            let page = self.page(&url)?;
            next = page.link;
            ReviewReceipt::match_page(
                &mut found,
                page.v.as_array().context("invalid GitHub review list")?,
                pr,
                me,
                marker,
            )?;
        }
        anyhow::ensure!(next.is_none(), "incomplete GitHub review history");
        Ok(found)
    }

    fn list_reviews(&self, pr: &Pr) -> Result<Vec<(u64, String)>> {
        // all pages: on a busy PR our own review can be past the first hundred
        Ok(self
            .get_all(
                &format!("repos/{}/pulls/{}/reviews?per_page=100", pr.repo, pr.number),
                None,
            )?
            .iter()
            .filter_map(|r| Some((r["id"].as_u64()?, s(r, "state"))))
            .collect())
    }

    fn dismiss_review(&self, pr: &Pr, id: u64, message: &str) -> Result<()> {
        self.json(
            "PUT",
            &format!(
                "repos/{}/pulls/{}/reviews/{id}/dismissals",
                pr.repo, pr.number
            ),
            Some(&json!({"message": message, "event": "DISMISS"})),
        )?;
        Ok(())
    }

    fn remote(&self, repo: &str) -> Result<Remote> {
        // git over HTTPS accepts a user access token as the password of `x-access-token`
        Ok(Remote::Git {
            url: format!("{}/{repo}.git", self.hosts().web),
            header: Some(basic("x-access-token", &self.token()?)),
        })
    }

    fn author_avatar(&self, login: &str) -> Result<Option<String>> {
        if !valid_avatar_login(login) {
            return Ok(None);
        }
        let d = self.get(&format!("users/{}", enc(login)))?;
        let avatar = d["avatar_url"].as_str().unwrap_or_default();
        if avatar.is_empty() {
            return Ok(None);
        }
        let token = self.token().ok().map(|t| format!("Bearer {t}"));
        fetch_avatar_data_url(
            avatar,
            &self.hosts().web,
            token.as_deref().map(|v| ("Authorization", v)),
        )
    }
}

// ------------------------------------------------------------ registry

/// GitHub, for the registry.
pub static ENTRY: Builtin = Builtin {
    id: "github",
    name: "GitHub",
    default_host: "github.com",
    make: |acc, _cfg| std::sync::Arc::new(Gh::new(acc)),
    plugin,
};

/// Its entry on the Plugins page.
fn plugin(l: &L) -> Plugin {
    p(
        "github",
        "forge",
        "GitHub",
        l.t(
            "一键登录，以你的身份审查。也可以填个人访问令牌。",
            "Sign in with one click; Nod reviews as you. A personal access token works too.",
        ),
        "github",
        vec![
            f("url", l.t("Enterprise 地址", "Enterprise address"), "text")
                .ph(&l.t("github.com 留空", "empty for github.com"))
                .opt(),
            f(
                "settings.client_id",
                l.t("Enterprise Client ID", "Enterprise client ID"),
                "text",
            )
            .ph("Ov23li…")
            .opt(),
            f(
                "token",
                l.t("个人访问令牌", "Personal access token"),
                "password",
            )
            .ph("ghp_…")
            .help(l.t(
                "填了就不用登录。需要 repo 权限。",
                "Replaces the sign-in. Needs the repo scope.",
            ))
            .opt(),
        ],
        vec![],
        "https://docs.github.com/en/apps/oauth-apps/using-oauth-apps/authorizing-oauth-apps",
    )
}

#[cfg(test)]
mod tests {
    use super::super::github_auth::{save, Tokens};
    use super::super::http::fake;
    use super::*;

    #[test]
    fn only_your_own_standing_approval_counts() {
        let data = |nodes: Value| {
            json!({"viewer": {"login": "larry"},
            "repository": {"pullRequest": {"latestOpinionatedReviews": {"nodes": nodes}}}})
        };
        // a new commit dismissed yours; someone else approved: the PR is approved, yours is not
        let d = data(json!([{"state": "DISMISSED", "author": {"login": "larry"}},
                            {"state": "APPROVED", "author": {"login": "bell"}}]));
        assert!(!mine_approved(&d));
        assert!(mine_approved(&data(
            json!([{"state": "APPROVED", "author": {"login": "Larry"}}])
        )));
        assert!(!mine_approved(&data(json!([]))));
    }
    use crate::util::now;

    fn gh(f: &fake::Fake, account: &str) -> Gh {
        crate::secrets::use_fake();
        save(
            account,
            &Tokens {
                access: "ghu_tok".into(),
                expires_at: now() + 3600.0,
                ..Default::default()
            },
        )
        .unwrap();
        Gh {
            session: std::sync::Arc::new(Session::new(account, Hosts::at(&f.url), "cid")),
            pat: None,
        }
    }

    fn pr() -> Pr {
        Pr {
            run_key: None,
            repo: "o/r".into(),
            number: 3,
            title: "t".into(),
            author: "alice".into(),
            url: "u".into(),
            head: "f00d".into(),
            base: "main".into(),
            base_sha: String::new(),
            draft: false,
            state: "open".into(),
            body: String::new(),
        }
    }

    #[test]
    fn next_link_header() {
        let h = r#"<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=5>; rel="last""#;
        assert_eq!(
            next_link(h).as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(next_link(r#"<https://a/x?page=1>; rel="prev""#), None);
        assert_eq!(
            path_of("https://api.github.com/repos/o/r?x=1"),
            "/repos/o/r?x=1"
        );
    }

    #[test]
    fn requested_prs_follow_every_page() {
        let q = enc("is:pr is:open user-review-requested:@me archived:false");
        let first = format!("GET /search/issues?q={q}&per_page=100");
        let f = fake::serve_with(vec![
            (
                first.as_str(),
                200,
                json!({"items": [{"repository_url": "https://api.github.com/repos/o/r", "number": 3}]}).to_string(),
                vec![("Link", "<{base}/search/issues?page=2>; rel=\"next\"")],
            ),
            (
                "GET /search/issues?page=2",
                200,
                json!({"items": [{"repository_url": "https://api.github.com/repos/team/app", "number": 9}]}).to_string(),
                vec![],
            ),
        ]);
        let g = gh(&f, "t1");
        assert_eq!(
            g.requested_prs(false).unwrap(),
            vec![("o/r".into(), 3), ("team/app".into(), 9)]
        );
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen.iter().all(|r| r.auth == "Bearer ghu_tok"));
    }

    #[test]
    fn an_unchanged_response_is_asked_for_with_its_etag() {
        let pr = json!({"title": "Fix", "user": {"login": "alice"}, "html_url": "h", "head": {"sha": "f00d"}, "base": {"ref": "main"}, "state": "open"}).to_string();
        let f = fake::serve_with(vec![
            ("GET /repos/o/r/pulls/3", 200, pr, vec![("ETag", "W/\"a\"")]),
            (
                "GET /repos/o/r/pulls/3",
                304,
                String::new(),
                vec![("ETag", "W/\"a\"")],
            ),
        ]);
        let g = gh(&f, "etag");
        assert_eq!(g.fetch_pr("o/r", 3).unwrap().head, "f00d");
        // the 304 is answered from the kept copy
        assert_eq!(g.fetch_pr("o/r", 3).unwrap().head, "f00d");
        let seen = f.seen.lock().unwrap();
        let tags: Vec<&str> = seen.iter().map(|r| r.etag.as_str()).collect();
        assert_eq!(tags, vec!["", "W/\"a\""]);
    }

    #[test]
    fn review_requests_are_searched_for_when_the_inbox_says_so() {
        let q = enc("is:pr is:open user-review-requested:@me archived:false");
        let search = format!("GET /search/issues?q={q}&per_page=100");
        let item = |n: u64| {
            json!({"items": [{"repository_url": "https://api.github.com/repos/o/r", "number": n}]})
                .to_string()
        };
        let recent = chrono::Utc::now().to_rfc3339();
        let f = fake::serve_with(vec![
            (search.as_str(), 200, item(3), vec![]),
            (search.as_str(), 200, item(4), vec![]),
            // an old review request and other news: no new search
            (
                "GET /notifications",
                200,
                json!([{"reason": "review_requested", "updated_at": "2020-01-01T00:00:00Z"}, {"reason": "comment", "updated_at": recent}]).to_string(),
                vec![("ETag", "\"n1\""), ("X-Poll-Interval", "60")],
            ),
            // a new review request
            (
                "GET /notifications",
                200,
                json!([{"reason": "review_requested", "updated_at": recent}]).to_string(),
                vec![("ETag", "\"n2\"")],
            ),
        ]);
        let g = gh(&f, "inbox");
        let count = |p: &str| {
            f.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.path.starts_with(p))
                .count()
        };
        assert_eq!(g.requested_prs(false).unwrap(), vec![("o/r".into(), 3)]);
        assert_eq!(g.requested_prs(false).unwrap(), vec![("o/r".into(), 3)]);
        assert_eq!((count("/search"), count("/notifications")), (1, 1));
        // within GitHub's poll interval the inbox is not even looked at
        assert_eq!(g.requested_prs(false).unwrap(), vec![("o/r".into(), 3)]);
        assert_eq!(count("/notifications"), 1);
        g.shared().requested.lock().unwrap().next_look = 0.0;
        assert_eq!(g.requested_prs(false).unwrap(), vec![("o/r".into(), 4)]);
        assert_eq!((count("/search"), count("/notifications")), (2, 2));
        // the inbox is asked with the ETag of last time
        let tags: Vec<String> = f
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.starts_with("/notifications"))
            .map(|r| r.etag.clone())
            .collect();
        assert_eq!(tags, vec!["".to_string(), "\"n1\"".to_string()]);
    }

    #[test]
    fn a_token_without_the_inbox_searches_every_time() {
        let q = enc("is:pr is:open user-review-requested:@me archived:false");
        let search = format!("GET /search/issues?q={q}&per_page=100");
        let f = fake::serve_with(vec![
            (
                search.as_str(),
                200,
                json!({"items": []}).to_string(),
                vec![],
            ),
            (
                "GET /notifications",
                403,
                json!({"message": "Resource not accessible by personal access token"}).to_string(),
                vec![],
            ),
        ]);
        let g = gh(&f, "no-inbox");
        for _ in 0..3 {
            g.requested_prs(false).unwrap();
        }
        let seen = f.seen.lock().unwrap();
        let n = |p: &str| seen.iter().filter(|r| r.path.starts_with(p)).count();
        assert_eq!((n("/search"), n("/notifications")), (3, 1));
    }

    #[test]
    fn a_rate_limit_pauses_every_request() {
        let f = fake::serve_with(vec![(
            "GET /repos/o/r/pulls/3",
            403,
            json!({"message": "You have exceeded a secondary rate limit. Please wait a few minutes before you try again."}).to_string(),
            vec![("Retry-After", "120")],
        )]);
        let g = gh(&f, "limited");
        let e = g.fetch_pr("o/r", 3).unwrap_err().to_string();
        assert!(
            e.starts_with(RATE_LIMITED) && e.contains("secondary rate limit"),
            "{e}"
        );
        assert!(crate::forge::is_rate_limited(&e));
        // asked again during the pause: GitHub is not
        let e = g.ci_state(&pr()).unwrap_err().to_string();
        assert!(e.starts_with(RATE_LIMITED), "{e}");
        assert_eq!(f.seen.lock().unwrap().len(), 1);
        let (until, in_a_row) = *g.shared().paused.lock().unwrap();
        assert!((until - now() - 120.0).abs() < 5.0);
        assert_eq!(in_a_row, 1);
    }

    /// Against real GitHub with a token of yours (read-only):
    /// `NOD_LIVE_GH_TOKEN=$(gh auth token) cargo test live_inbox -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_inbox() {
        let token = std::env::var("NOD_LIVE_GH_TOKEN").expect("NOD_LIVE_GH_TOKEN");
        let g = Gh {
            session: std::sync::Arc::new(Session::new(
                "live",
                Hosts::new("https://github.com"),
                "cid",
            )),
            pat: Some(token),
        };
        let first = g.requested_prs(false).unwrap();
        let second = g.requested_prs(false).unwrap();
        assert_eq!(first, second);
        g.shared().requested.lock().unwrap().next_look = 0.0;
        let url = g.url("notifications?all=true&per_page=50");
        let p = g.page(&url).unwrap();
        println!(
            "{} requested; inbox again: changed={} poll={:?}",
            first.len(),
            p.changed,
            p.poll
        );
        assert!(!p.changed, "an unchanged inbox comes back as 304");
    }

    #[test]
    fn how_long_to_pause() {
        assert_eq!(pause_for(Some("30"), None, None, 5, 0.0), 30.0);
        assert_eq!(pause_for(None, Some("0"), Some("1300"), 0, 1000.0), 301.0);
        assert_eq!(pause_for(None, Some("12"), Some("1300"), 0, 1000.0), 60.0);
        assert_eq!(pause_for(None, None, None, 1, 0.0), 120.0);
        assert_eq!(pause_for(None, None, None, 30, 0.0), 900.0);
    }

    #[test]
    fn pr_and_ci() {
        let f = fake::serve(vec![
            (
                "GET /repos/o/r/pulls/3",
                200,
                json!({"title": "Fix", "user": {"login": "alice"}, "html_url": "h", "head": {"sha": "f00d"}, "base": {"ref": "main"}, "draft": false, "state": "closed", "merged": true, "body": "b"}).to_string(),
            ),
            (
                "GET /repos/o/r/commits/f00d/check-runs",
                200,
                json!({"check_runs": [{"status": "completed", "conclusion": "success"}, {"status": "in_progress", "conclusion": null}]}).to_string(),
            ),
            ("GET /repos/o/r/commits/f00d/status", 200, json!({"statuses": [{"state": "success"}]}).to_string()),
            (
                "POST /graphql",
                200,
                json!({"data": {"repository": {"pullRequest": {"state": "OPEN", "isDraft": false, "reviewDecision": "APPROVED", "headRefOid": "f00d", "title": "Fix", "url": "h", "author": {"login": "alice"}, "additions": 4, "deletions": 1, "changedFiles": 2, "headRefName": "fix", "baseRefName": "main", "merged": false}}}}).to_string(),
            ),
        ]);
        let g = gh(&f, "t2");
        let p = g.fetch_pr("o/r", 3).unwrap();
        assert_eq!(
            (p.state.as_str(), p.head.as_str(), p.author.as_str()),
            ("merged", "f00d", "alice")
        );
        assert_eq!(g.ci_state(&pr()).unwrap(), "pending");
        let st = g.pr_status("o/r", 3).unwrap();
        assert_eq!(
            (st.state.as_str(), st.decision.as_str(), st.ci.as_str()),
            ("open", "APPROVED", "pending")
        );
        assert_eq!(
            (st.additions, st.changed_files, st.base_ref.as_str()),
            (Some(4), Some(2), "main")
        );
        let seen = f.seen.lock().unwrap();
        let gq = seen.iter().find(|r| r.path == "/graphql").unwrap();
        assert!(gq.body.contains("\"owner\":\"o\"") && gq.body.contains("\"number\":3"));
    }

    #[test]
    fn fetches_author_avatar() {
        let gif = "GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let f = fake::serve_with(vec![
            (
                "GET /users/1769782410",
                200,
                json!({"login": "1769782410", "avatar_url": "/avatars/1769782410.gif"}).to_string(),
                vec![],
            ),
            (
                "GET /avatars/1769782410.gif",
                200,
                gif.into(),
                vec![("Content-Type", "image/gif")],
            ),
        ]);
        let g = gh(&f, "tok");
        let got = g.author_avatar("1769782410").unwrap().unwrap();
        assert!(got.starts_with("data:image/gif;base64,"));
        assert!(g.author_avatar("../bad").unwrap().is_none());
    }

    #[test]
    fn merged_status_and_missing_pr() {
        let f = fake::serve(vec![(
            "POST /graphql",
            200,
            json!({"data": {"repository": {"pullRequest": {"state": "MERGED", "merged": true, "reviewDecision": null}}}}).to_string(),
        )]);
        let g = gh(&f, "t3");
        let st = g.pr_status("o/r", 3).unwrap();
        assert_eq!((st.state.as_str(), st.ci.as_str()), ("merged", ""));
        let f2 = fake::serve(vec![("POST /graphql", 200, json!({"data": {"repository": null}, "errors": [{"message": "Could not resolve to a Repository"}]}).to_string())]);
        let e = gh(&f2, "t3b").pr_status("o/r", 3).unwrap_err().to_string();
        assert!(
            e.contains("not found") && !crate::forge::is_network(&e),
            "{e}"
        );
    }

    #[test]
    fn progress_reuses_only_my_comment_and_stays_out_of_discussion() {
        let marked = format!("{}\nreviewing", crate::forge::PROGRESS_MARK);
        let f = fake::serve(vec![
            (
                "GET /repos/o/r/issues/3/comments",
                200,
                json!([
                    {"id": 8, "user": {"login": "alice"}, "body": marked},
                    {"id": 9, "user": {"login": "me"}, "body": "keep this"}
                ])
                .to_string(),
            ),
            (
                "POST /repos/o/r/issues/3/comments",
                201,
                json!({"id":10}).to_string(),
            ),
            ("PATCH /repos/o/r/issues/comments/10", 200, "{}".into()),
            (
                "GET /repos/o/r/issues/3/comments",
                200,
                json!([
                    {"id": 8, "user": {"login": "alice"}, "body": marked},
                    {"id": 9, "user": {"login": "me"}, "body": "keep this"},
                    {"id": 10, "user": {"login": "Me"}, "body": marked}
                ])
                .to_string(),
            ),
            ("GET /repos/o/r/pulls/3/reviews", 200, "[]".into()),
            ("GET /repos/o/r/pulls/3/comments", 200, "[]".into()),
        ]);
        let g = gh(&f, "progress");
        assert_eq!(g.find_progress(&pr(), "me").unwrap(), None);
        let id = g.progress_comment(&pr(), None, "reviewing").unwrap();
        assert_eq!(id, Some(10));
        g.progress_comment(&pr(), id, "done").unwrap();
        let (existing, text) = g.find_progress(&pr(), "me").unwrap().unwrap();
        assert_eq!(text, "reviewing");
        assert_eq!(
            g.progress_comment(&pr(), Some(existing), "again").unwrap(),
            id
        );
        assert_eq!(g.discussion(&pr()).unwrap(), "[comment] me: keep this");
        let seen = f.seen.lock().unwrap();
        let writes: Vec<_> = seen.iter().filter(|r| r.method != "GET").collect();
        assert_eq!(writes.len(), 3);
        assert_eq!(
            serde_json::from_str::<Value>(&writes[0].body).unwrap()["body"],
            marked
        );
        assert!(writes[1..]
            .iter()
            .all(|r| r.method == "PATCH" && r.path.ends_with("/10")));
    }

    #[test]
    fn delivery_lookup_checks_actor_commit_and_marker_across_pages() {
        let marker = "<!-- nod-review v1 id=abc -->";
        let row = |login: &str, head: &str, id: u64| {
            json!({
                "id":id,"user":{"login":login},"commit_id":head,"state":"APPROVED",
                "body":format!("ok\r\n\r\n{marker}"),"html_url":format!("https://github.com/o/r/pull/3#pullrequestreview-{id}")
            })
        };
        let f = fake::serve_with(vec![
            (
                "GET /repos/o/r/pulls/3/reviews?per_page=100",
                200,
                json!([row("copycat", "f00d", 1)]).to_string(),
                vec![(
                    "Link",
                    "<{base}/repos/o/r/pulls/3/reviews?page=2>; rel=\"next\"",
                )],
            ),
            (
                "GET /repos/o/r/pulls/3/reviews?page=2",
                200,
                json!([row("me", "old", 2)]).to_string(),
                vec![(
                    "Link",
                    "<{base}/repos/o/r/pulls/3/reviews?page=3>; rel=\"next\"",
                )],
            ),
            (
                "GET /repos/o/r/pulls/3/reviews?page=3",
                200,
                json!([row("Me", "f00d", 3)]).to_string(),
                vec![],
            ),
        ]);
        let g = gh(&f, "delivery-three-pages");
        let found = g.lookup_review(&pr(), "me", marker).unwrap().unwrap();
        assert_eq!(found.id, 3);
        assert_eq!(found.event, "APPROVE");
        assert_eq!(f.seen.lock().unwrap().len(), 3);
        assert!(g
            .lookup_review(&pr(), "me", "other marker")
            .unwrap()
            .is_none());
    }

    #[test]
    fn delivery_lookup_rejects_incomplete_or_ambiguous_history() {
        let row = json!({"id":1,"user":{"login":"me"},"commit_id":"f00d","state":"COMMENTED",
            "body":"ok\nmarker","html_url":"https://example.invalid/1"});
        for (i, data, headers) in [
            (1, json!([row, row]), vec![]),
            (
                2,
                json!([row]),
                vec![(
                    "Link",
                    "<{base}/repos/o/r/pulls/3/reviews?page=2>; rel=\"next\"",
                )],
            ),
            (
                3,
                json!([row]),
                vec![(
                    "Link",
                    "<{base}/repos/o/r/pulls/4/reviews?page=2>; rel=\"next\"",
                )],
            ),
        ] {
            let f = fake::serve_with(vec![(
                "GET /repos/o/r/pulls/3/reviews?per_page=100",
                200,
                data.to_string(),
                headers,
            )]);
            let g = gh(&f, &format!("delivery-bad-{i}"));
            assert!(g.lookup_review(&pr(), "me", "marker").is_err());
            if i == 3 {
                assert_eq!(f.seen.lock().unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn delivery_classifies_only_known_validation_errors() {
        for (i, error, kind) in [
            (
                1,
                json!({"errors":[{"field":"line","code":"invalid"}]}),
                Rejection::InlineLocation,
            ),
            (
                2,
                json!({"errors":["Can not approve your own pull request"]}),
                Rejection::Approval,
            ),
            (3, json!({"message":"Validation failed"}), Rejection::Other),
            (
                4,
                json!({"errors":["Position is invalid", "unknown"]}),
                Rejection::Other,
            ),
        ] {
            let f = fake::serve(vec![(
                "POST /repos/o/r/pulls/3/reviews",
                422,
                error.to_string(),
            )]);
            let g = gh(&f, &format!("delivery-422-{i}"));
            let err = g
                .post_review(&pr(), &json!({"event":"APPROVE"}))
                .unwrap_err();
            assert_eq!(err.downcast_ref::<Rejection>(), Some(&kind));
        }
    }

    #[test]
    fn posts_lists_and_dismisses_reviews() {
        let f = fake::serve(vec![
            (
                "POST /repos/o/r/pulls/3/reviews",
                200,
                json!({"id": 41, "html_url": "https://github.com/o/r/pull/3#pullrequestreview-41"})
                    .to_string(),
            ),
            (
                "GET /repos/o/r/pulls/3/reviews",
                200,
                json!([{"id": 41, "state": "APPROVED"}, {"id": 7, "state": "COMMENTED"}])
                    .to_string(),
            ),
            (
                "PUT /repos/o/r/pulls/3/reviews/41/dismissals",
                200,
                "{}".into(),
            ),
            (
                "GET /repos/o/r/pulls/3/files",
                200,
                json!([{"filename": "a.rs", "patch": "@@ -1 +1,2 @@\n x\n+y"}]).to_string(),
            ),
        ]);
        let g = gh(&f, "t4");
        let (url, id) = g
            .post_review(&pr(), &json!({"event": "APPROVE", "body": "ok"}))
            .unwrap();
        assert_eq!(
            (url.as_str(), id),
            ("https://github.com/o/r/pull/3#pullrequestreview-41", 41)
        );
        assert_eq!(
            g.list_reviews(&pr()).unwrap(),
            vec![(41, "APPROVED".into()), (7, "COMMENTED".into())]
        );
        g.dismiss_review(&pr(), 41, "new commits").unwrap();
        assert_eq!(g.diff_lines(&pr()).unwrap()["a.rs"].len(), 2);
        let seen = f.seen.lock().unwrap();
        assert!(seen[0].body.contains("\"event\":\"APPROVE\""));
        let d = seen.iter().find(|r| r.method == "PUT").unwrap();
        assert!(d.body.contains("DISMISS") && d.body.contains("new commits"));
    }

    #[test]
    fn errors_name_the_cause_and_never_the_token() {
        let f = fake::serve(vec![
            (
                "GET /repos/o/r/pulls/3",
                404,
                json!({"message": "Not Found"}).to_string(),
            ),
            (
                "GET /user",
                401,
                json!({"message": "Bad credentials"}).to_string(),
            ),
        ]);
        let g = gh(&f, "t5");
        let e = g.fetch_pr("o/r", 3).unwrap_err().to_string();
        assert!(e.contains("HTTP 404") && e.contains("no access"), "{e}");
        let e = g.current_user().unwrap_err().to_string();
        assert!(e.contains(SIGNIN_REQUIRED), "{e}");
        assert!(!e.contains("ghu_tok"));
        // the 401 was retried once with a token re-read from the keychain
        assert_eq!(
            f.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.path == "/user")
                .count(),
            2
        );
    }

    #[test]
    fn a_personal_access_token_replaces_the_sign_in() {
        let f = fake::serve(vec![
            ("GET /user", 200, json!({"login": "me"}).to_string()),
            (
                "GET /repos/o/r/pulls/3",
                401,
                json!({"message": "Bad credentials"}).to_string(),
            ),
        ]);
        crate::secrets::use_fake(); // nothing signed in: the token alone must do
        let g = Gh {
            session: std::sync::Arc::new(Session::new("pat1", Hosts::at(&f.url), "cid")),
            pat: Some("ghp_abc".into()),
        };
        assert_eq!(g.current_user().unwrap(), "me");
        assert_eq!(f.seen.lock().unwrap()[0].auth, "Bearer ghp_abc");
        let e = g.fetch_pr("o/r", 3).unwrap_err().to_string();
        assert!(
            e.contains("personal access token") && !e.contains(SIGNIN_REQUIRED),
            "{e}"
        );
    }

    #[test]
    fn clones_with_a_header_not_a_url_token() {
        let f = fake::serve(vec![]);
        let g = gh(&f, "t6");
        match g.remote("o/r").unwrap() {
            Remote::Git { url, header } => {
                assert_eq!(url, format!("{}/o/r.git", f.url));
                assert!(!url.contains("ghu_tok"));
                assert!(header.unwrap().starts_with("Authorization: Basic "));
            }
        }
    }

    #[test]
    fn client_id_setting_overrides_the_default() {
        let mut acc = crate::config::ForgeAccount {
            id: "ghe".into(),
            kind: "github".into(),
            ..Default::default()
        };
        assert_eq!(
            client_id(&acc),
            super::super::github_auth::DEFAULT_CLIENT_ID
        );
        acc.settings
            .insert("client_id".into(), toml::Value::String(" Iv1.corp ".into()));
        assert_eq!(client_id(&acc), "Iv1.corp");
    }

    #[test]
    fn rejects_cross_origin_next_links_and_redacts_echoed_tokens() {
        assert!(same_api_origin(
            "https://git.corp.example/api/v3/repos/o/r/issues?page=2",
            "https://git.corp.example/api/v3"
        ));
        assert!(!same_api_origin(
            "https://evil.example/api/v3/repos/o/r?page=2",
            "https://git.corp.example/api/v3"
        ));
        assert!(!same_api_origin(
            "https://git.corp.example/api/v3evil/x?page=2",
            "https://git.corp.example/api/v3"
        ));
        let f = fake::serve_with(vec![
            (
                "GET /repos/o/r/issues/3/comments?per_page=100",
                200,
                "[]".into(),
                vec![("Link", "<https://evil.example/steal?page=2>; rel=\"next\"")],
            ),
            (
                "GET /repos/o/r/pulls/3",
                500,
                "echoed ghp_secret123".into(),
                vec![],
            ),
        ]);
        crate::secrets::use_fake();
        let g = Gh {
            session: std::sync::Arc::new(Session::new("sec1", Hosts::at(&f.url), "cid")),
            pat: Some("ghp_secret123".into()),
        };
        assert!(g
            .get_all("repos/o/r/issues/3/comments?per_page=100", None)
            .is_err());
        let err = g.fetch_pr("o/r", 3).unwrap_err().to_string();
        assert!(!err.contains("ghp_secret123"), "{err}");

        let g2 = Gh {
            session: std::sync::Arc::new(Session::new("sec1", Hosts::at(&f.url), "cid")),
            pat: Some("ghp_other456".into()),
        };
        assert!(!std::sync::Arc::ptr_eq(&g.shared(), &g2.shared()));
    }

    #[test]
    fn discussion_sorts_entries_chronologically_before_truncating() {
        let f = fake::serve(vec![
            (
                "GET /repos/o/r/issues/3/comments",
                200,
                json!([{"created_at": "2026-01-03T00:00:00Z", "user": {"login": "c"}, "body": "newest"}])
                    .to_string(),
            ),
            (
                "GET /repos/o/r/pulls/3/reviews",
                200,
                json!([{"submitted_at": "2026-01-02T00:00:00Z", "state": "COMMENTED", "user": {"login": "b"}, "body": "middle"}])
                    .to_string(),
            ),
            (
                "GET /repos/o/r/pulls/3/comments",
                200,
                json!([{"id": 1, "created_at": "2026-01-01T00:00:00Z", "user": {"login": "a"}, "path": "x.rs", "line": 1, "body": "oldest"}])
                    .to_string(),
            ),
        ]);
        let g = gh(&f, "chrono");
        let text = g.discussion(&pr()).unwrap();
        let i_old = text.find("oldest").unwrap();
        let i_mid = text.find("middle").unwrap();
        let i_new = text.find("newest").unwrap();
        assert!(i_old < i_mid && i_mid < i_new, "{text}");
    }
}
