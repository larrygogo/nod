//! GitLab REST v4. Nod keys use the full target project path and the MR's project-local IID.
//! GitLab exposes notes, line discussions, and the current user's approval as separate writes.

use std::collections::HashMap;
use std::sync::OnceLock;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::http::{basic, enc, fetch_avatar_data_url, valid_avatar_login, Api};
use super::registry::Builtin;
use super::{DiffLines, Forge, Pr, PrStatus, Remote};
use crate::config::valid_gitlab_url;
use crate::plugins::form::{b, f, p, Plugin, L};

pub struct GitLab {
    web: String,
    token: String,
    api: Api,
    me: OnceLock<String>,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// Strip the instance mount point, retaining every group and subgroup.
pub(super) fn project_path<'a>(instance: &str, path: &'a str) -> Option<&'a str> {
    let prefix = instance
        .trim()
        .trim_end_matches('/')
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map(|(_, p)| p);
    match prefix {
        Some(p) => path.strip_prefix(p)?.strip_prefix('/'),
        None => Some(path),
    }
}

fn valid_project(repo: &str) -> bool {
    repo.contains('/')
        && repo.split('/').all(|p| {
            !matches!(p, "" | "." | "..")
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        })
}

fn mr_path(repo: &str, iid: u64) -> String {
    format!("/projects/{}/merge_requests/{iid}", enc(repo))
}

fn path(pr: &Pr) -> String {
    mr_path(&pr.repo, pr.number)
}

fn to_pr(repo: &str, iid: u64, d: &Value) -> Result<Pr> {
    ensure!(
        d["iid"].as_u64() == Some(iid),
        "GitLab returned a different MR"
    );
    let head = d["sha"]
        .as_str()
        .unwrap_or_else(|| s(&d["diff_refs"], "head_sha"));
    let author = s(&d["author"], "username");
    let base = s(d, "target_branch");
    let state = match s(d, "state") {
        "opened" => "open",
        "merged" => "merged",
        "closed" | "locked" => "closed",
        _ => anyhow::bail!("GitLab returned an unknown MR state"),
    };
    ensure!(
        state != "open" || (!author.is_empty() && !base.is_empty() && !head.is_empty()),
        "GitLab MR is missing its author, target branch or head SHA"
    );
    Ok(Pr {
        run_key: None,
        repo: repo.into(),
        number: iid,
        title: s(d, "title").into(),
        author: author.into(),
        url: s(d, "web_url").into(),
        head: head.into(),
        base: base.into(),
        // start_sha is the target tip at diff creation. base_sha is the merge base.
        base_sha: s(&d["diff_refs"], "start_sha").into(),
        draft: d["draft"] == true || d["work_in_progress"] == true,
        state: state.into(),
        body: s(d, "description").into(),
    })
}

fn ci(d: &Value) -> &'static str {
    let pipeline = if d["head_pipeline"].is_object() {
        &d["head_pipeline"]
    } else {
        &d["pipeline"]
    };
    let ref_name = s(pipeline, "ref");
    let synthetic = ref_name.starts_with("refs/merge-requests/")
        && (ref_name.ends_with("/merge") || ref_name.ends_with("/train"));
    // A newly opened MR can already have a SHA while the diff and pipeline
    // still belong to the previous push or have not been populated yet.
    let syncing = d
        .get("diff_refs")
        .is_some_and(|refs| refs.is_null() || s(refs, "head_sha") != s(d, "sha"))
        || matches!(
            s(d, "detailed_merge_status"),
            "ci_still_running" | "ci_must_pass" | "approvals_syncing"
        );
    match s(pipeline, "status") {
        "failed" | "canceled" => "failure",
        _ if syncing => "pending",
        // Merged results pipelines run on a synthetic commit. A stale branch pipeline
        // must not turn a newer MR green.
        _ if !s(pipeline, "sha").is_empty() && s(pipeline, "sha") != s(d, "sha") && !synthetic => {
            "pending"
        }
        "success" => "success",
        "skipped" => "none",
        "" if pipeline.is_null() => "none",
        _ => "pending",
    }
}

