//! A code host provided by a third-party plugin (see `plugins::external`).

use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};

use super::{parts::Writer, DiffLines, Forge, Pr, PrStatus, Remote, ReviewReceipt};
use crate::config::ForgeAccount;
use crate::plugins::external::{self, Host};

/// A pull request as plugins receive it.
pub fn pr_json(pr: &Pr) -> Value {
    json!({"repo": pr.repo, "number": pr.number, "title": pr.title, "author": pr.author, "url": pr.url,
           "head": pr.head, "base": pr.base, "draft": pr.draft, "state": pr.state, "body": pr.body})
}

pub struct ExternalForge {
    host: Host,
    endpoint: String,
}

impl ExternalForge {
    pub fn new(acc: &ForgeAccount) -> Result<Self> {
        let name = acc.kind.trim_start_matches("ext:");
        let m = external::find(name)?;
        let mut settings = serde_json::to_value(&acc.settings).unwrap_or(json!({}));
        settings["url"] = json!(acc.url);
        settings["token"] = json!(crate::forge::account_token(acc));
        Ok(Self::from_host(Host::new(m, settings, "en"), &acc.url))
    }

    fn from_host(host: Host, url: &str) -> Self {
        let endpoint =
            json!(["external", host.manifest.name, url.trim_end_matches('/')]).to_string();
        Self { host, endpoint }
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
    fn review_endpoint(&self) -> Option<&str> {
        Some(&self.endpoint)
    }
    fn supports_review_marker(&self) -> bool {
        self.host.manifest.capabilities.lookup_receipt
    }
    fn multipart(&self) -> bool {
        self.host.manifest.capabilities.review_parts
    }
    fn lookup_review(&self, pr: &Pr, me: &str, marker: &str) -> Result<Option<ReviewReceipt>> {
        if !self.supports_review_marker() {
            return Ok(None);
        }
        let rows: Vec<Value> = self.call(
            "forge.lookupReceipt",
            json!({"pr":pr_json(pr),"login":me,"marker":marker}),
        )?;
        let mut found = None;
        for row in rows {
            if row["repo"] == pr.repo && row["number"] == pr.number {
                ReviewReceipt::match_page(&mut found, &[row], pr, me, marker)?;
            }
        }
        Ok(found)
    }
    fn owns_approval(&self, id: u64) -> bool {
        id != 0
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
    fn post_parts(
        &self,
        pr: &Pr,
        review: &Value,
        writer: &mut Writer<'_>,
    ) -> Result<(String, u64)> {
        ensure!(
            self.multipart() && review["commit_id"] == pr.head && !pr.head.is_empty(),
            "invalid split review"
        );
        let me = self.current_user()?;
        let remote: Value = self.call(
            "forge.lookupParts",
            json!({"pr":pr_json(pr),"login":me,"delivery_id":writer.id}),
        )?;
        ensure!(
            !me.is_empty()
                && remote["login"] == me
                && remote["repo"] == pr.repo
                && remote["number"] == pr.number
                && remote["commit_id"] == pr.head,
            "plugin returned a different review target"
        );
        let notes = remote["notes"].as_array().context("missing plugin notes")?;
        let lookup = |text: &str, location: Option<(&str, u64)>| {
            let mut found = None;
            for note in notes {
                if note["body"] != text
                    || note["user"]["login"] != me
                    || note["commit_id"] != pr.head
                {
                    continue;
                }
                let matches = match location {
                    Some((file, line)) => note["path"] == file && note["line"] == line,
                    None => note["path"].is_null(),
                };
                if matches {
                    ensure!(found.is_none(), "ambiguous plugin note");
                    found = Some(part_receipt(note)?);
                }
            }
            Ok(found)
        };
        let delivery_id = writer.id;
        let submit = |part: Value| {
            let r: Value = self.call(
                "forge.postPart",
                json!({"pr":pr_json(pr),"delivery_id":delivery_id,"part":part}),
            )?;
            part_receipt(&r)
        };
        let vote = if review["event"] == "APPROVE" {
            let value = remote
                .get("approval_id")
                .context("missing plugin approval state")?;
            let live = if value.is_null() {
                None
            } else {
                Some(
                    value
                        .as_u64()
                        .filter(|v| *v > 0)
                        .context("invalid plugin approval ID")?,
                )
            };
            Some(writer.vote(live, || {
                submit(json!({"kind":"approval"})).map(|(_, id)| id)
            })?)
        } else {
            None
        };
        for (i, c) in review["comments"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let file = c["path"].as_str().context("missing inline path")?;
            let line = c["line"].as_u64().context("missing inline line")?;
            let text = c["body"].as_str().context("missing inline comment")?;
            writer.note(Some(i),text,true,|marked|lookup(marked,Some((file,line))),
                |marked|submit(json!({"kind":"inline","index":i,"path":file,"line":line,"side":"RIGHT","body":marked})))?;
        }
        let (url, id) = writer
            .note(
                None,
                review["body"].as_str().context("missing summary")?,
                true,
                |marked| lookup(marked, None),
                |marked| submit(json!({"kind":"summary","body":marked})),
            )?
            .context("missing plugin summary")?;
        Ok((url, vote.unwrap_or(id)))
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

fn part_receipt(v: &Value) -> Result<(String, u64)> {
    let id = v["id"]
        .as_u64()
        .filter(|v| *v > 0)
        .context("missing plugin part ID")?;
    let url = v["url"]
        .as_str()
        .filter(|url| !url.is_empty())
        .context("missing plugin part URL")?;
    Ok((url.into(), id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::parts::Progress;

    const SCRIPT: &str = r#"
import json,sys
sent=[]
for line in sys.stdin:
    msg=json.loads(line)
    method=msg['method']
    if method=='shutdown': break
    p=msg['params']
    if method=='initialize': result={}
    elif method=='forge.currentUser': result='me'
    elif method=='forge.postReview':
        assert p['review']['body']=='legacy'
        result=dict(id=1,url='https://example.test/1')
    elif method=='forge.lookupReceipt':
        row=dict(repo='o/r',number=1,commit_id='sha',user=dict(login='me'),body='ok\n'+p['marker'],
                 id=2,state='APPROVED',html_url='https://example.test/2')
        result=[dict(row,repo='wrong/repo'),dict(row,number=2),dict(row,user=dict(login='someone')),row]
    elif method=='forge.lookupParts':
        result=dict(repo='o/r',number=1,commit_id='sha',login=p['login'],approval_id=1 if sent else None,notes=[])
    elif method=='forge.postPart':
        part=p['part']
        kind=part['kind']
        assert p['delivery_id']=='run' and kind not in sent
        if kind!='approval': assert 'id=run part=' in part['body']
        sent.append(kind)
        result=dict(id=len(sent),url='https://example.test/'+str(len(sent)))
    else: raise Exception(method)
    print(json.dumps(dict(jsonrpc='2.0',id=msg['id'],result=result)),flush=True)
"#;

    #[test]
    fn receipt_methods_are_opt_in_and_preserve_legacy_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let Some(mut m) = crate::plugins::script_plugin(dir.path(), SCRIPT) else {
            return;
        };
        m.kind = "forge".into();
        m.timeout_s = 20;
        let pr = pr_from(json!({"repo":"o/r","number":1,"head":"sha","author":"alice"})).unwrap();
        let plugin =
            |m| ExternalForge::from_host(Host::new(m, json!({}), "en"), "https://example.test");
        let old = plugin(m.clone());
        assert!(old.review_endpoint().is_some());
        assert!(!old.supports_review_marker() && !old.multipart());
        assert!(old.lookup_review(&pr, "me", "marker").unwrap().is_none());
        assert_eq!(
            old.post_review(&pr, &json!({"body":"legacy"})).unwrap().1,
            1
        );

        m.capabilities.lookup_receipt = true;
        let atomic = plugin(m.clone());
        let receipt = atomic.lookup_review(&pr, "me", "marker").unwrap().unwrap();
        assert_eq!((receipt.id, receipt.event.as_str()), (2, "APPROVE"));
        assert!(atomic
            .lookup_review(&pr, "other", "marker")
            .unwrap()
            .is_none());

        m.capabilities.review_parts = true;
        let split = plugin(m);
        let review = json!({"event":"APPROVE","commit_id":"sha","body":"ok",
            "comments":[{"path":"a","line":1,"body":"nit"}]});
        let mut progress = Progress::new(&pr, &review);
        let mut deliver = |halt: bool| {
            split.post_parts(
                &pr,
                &review,
                &mut Writer {
                    id: "run",
                    progress: progress.clone(),
                    save: &mut |p| {
                        progress = p.clone();
                        Ok(())
                    },
                    check: &|w| {
                        ensure!(!halt || w != crate::forge::parts::Write::Summary, "paused");
                        Ok(())
                    },
                },
            )
        };
        assert!(deliver(true).is_err());
        assert_eq!(
            deliver(false).unwrap(),
            ("https://example.test/3".into(), 1)
        );
        assert!(progress.summary_confirmed());
    }
}
