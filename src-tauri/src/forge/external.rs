//! A code host provided by a third-party plugin (see `plugins::external`).

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::{DiffLines, Forge, Pr, PrStatus, Remote};
use crate::config::ForgeAccount;
use crate::plugins::external::{self, Host};

/// A pull request as plugins receive it.
pub fn pr_json(pr: &Pr) -> Value {
    json!({"repo": pr.repo, "number": pr.number, "title": pr.title, "author": pr.author, "url": pr.url,
           "head": pr.head, "base": pr.base, "draft": pr.draft, "state": pr.state, "body": pr.body})
}

pub struct ExternalForge {
    host: Host,
}

impl ExternalForge {
    pub fn new(acc: &ForgeAccount) -> Result<Self> {
        let name = acc.kind.trim_start_matches("ext:");
        let m = external::find(name)?;
        let mut settings = serde_json::to_value(&acc.settings).unwrap_or(json!({}));
        settings["url"] = json!(acc.url);
        settings["token"] = json!(acc.token());
        Ok(ExternalForge {
            host: Host::new(m, settings, "en"),
        })
    }

    fn call<T: serde::de::DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        let v = self.host.call(method, params)?;
        serde_json::from_value(v).map_err(|e| {
            anyhow!(
                "plugin {}: bad answer to {method}: {e}",
                self.host.manifest.name
            )
        })
    }
}

fn pr_from(v: Value) -> Result<Pr> {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Ok(Pr {
        run_key: None,
        repo: s("repo"),
        number: v["number"]
            .as_u64()
            .ok_or_else(|| anyhow!("pull request without a number"))?,
        title: s("title"),
        author: s("author"),
        url: s("url"),
        head: s("head"),
        base: s("base"),
        base_sha: s("base_sha"),
        draft: v["draft"].as_bool().unwrap_or(false),
        state: s("state"),
        body: s("body"),
    })
}

impl Forge for ExternalForge {
    fn current_user(&self) -> Result<String> {
        self.call("forge.currentUser", json!({}))
    }
    fn fetch_pr(&self, repo: &str, number: u64) -> Result<Pr> {
        pr_from(
            self.host
                .call("forge.fetchPr", json!({"repo": repo, "number": number}))?,
        )
    }
    fn requested_prs(&self, teams: bool) -> Result<Vec<(String, u64)>> {
        self.call("forge.requestedPrs", json!({"teams": teams}))
    }
    fn ci_state(&self, pr: &Pr) -> Result<String> {
        self.call("forge.ciState", json!({"pr": pr_json(pr)}))
    }
    fn pr_status(&self, repo: &str, number: u64) -> Result<PrStatus> {
        self.call("forge.prStatus", json!({"repo": repo, "number": number}))
    }
    fn discussion(&self, pr: &Pr) -> Result<String> {
        self.call("forge.discussion", json!({"pr": pr_json(pr)}))
    }
    fn diff_lines(&self, pr: &Pr) -> Result<DiffLines> {
        self.call("forge.diffLines", json!({"pr": pr_json(pr)}))
    }
    fn post_review(&self, pr: &Pr, review: &Value) -> Result<(String, u64)> {
        let r: Value = self.call(
            "forge.postReview",
            json!({"pr": pr_json(pr), "review": review}),
        )?;
        Ok((
            r["url"].as_str().unwrap_or_default().to_string(),
            r["id"]
                .as_u64()
                .ok_or_else(|| anyhow!("postReview returned no id"))?,
        ))
    }
    fn list_reviews(&self, pr: &Pr) -> Result<Vec<(u64, String)>> {
        self.call("forge.listReviews", json!({"pr": pr_json(pr)}))
    }
    fn dismiss_review(&self, pr: &Pr, id: u64, message: &str) -> Result<()> {
        self.host.call(
            "forge.dismissReview",
            json!({"pr": pr_json(pr), "id": id, "message": message}),
        )?;
        Ok(())
    }
    fn remote(&self, repo: &str) -> Result<Remote> {
        let r: Value = self.call("forge.remote", json!({"repo": repo}))?;
        Ok(Remote::Git {
            url: r["url"]
                .as_str()
                .ok_or_else(|| anyhow!("remote without url"))?
                .to_string(),
            header: r["header"].as_str().map(str::to_string),
        })
    }
    fn head_ref(&self, number: u64) -> String {
        self.call("forge.headRef", json!({"number": number}))
            .unwrap_or_else(|_| format!("refs/pull/{number}/head"))
    }
}