/// GitLab interprets slash commands on their own lines even in API-created notes.
/// Encode the leading slash before sending any reviewer or repository text.
fn note_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(|line| {
            if line.trim_start().starts_with('/') {
                line.replacen('/', "&#47;", 1)
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Added lines need only new_line. Context lines need both line numbers, including
/// any offset introduced by deletions earlier in the hunk.
fn positions(patch: &str) -> impl Iterator<Item = (u64, Option<u64>)> + '_ {
    let mut cursor = None;
    patch.lines().filter_map(move |line| {
        if let Some(h) = line.strip_prefix("@@ -") {
            let start = |part: &str| part.split([',', ' ']).next()?.parse::<u64>().ok();
            cursor = h
                .split_once(" +")
                .and_then(|(a, b)| Some((start(a)?, start(b)?)));
            return None;
        }
        let (old, new) = cursor?;
        match line.as_bytes().first()? {
            b'-' => {
                cursor = Some((old.checked_add(1)?, new));
                None
            }
            b'+' => {
                cursor = Some((old, new.checked_add(1)?));
                Some((new, None))
            }
            b' ' => {
                cursor = Some((old.checked_add(1)?, new.checked_add(1)?));
                Some((new, Some(old)))
            }
            _ => None,
        }
    })
}

/// GitLab has no approval ID. Identify this user's specific approval by the server
/// timestamp. Zero means we cannot safely attribute an existing approval to Nod.
fn approval(d: &Value, me: &str) -> Result<Option<u64>> {
    let mine = d["approved_by"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| s(&a["user"], "username").eq_ignore_ascii_case(me));
    if let Some(a) = mine {
        let stamp = s(a, "approved_at");
        if !stamp.is_empty() {
            let digest = Sha256::digest(format!("{}:{stamp}", a["user"]["id"]));
            return Ok(Some(u64::from_be_bytes(digest[..8].try_into().unwrap())));
        }
        return Ok(Some(0));
    }
    ensure!(
        d["approved_by"].is_array() || d["user_has_approved"].is_boolean(),
        "GitLab returned no approval state"
    );
    Ok((d["user_has_approved"] == true).then_some(0))
}

impl GitLab {
    pub fn new(url: &str, token: &str) -> Self {
        let web = if url.trim().is_empty() {
            "https://gitlab.com"
        } else {
            url.trim().trim_end_matches('/')
        };
        let token = token.trim();
        Self {
            web: web.into(),
            token: token.into(),
            // ureq strips Authorization on redirects. GitLab accepts Bearer for PATs.
            api: Api::new(
                &format!("{web}/api/v4"),
                "Authorization",
                &format!("Bearer {token}"),
            ),
            me: OnceLock::new(),
        }
    }

    fn me(&self) -> Result<&str> {
        if let Some(me) = self.me.get() {
            return Ok(me);
        }
        ensure!(
            !self.web.is_empty() && valid_gitlab_url(&self.web),
            "Use the GitLab web root without credentials, query parameters or /api/v4"
        );
        ensure!(
            !self.token.is_empty(),
            "GitLab requires a personal access token"
        );
        let user = self.api.get("/user")?;
        let me = s(&user, "username");
        ensure!(!me.is_empty(), "GitLab returned no username for this token");
        Ok(self.me.get_or_init(|| me.to_string()))
    }

    fn pages(&self, path: &str) -> Result<Vec<Value>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1..=20 {
            let response = self
                .api
                .get(&format!("{path}{sep}per_page=100&page={page}"))?;
            let Value::Array(items) = response else {
                anyhow::bail!("GitLab expected a list at {path}")
            };
            let done = items.len() < 100;
            all.extend(items);
            if done {
                return Ok(all);
            }
        }
        anyhow::bail!("GitLab pagination exceeded 20 pages at {path}")
    }

    fn mr(&self, repo: &str, iid: u64) -> Result<Value> {
        ensure!(
            valid_project(repo) && iid > 0,
            "Invalid GitLab project path or MR number"
        );
        self.api.get(&mr_path(repo, iid))
    }

    fn notes(&self, pr: &Pr) -> Result<Vec<Value>> {
        self.pages(&format!("{}/notes?order_by=created_at&sort=desc", path(pr)))
    }

    fn diffs(&self, pr: &Pr) -> Result<HashMap<String, Value>> {
        Ok(self
            .pages(&format!("{}/diffs", path(pr)))?
            .into_iter()
            .filter(|f| f["deleted_file"] != true && !s(f, "diff").is_empty())
            .map(|f| (s(&f, "new_path").to_string(), f))
            .collect())
    }

    fn my_approval(&self, pr: &Pr) -> Result<Option<u64>> {
        approval(
            &self.api.get(&format!("{}/approvals", path(pr)))?,
            self.me()?,
        )
    }

    fn approve(&self, pr: &Pr, writer: &mut super::parts::Writer<'_>) -> Result<u64> {
        let me = self.me()?;
        let existing = self.my_approval(pr)?;
        // Publishing discussions can take several requests. The SHA guard alone
        // cannot catch a draft conversion or every change of target branch.
        let current = self.fetch_pr(&pr.repo, pr.number)?;
        ensure!(
            current.state == "open"
                && !current.draft
                && current.head == pr.head
                && current.base == pr.base
                && current.author == pr.author,
            "GitLab MR changed before approval"
        );
        writer.vote(existing, || {
            let result = self.api.send(
                "POST",
                &format!("{}/approve", path(pr)),
                &json!({"sha": pr.head}),
            )?;
            let id = approval(&result, me)?
                .context("GitLab did not confirm approval by this account")?;
            if id == 0 {
                crate::warn!(
                    "{}: GitLab returned no approval timestamp. Withdraw this approval in GitLab.",
                    pr.key()
                );
            }
            Ok(id)
        })
    }

    /// Post discussions first. Reuse this account's notes from partial attempts and
    /// keep any finding that GitLab cannot position in the summary.
    fn inline(
        &self,
        pr: &Pr,
        review: &Value,
        posted: &HashMap<String, u64>,
        writer: &mut super::parts::Writer<'_>,
    ) -> Result<String> {
        let mut summary = s(review, "body").to_string();
        let Some(comments) = review["comments"].as_array().filter(|v| !v.is_empty()) else {
            return Ok(summary);
        };
        let diffs = self.diffs(pr)?;
        let d = self.mr(&pr.repo, pr.number)?;
        let refs = &d["diff_refs"];
        ensure!(
            s(&d, "sha") == pr.head && s(&d, "target_branch") == pr.base,
            "GitLab MR changed before posting discussions"
        );
        let current = s(refs, "head_sha") == pr.head
            && !s(refs, "base_sha").is_empty()
            && !s(refs, "start_sha").is_empty();
        for (index, c) in comments.iter().enumerate() {
            let file = s(c, "path");
            let line = c["line"].as_u64().unwrap_or_default();
            let text = s(c, "body");
            let tag = Sha256::digest(format!("{file}:{line}"));
            let body = format!("{}\n\n<!-- Nod {} {tag:x} -->", note_text(text), pr.head);
            let mut placement = None;
            if let Some(f) = diffs.get(file).filter(|_| current) {
                if let Some((_, old)) = positions(s(f, "diff")).find(|(n, _)| *n == line) {
                    let mut position = json!({
                        "position_type": "text", "base_sha": refs["base_sha"], "head_sha": pr.head,
                        "start_sha": refs["start_sha"], "old_path": f["old_path"], "new_path": file, "new_line": line
                    });
                    if let Some(old) = old {
                        position["old_line"] = json!(old);
                    }
                    placement = Some(position);
                }
            }
            let sent = writer.note(
                Some(index),
                &body,
                placement.is_some(),
                |marked| {
                    Ok(posted
                        .get(marked)
                        .map(|&id| (format!("{}#note_{id}", pr.url), id)))
                },
                |marked| {
                    let result = self.api.send(
                        "POST",
                        &format!("{}/discussions", path(pr)),
                        &json!({"position":placement,"body":marked}),
                    )?;
                    let id = result["notes"][0]["id"].as_u64().unwrap_or_default();
                    Ok((String::new(), id))
                },
            )?;
            if sent.is_some() {
                continue;
            }
            summary.push_str(&format!("\n\n---\n`{file}:{line}`\n\n{text}"));
        }
        Ok(summary)
    }
}

impl Forge for GitLab {
    fn current_user(&self) -> Result<String> {
        Ok(self.me()?.to_string())
    }

    fn requested_prs(&self, _teams: bool) -> Result<Vec<(String, u64)>> {
        let me = self.me()?;
        let items = self.pages(&format!(
            "/merge_requests?scope=all&state=opened&reviewer_username={}",
            enc(me)
        ))?;
        let mut out = Vec::new();
        for mr in items {
            // Older instances may ignore the reviewer filter.
            if !mr["reviewers"]
                .as_array()
                .is_some_and(|rs| rs.iter().any(|r| s(r, "username").eq_ignore_ascii_case(me)))
            {
                continue;
            }
            let Some(iid) = mr["iid"].as_u64() else {
                continue;
            };
            let project = s(&mr["references"], "full")
                .rsplit_once('!')
                .map(|(r, _)| r.to_owned())
                .or_else(|| {
                    let (_, p, n) = super::parse_url(s(&mr, "web_url"))?;
                    if n != iid {
                        return None;
                    }
                    project_path(&self.web, &p).map(str::to_owned)
                });
            if let Some(repo) = project.filter(|p| valid_project(p)) {
                out.push((repo, iid));
            }
        }
        Ok(out)
    }

    fn fetch_pr(&self, repo: &str, number: u64) -> Result<Pr> {
        to_pr(repo, number, &self.mr(repo, number)?)
    }

    fn ci_state(&self, pr: &Pr) -> Result<String> {
        let d = self.mr(&pr.repo, pr.number)?;
        ensure!(
            to_pr(&pr.repo, pr.number, &d)?.head == pr.head,
            "GitLab MR changed during CI check"
        );
        Ok(ci(&d).into())
    }

    fn pr_status(&self, repo: &str, number: u64) -> Result<PrStatus> {
        let d = self.mr(repo, number)?;
        let pr = to_pr(repo, number, &d)?;
        let mut st = PrStatus {
            state: pr.state.clone(),
            draft: pr.draft,
            head: pr.head.clone(),
            title: pr.title.clone(),
            url: pr.url.clone(),
            author: pr.author.clone(),
            changed_files: s(&d, "changes_count").parse().ok(),
            head_ref: s(&d, "source_branch").into(),
            base_ref: pr.base.clone(),
            ..Default::default()
        };
        if pr.state == "open" {
            st.ci = ci(&d).into();
            if let Ok(votes) = self.api.get(&format!("{}/approvals", path(&pr))) {
                st.mine_approved = approval(&votes, self.me()?).ok().map(|id| id.is_some());
                // GitLab can return approved=true when there are no required votes.
                if votes["approved"] == true
                    && votes["approved_by"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty())
                {
                    st.decision = "APPROVED".into();
                }
            }
        }
        Ok(st)
    }

    fn discussion(&self, pr: &Pr) -> Result<String> {
        let mut comments = Vec::new();
        for c in self.notes(pr)?.iter().rev() {
            let body = s(c, "body");
            if c["system"] == true || super::is_progress(body) {
                continue;
            }
            let pos = &c["position"];
            let file = s(pos, "new_path");
            if !file.is_empty() {
                let at = pos["new_line"]
                    .as_u64()
                    .or_else(|| pos["old_line"].as_u64())
                    .map(|l| format!(":{l}"))
                    .unwrap_or_default();
                comments.push(format!(
                    "[inline] {} {file}{at}: {}",
                    s(&c["author"], "username"),
                    crate::util::truncate(body, 600)
                ));
            } else {
                comments.push(format!(
                    "[comment] {}: {}",
                    s(&c["author"], "username"),
                    crate::util::truncate(body, 600)
                ));
            }
        }
        Ok(crate::util::keep_last(
            &comments.join("\n"),
            super::DISCUSSION_CHARS,
        ))
    }

    fn find_progress(&self, pr: &Pr, me: &str) -> Result<Option<(u64, String)>> {
        Ok(self
            .notes(pr)?
            .iter()
            .filter(|c| s(&c["author"], "username").eq_ignore_ascii_case(me))
            .find_map(|c| Some((c["id"].as_u64()?, super::progress_text(s(c, "body"))?))))
    }

    fn progress_comment(&self, pr: &Pr, id: Option<u64>, text: &str) -> Result<Option<u64>> {
        let data = json!({"body":format!("{}\n{}",super::PROGRESS_MARK,note_text(text))});
        let notes = format!("{}/notes", path(pr));
        if let Some(id) = id {
            self.api.send("PUT", &format!("{notes}/{id}"), &data)?;
            return Ok(Some(id));
        }
        let note = self.api.send("POST", &notes, &data)?;
        Ok(Some(note["id"].as_u64().context("Missing GitLab note ID")?))
    }

    fn diff_lines(&self, pr: &Pr) -> Result<DiffLines> {
        Ok(self
            .diffs(pr)?
            .into_iter()
            .map(|(file, f)| (file, positions(s(&f, "diff")).map(|(n, _)| n).collect()))
            .collect())
    }

    fn review_endpoint(&self) -> Option<&str> {
        Some(&self.api.base)
    }

    fn multipart(&self) -> bool {
        true
    }

    fn post_parts(
        &self,
        pr: &Pr,
        review: &Value,
        writer: &mut super::parts::Writer<'_>,
    ) -> Result<(String, u64)> {
        ensure!(
            s(review, "commit_id") == pr.head && !pr.head.is_empty(),
            "GitLab review commit mismatch"
        );
        let me = self.me()?;
        let mut posted = HashMap::new();
        for note in self
            .notes(pr)?
            .into_iter()
            .filter(|n| s(&n["author"], "username").eq_ignore_ascii_case(me) && n["system"] != true)
        {
            let body = s(&note, "body").replace("\r\n", "\n");
            let id = note["id"].as_u64().unwrap_or_default();
            // Zero is not a receipt. Conflicting IDs cannot prove which note we sent.
            posted
                .entry(body)
                .and_modify(|old| {
                    if *old != id {
                        *old = 0;
                    }
                })
                .or_insert(id);
        }
        let summary = self.inline(pr, review, &posted, writer)?;
        let body = format!("{}\n\n<!-- Nod {} -->", note_text(&summary), pr.head);
        let approval = if review["event"] == "APPROVE" {
            Some(self.approve(pr, writer)?)
        } else {
            None
        };
        let (url, note_id) = writer
            .note(
                None,
                &body,
                true,
                |marked| {
                    Ok(posted
                        .get(marked)
                        .map(|&id| (format!("{}#note_{id}", pr.url), id)))
                },
                |marked| {
                    let result = self.api.send(
                        "POST",
                        &format!("{}/notes", path(pr)),
                        &json!({"body":marked}),
                    )?;
                    let id = result["id"]
                        .as_u64()
                        .filter(|id| *id != 0)
                        .context("Missing GitLab review note ID")?;
                    Ok((format!("{}#note_{id}", pr.url), id))
                },
            )?
            .context("Missing GitLab summary")?;
        Ok((url, approval.unwrap_or(note_id)))
    }

    fn owns_approval(&self, id: u64) -> bool {
        id != 0
    }

    fn list_reviews(&self, pr: &Pr) -> Result<Vec<(u64, String)>> {
        match self.my_approval(pr)? {
            None => Ok(vec![]),
            Some(0) => {
                anyhow::bail!("GitLab did not identify this approval. Withdraw it in GitLab.")
            }
            Some(id) => Ok(vec![(id, "APPROVED".into())]),
        }
    }

    fn dismiss_review(&self, pr: &Pr, id: u64, _message: &str) -> Result<()> {
        // /unapprove always removes the current user's vote. Re-check immediately
        // before writing to avoid withdrawing a later manual approval.
        ensure!(
            id != 0 && self.my_approval(pr)? == Some(id),
            "GitLab approval changed"
        );
        self.api
            .send("POST", &format!("{}/unapprove", path(pr)), &json!({}))?;
        Ok(())
    }

    fn remote(&self, repo: &str) -> Result<Remote> {
        ensure!(valid_project(repo), "Invalid GitLab project path");
        Ok(Remote::Git {
            url: format!("{}/{repo}.git", self.web),
            header: Some(basic(self.me()?, &self.token)),
        })
    }

    fn head_ref(&self, number: u64) -> String {
        format!("refs/merge-requests/{number}/head")
    }

    fn author_avatar(&self, login: &str) -> Result<Option<String>> {
        if !valid_avatar_login(login) {
            return Ok(None);
        }
        let rows = self.api.get(&format!("/users?username={}", enc(login)))?;
        let avatar = rows
            .as_array()
            .into_iter()
            .flatten()
            .find(|u| s(u, "username").eq_ignore_ascii_case(login))
            .map(|u| s(u, "avatar_url"))
            .unwrap_or_default();
        if avatar.is_empty() {
            return Ok(None);
        }
        let bearer = (!self.token.is_empty()).then(|| format!("Bearer {}", self.token));
        fetch_avatar_data_url(
            avatar,
            &self.web,
            bearer.as_deref().map(|v| ("Authorization", v)),
        )
    }
}

pub static ENTRY: Builtin = Builtin {
    id: "gitlab",
    name: "GitLab",
    default_host: "gitlab.com",
    make: |acc, _| std::sync::Arc::new(GitLab::new(&acc.url, &acc.token)),
    plugin,
};

fn plugin(l: &L) -> Plugin {
    p("gitlab", "forge", "GitLab",
        l.t("审查 GitLab.com 或自建 GitLab 上邀请你审查的合并请求（MR）。",
            "Review merge requests that list you as a reviewer on GitLab.com or a self-managed instance."),
        "gitlab",
        vec![
            f("url", l.t("实例地址", "Instance URL"), "text").ph("https://gitlab.com")
                .help(l.t("GitLab.com 可留空。自建实例填写网页根地址，保留子路径，省略 /api/v4。",
                    "Leave blank for GitLab.com. For self-managed GitLab enter the web root, including any subpath, without /api/v4.")),
            f("token", l.t("个人访问令牌", "Personal access token"), "password")
                .help(l.t("在 GitLab 的「访问令牌」中创建，勾选 api 权限。", "Create a personal access token in GitLab with the api scope.")),
        ],
        vec![b("info", l.t("令牌存系统钥匙串", "Token kept in the system keychain"))],
        &l.doc("forges"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::http::fake;

    const REPO: &str = "g/sub/p";
    const MR: &str = "/api/v4/projects/g%2Fsub%2Fp/merge_requests/9";

    fn detail() -> Value {
        json!({
            "iid":9, "id":7009, "state":"opened", "title":"Fix", "description":"Context",
            "web_url":"https://gitlab.com/g/sub/p/-/merge_requests/9",
            "author":{"username":"first.last_dev"}, "sha":"cafe", "source_branch":"fix", "target_branch":"main",
            "diff_refs":{"head_sha":"cafe", "start_sha":"beef","base_sha":"feed"},
            "changes_count":"2", "head_pipeline":{"status":"success","sha":"cafe"}
        })
    }

    fn vote(time: &str) -> Value {
        json!({"approved_by":[{"user":{"username":"me","id":123},"approved_at":time}]})
    }

    fn server(extra: Vec<(&str, u16, Value)>) -> (GitLab, fake::Fake, Pr) {
        let mut routes = vec![(
            "GET /api/v4/user".into(),
            200,
            json!({"username":"me"}).to_string(),
        )];
        for (route, status, body) in extra {
            let (method, suffix) = route.split_once(' ').unwrap();
            routes.push((format!("{method} {MR}{suffix}"), status, body.to_string()));
        }
        let f = fake::serve(
            routes
                .iter()
                .map(|(r, s, v)| (r.as_str(), *s, v.clone()))
                .collect(),
        );
        let gl = GitLab::new(&f.url, "secret");
        (gl, f, to_pr(REPO, 9, &detail()).unwrap())
    }

    #[test]
    fn fetches_author_avatar() {
        let gif = "GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let f = fake::serve_with(vec![
            (
                "GET /api/v4/users",
                200,
                json!([{"username": "alice", "avatar_url": "/uploads/alice.gif"}]).to_string(),
                vec![],
            ),
            (
                "GET /uploads/alice.gif",
                200,
                gif.into(),
                vec![("Content-Type", "image/gif")],
            ),
        ]);
        let gl = GitLab::new(&f.url, "secret");
        let got = gl.author_avatar("alice").unwrap().unwrap();
        assert!(got.starts_with("data:image/gif;base64,"));
        assert!(gl.author_avatar("missing").unwrap().is_none());
    }

    #[test]
    fn rejects_embedded_credentials_and_redacts_echoed_tokens() {
        for invalid in [
            "https://user:pw@host",
            "https://host/gitlab/api/v4/",
            "https://host?token=value",
        ] {
            assert!(!valid_gitlab_url(invalid));
            assert!(GitLab::new(invalid, "pat").current_user().is_err());
        }
        let f = fake::serve(vec![(
            "GET /api/v4/user",
            401,
            "invalid Bearer glpat-example".into(),
        )]);
        let error = GitLab::new(&f.url, "glpat-example")
            .current_user()
            .unwrap_err()
            .to_string();
        assert!(error.contains("401") && !error.contains("glpat-example"));
    }

    #[test]
    fn polls_only_my_requests_and_uses_the_target_project_and_local_iid() {
        let mut page = vec![
            json!({"reviewers":[{"username":"other"}],"iid":2,"references":{"full":"x/y!2"}});
            100
        ];
        page[99] = json!({"iid":9,"id":7009,"references":{"full":"g/sub/p!9"},"reviewers":[{"username":"me"}]});
        let f = fake::serve(vec![
            ("GET /gitlab/api/v4/user",200,json!({"username":"me"}).to_string()),
            ("GET /gitlab/api/v4/merge_requests?scope=all&state=opened&reviewer_username=me&per_page=100&page=1",200,json!(page).to_string()),
            ("GET /gitlab/api/v4/merge_requests?scope=all&state=opened&reviewer_username=me&per_page=100&page=2",200,
                json!([{"iid":10,"web_url":"https://host/gitlab/g/sub/p/-/merge_requests/10","reviewers":[{"username":"me"}]}]).to_string()),
        ]);
        let mut cfg = crate::config::Config::default();
        cfg.forges.push(crate::config::ForgeAccount {
            kind: "gitlab".into(),
            id: "work".into(),
            url: format!("{}/gitlab/", f.url),
            token: "secret".into(),
            enabled: true,
            ..Default::default()
        });
        let cfg = cfg.validate().unwrap();
        let gl = crate::forge::make(&cfg.forges[0], &cfg).unwrap();
        assert_eq!(gl.current_user().unwrap(), "me");
        assert_eq!(
            gl.requested_prs(true).unwrap(),
            [(REPO.into(), 9), (REPO.into(), 10)]
        );
        assert_eq!(gl.head_ref(9), "refs/merge-requests/9/head");
        assert_eq!(
            gl.remote(REPO).unwrap(),
            Remote::Git {
                url: format!("{}/gitlab/g/sub/p.git", f.url),
                header: Some(basic("me", "secret"))
            }
        );
        assert!(gl.remote("g/../p").is_err());
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen
            .iter()
            .all(|r| r.auth == "Bearer secret" && !r.path.contains("secret")));
        assert_eq!(
            GitLab::new("", "secret").api.base,
            "https://gitlab.com/api/v4"
        );
        assert!(GitLab::new("", "").current_user().is_err());
    }

    #[test]
    fn reads_mr_state_and_the_current_accounts_approval() {
        let (gl, _, pr) = server(vec![
            ("GET ", 200, detail()),
            (
                "GET /approvals",
                200,
                json!({"approved":true,"approved_by":[{"user":{"username":"someone"}}]}),
            ),
        ]);
        assert_eq!(gl.fetch_pr(REPO, 9).unwrap(), pr);
        assert_eq!(pr.base_sha, "beef");
        assert_eq!(pr.author, "first.last_dev");
        assert_eq!(pr.state, "open");
        assert_eq!(gl.ci_state(&pr).unwrap(), "success");
        let st = gl.pr_status(REPO, 9).unwrap();
        assert_eq!(st.mine_approved, Some(false));
        assert_eq!(st.decision, "APPROVED");
        assert_eq!(st.changed_files, Some(2));
        assert_eq!(st.head_ref, "fix");
        let mut d = detail();
        d["work_in_progress"] = json!(true);
        assert!(to_pr(REPO, 9, &d).unwrap().draft);
        d["author"] = Value::Null;
        assert!(to_pr(REPO, 9, &d).is_err());
        d["state"] = json!("merged");
        assert_eq!(to_pr(REPO, 9, &d).unwrap().state, "merged");
    }

    #[test]
    fn a_stale_or_unfinished_pipeline_cannot_pass() {
        assert_eq!(ci(&json!({"sha":"new","diff_refs":null})), "pending");
        assert_eq!(
            ci(
                &json!({"sha":"new","diff_refs":{"head_sha":"old"},"head_pipeline":{"status":"success"}})
            ),
            "pending"
        );
        for (status, expected) in [
            ("success", "success"),
            ("failed", "failure"),
            ("canceled", "failure"),
            ("skipped", "none"),
            ("running", "pending"),
            ("manual", "pending"),
            ("new_status", "pending"),
        ] {
            assert_eq!(ci(&json!({"head_pipeline":{"status":status}})), expected);
        }
        assert_eq!(ci(&json!({"head_pipeline":null})), "none");
        assert_eq!(
            ci(&json!({"head_pipeline":null,"pipeline":{"status":"failed"}})),
            "failure"
        );
        assert_eq!(
            ci(&json!({"detailed_merge_status":"ci_must_pass"})),
            "pending"
        );
        assert_eq!(
            ci(&json!({"sha":"new","head_pipeline":{"sha":"old","status":"success"}})),
            "pending"
        );
        assert_eq!(
            ci(
                &json!({"sha":"new","head_pipeline":{"sha":"synthetic","status":"success","ref":"refs/merge-requests/9/merge"}})
            ),
            "success"
        );
    }

    #[test]
    fn progress_is_editable_and_not_part_of_the_discussion() {
        let progress = format!("{}\nreviewing", super::super::PROGRESS_MARK);
        let notes = json!([
            {"system":true,"body":"changed title"},
            {"id":30,"author":{"username":"someone"},"body":progress},
            {"id":29,"author":{"username":"me"},"body":progress},
            {"id":28,"author":{"username":"alice"},"body":"Check the cache"}
        ]);
        let (gl, f, pr) = server(vec![
            ("GET /notes", 200, notes),
            ("POST /notes", 201, json!({"id":29})),
            ("PUT /notes/29", 200, json!({})),
        ]);
        assert_eq!(
            gl.discussion(&pr).unwrap(),
            "[comment] alice: Check the cache"
        );
        assert_eq!(
            gl.find_progress(&pr, "me").unwrap(),
            Some((29, "reviewing".into()))
        );
        let id = gl.progress_comment(&pr, None, "reviewing").unwrap();
        assert_eq!(
            gl.progress_comment(&pr, id, "done\r/close").unwrap(),
            Some(29)
        );
        let seen = f.seen.lock().unwrap();
        assert!(seen.last().unwrap().body.contains("&#47;close"));
    }

    #[test]
    fn renamed_files_context_and_failed_positions_keep_the_findings() {
        let files = json!([
            {"new_path":"a.rs","old_path":"b.rs","diff":"@@ -2,3 +5,3 @@\n-x\n+y\n z\n end\n@@ -10 +18 @@\n+extra\n"},
            {"new_path":"gone","deleted_file":true, "diff":"@@ -1 +0,0 @@\n-x\n"}
        ]);
        let (gl, f, pr) = server(vec![
            ("GET /diffs", 200, files),
            ("GET ", 200, detail()),
            ("GET /notes", 200, json!([])),
            ("POST /discussions", 201, json!({"notes":[{"id":52}]})),
            (
                "POST /discussions",
                422,
                json!({"message":"invalid position"}),
            ),
            ("POST /notes", 201, json!({"id":53})),
        ]);
        let lines = gl.diff_lines(&pr).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines["a.rs"], [5, 6, 7, 18].into_iter().collect());
        let review = json!({"commit_id":"cafe","event":"COMMENT","body":"Summary\r\n/approve","comments":[
            {"path":"a.rs","line":5,"body":"new\n /merge"},
            {"path":"a.rs","line":6,"body":"context"},
            {"path":"lost.rs","line":11,"body":"missing"}
        ]});
        assert_eq!(
            gl.post_review(&pr, &review).unwrap(),
            (format!("{}#note_53", pr.url), 53)
        );
        let seen = f.seen.lock().unwrap();
        let posts: Vec<Value> = seen
            .iter()
            .filter(|r| r.method == "POST")
            .map(|r| serde_json::from_str(&r.body).unwrap())
            .collect();
        assert_eq!(posts.len(), 3);
        assert_eq!(
            posts[0]["position"],
            json!({"head_sha":"cafe","base_sha":"feed","start_sha":"beef",
            "new_path":"a.rs","old_path":"b.rs","position_type":"text","new_line":5})
        );
        assert!(s(&posts[0], "body").contains("&#47;merge"));
        assert_eq!(posts[1]["position"]["old_line"], 3);
        let body = s(&posts[2], "body");
        for part in ["&#47;approve", "a.rs:6", "context", "lost.rs:11", "missing"] {
            assert!(body.contains(part), "{body}");
        }
    }

    #[test]
    fn retries_reuse_notes_only_for_the_same_user_and_commit() {
        let review = json!({"commit_id":"cafe","event":"COMMENT","body":"Review"});
        let (gl, f, pr) = server(vec![
            (
                "GET /notes",
                200,
                json!([
                {"id":3,"author":{"username":"me"},"body":"Review\n\n<!-- Nod 0000 -->"},
                {"id":4,"author":{"username":"other"},"body":"Review\n\n<!-- Nod cafe -->"}]),
            ),
            ("POST /notes", 201, json!({"id":5})),
            (
                "GET /notes",
                200,
                json!([{"id":5,"author":{"username":"me"},"body":"Review\n\n<!-- Nod cafe -->"}]),
            ),
        ]);
        for _ in 0..2 {
            assert_eq!(gl.post_review(&pr, &review).unwrap().1, 5);
        }
        assert_eq!(
            f.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .count(),
            1
        );
    }

    #[test]
    fn lost_summary_requires_one_exact_receipt_from_this_account() {
        use crate::forge::parts::{Progress, Writer};
        let body = "Summary\n\n<!-- Nod cafe -->\n<!-- nod-review v1 id=run42 part=summary -->";
        let note = |login: &str, text: &str, id: u64| json!({"id":id,"author":{"username":login},"body":text});
        let (gl, server, pr) = server(vec![
            ("GET /notes", 200, json!([])),
            ("POST /notes", 503, json!({"message":"gateway HTTP 400"})),
            (
                "GET /notes",
                200,
                json!([
                    note("other", body, 1),
                    note("me", &body.replace("cafe", "old"), 2)
                ]),
            ),
            (
                "GET /notes",
                200,
                json!([note("me", body, 3), note("me", body, 4)]),
            ),
            (
                "GET /notes",
                200,
                json!([note("me", &body.replace('\n', "\r\n"), 5)]),
            ),
        ]);
        let review = json!({"commit_id":"cafe","event":"COMMENT","body":"Summary"});
        let mut progress = Progress::new(&pr, &review);
        let mut deliver = || {
            gl.post_parts(
                &pr,
                &review,
                &mut Writer {
                    id: "run42",
                    progress: progress.clone(),
                    check: &|_| Ok(()),
                    save: &mut |p| {
                        progress = p.clone();
                        Ok(())
                    },
                },
            )
        };
        assert!(deliver().is_err());
        assert!(deliver().is_err());
        assert!(deliver().is_err());
        assert_eq!(deliver().unwrap().1, 5);
        assert_eq!(
            server
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .count(),
            1
        );
    }

    #[test]
    fn approve_pins_the_reviewed_sha_and_only_its_own_vote_can_be_withdrawn() {
        let ours = vote("2026-01-10T12:00:00.000Z");
        let manual = vote("2026-01-10T12:01:00.000Z");
        let (gl, f, pr) = server(vec![
            ("GET ", 200, detail()),
            ("GET /approvals", 200, json!({"approved_by":[]})),
            ("POST /approve", 201, ours.clone()),
            ("GET /notes", 200, json!([])),
            ("POST /notes", 201, json!({"id":55})),
            ("GET /approvals", 200, ours.clone()),
            ("GET /approvals", 200, ours),
            ("POST /unapprove", 201, json!({})),
            ("GET /approvals", 200, manual),
        ]);
        let review = json!({"commit_id":"cafe","event":"APPROVE","body":"OK"});
        let (url, id) = gl.post_review(&pr, &review).unwrap();
        assert!(gl.owns_approval(id));
        assert!(url.ends_with("#note_55"));
        assert_eq!(gl.list_reviews(&pr).unwrap(), [(id, "APPROVED".into())]);
        gl.dismiss_review(&pr, id, "updated").unwrap();
        assert!(gl.dismiss_review(&pr, id, "updated").is_err());
        assert!(!gl.owns_approval(gl.post_review(&pr, &review).unwrap().1));
        let seen = f.seen.lock().unwrap();
        let votes: Vec<_> = seen
            .iter()
            .filter(|r| r.path.ends_with("/approve"))
            .collect();
        assert_eq!(votes.len(), 1);
        assert_eq!(votes[0].body, r#"{"sha":"cafe"}"#);
        assert_eq!(
            seen.iter()
                .filter(|r| r.path.ends_with("/unapprove"))
                .count(),
            1
        );
    }

    #[test]
    fn changing_the_target_after_commenting_prevents_approval() {
        let mut retargeted = detail();
        retargeted["target_branch"] = json!("release");
        let (gl, f, pr) = server(vec![
            ("GET ", 200, retargeted),
            ("GET /notes", 200, json!([])),
            ("GET /approvals", 200, json!({"approved_by":[]})),
        ]);
        let err = gl
            .post_review(
                &pr,
                &json!({"commit_id":"cafe","event":"APPROVE","body":"OK"}),
            )
            .unwrap_err();
        assert!(err.to_string().contains("changed before approval"));
        assert!(f.seen.lock().unwrap().iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn no_retry_without_sha_or_unapprove_without_an_identifiable_receipt() {
        let (gl, f, pr) = server(vec![
            ("GET ", 200, detail()),
            ("GET /notes", 200, json!([])),
            ("GET /approvals", 200, json!({"approved_by":[]})),
            (
                "POST /approve",
                409,
                json!({"message":"SHA does not match"}),
            ),
            ("GET /approvals", 200, json!({"user_has_approved":true})),
        ]);
        for sha in ["wrong", "cafe"] {
            assert!(gl
                .post_review(&pr, &json!({"commit_id":sha,"event":"APPROVE","body":"OK"}))
                .is_err());
        }
        assert!(gl.list_reviews(&pr).is_err());
        assert!(gl.dismiss_review(&pr, 0, "updated").is_err());
        assert_eq!(
            f.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .count(),
            1
        );
    }

    #[test]
    fn discussion_includes_position_and_pages_errors_on_cap() {
        let notes = json!([
            {"author": {"username": "bob"}, "position": {"new_path": "src/lib.rs", "new_line": 12}, "body": "fix this"}
        ]);
        let (gl, _, pr) = server(vec![("GET /notes", 200, notes)]);
        assert_eq!(
            gl.discussion(&pr).unwrap(),
            "[inline] bob src/lib.rs:12: fix this"
        );
        let full = Value::Array(vec![json!({"id": 1}); 100]);
        let (gl_cap, _, pr_cap) = server(vec![("GET /notes", 200, full)]);
        let err = gl_cap
            .pages(&format!("{}/notes", path(&pr_cap)))
            .unwrap_err()
            .to_string();
        assert!(err.contains("20 pages"), "{err}");
    }
}
