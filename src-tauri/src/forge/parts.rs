//! Platforms where votes and notes are separate HTTP writes. The engine
//! checkpoints each transition before the adapter can start the next write.
use super::{http::HttpStatus, Pr};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub enum Step {
    #[default]
    Ready,
    Sending,
    Confirmed {
        id: u64,
        url: String,
    },
    InSummary,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Progress {
    pub author: String,
    pub digest: String,
    pub vote: Step,
    pub notes: BTreeMap<String, Step>,
}

impl Progress {
    pub fn new(pr: &Pr, body: &Value) -> Self {
        Self {
            author: pr.author.clone(),
            digest: Self::digest(body),
            ..Default::default()
        }
    }

    pub fn digest(body: &Value) -> String {
        format!("{:x}", Sha256::digest(body.to_string().as_bytes()))
    }

    pub fn summary_confirmed(&self) -> bool {
        matches!(self.notes.get("summary"), Some(Step::Confirmed { .. }))
    }

    pub fn vote_id(&self) -> Option<u64> {
        match self.vote {
            Step::Confirmed { id, .. } => Some(id),
            _ => None,
        }
    }
}

type Save<'a> = dyn FnMut(&Progress) -> Result<()> + 'a;

#[derive(Clone, Copy, PartialEq)]
pub enum Write {
    Vote,
    Inline,
    Summary,
}

pub struct Writer<'a> {
    pub id: &'a str,
    pub progress: Progress,
    pub save: &'a mut Save<'a>,
    /// Called immediately before every new HTTP write, including retries.
    pub check: &'a dyn Fn(Write) -> Result<()>,
}

/// A definite refusal can release the individual request for a later retry.
/// A timeout, malformed success or server error leaves it in Sending.
fn refused(err: &anyhow::Error) -> Option<u16> {
    err.downcast_ref::<HttpStatus>()
        .map(|status| status.0)
        .filter(|code| matches!(code, 400 | 401 | 403 | 404 | 409 | 413 | 422 | 429))
}

impl Writer<'_> {
    fn checkpoint(&mut self) -> Result<()> {
        (self.save)(&self.progress)
    }

    pub fn vote(
        &mut self,
        existing: Option<u64>,
        send: impl FnOnce() -> Result<u64>,
    ) -> Result<u64> {
        if let Some(id) = self.progress.vote_id() {
            ensure!(
                existing.is_some_and(|live| id == 0 || live == id),
                "approval changed while completing the review"
            );
            return Ok(id);
        }
        let id = if existing.is_some() {
            // A pre-existing or ambiguous vote could have been given manually.
            // Never claim its timestamp for automatic withdrawal.
            0
        } else {
            ensure!(
                self.progress.vote == Step::Ready,
                "approval request is still unconfirmed"
            );
            (self.check)(Write::Vote)?;
            self.progress.vote = Step::Sending;
            self.checkpoint()?;
            match send() {
                Ok(id) => id,
                Err(err) => {
                    if refused(&err).is_some() {
                        self.progress.vote = Step::Ready;
                        self.checkpoint()?;
                    }
                    return Err(err);
                }
            }
        };
        self.progress.vote = Step::Confirmed {
            id,
            url: String::new(),
        };
        self.checkpoint()?;
        Ok(id)
    }

    /// Inline indices refer to the frozen, hashed review body. They distinguish
    /// multiple findings even when their paths, line numbers and text coincide.
    pub fn note(
        &mut self,
        index: Option<usize>,
        text: &str,
        placeable: bool,
        lookup: impl FnOnce(&str) -> Result<Option<(String, u64)>>,
        send: impl FnOnce(&str) -> Result<(String, u64)>,
    ) -> Result<Option<(String, u64)>> {
        let key = index.map_or_else(|| "summary".to_string(), |i| format!("line-{i}"));
        let step = self.progress.notes.get(&key).cloned().unwrap_or_default();
        match step {
            Step::Confirmed { url, id } => return Ok(Some((url, id))),
            Step::InSummary => return Ok(None),
            _ => {}
        }
        let body = if self.id.is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n<!-- nod-review v1 id={} part={key} -->", self.id)
        };
        let receipt = if let Some(receipt) = lookup(&body)? {
            Some(receipt)
        } else {
            ensure!(
                step == Step::Ready,
                "review note {key} is still unconfirmed"
            );
            if placeable {
                (self.check)(if index.is_some() {
                    Write::Inline
                } else {
                    Write::Summary
                })?;
                self.progress.notes.insert(key.clone(), Step::Sending);
                self.checkpoint()?;
                match send(&body) {
                    Ok(receipt) => Some(receipt),
                    Err(err) if index.is_some() && matches!(refused(&err), Some(400 | 422)) => None,
                    Err(err) => {
                        if refused(&err).is_some() {
                            self.progress.notes.remove(&key);
                            self.checkpoint()?;
                        }
                        return Err(err);
                    }
                }
            } else {
                None
            }
        };
        ensure!(
            !matches!(receipt, Some((_, 0))),
            "missing or ambiguous review note ID"
        );
        let done = match &receipt {
            Some((url, id)) => Step::Confirmed {
                id: *id,
                url: url.clone(),
            },
            None => Step::InSummary,
        };
        self.progress.notes.insert(key, done);
        self.checkpoint()?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_approval_response_never_grants_withdrawal_rights() {
        let mut saved = Progress::default();
        let mut vote = |live, send: fn() -> Result<u64>| {
            Writer {
                id: "run",
                progress: saved.clone(),
                check: &|_| Ok(()),
                save: &mut |p| {
                    saved = p.clone();
                    Ok(())
                },
            }
            .vote(live, send)
        };
        assert!(vote(None, || anyhow::bail!("timeout after HTTP 403 in body")).is_err());
        assert!(vote(None, || panic!("ambiguous vote was repeated")).is_err());
        assert_eq!(
            vote(Some(91), || panic!("existing vote was repeated")).unwrap(),
            0
        );
        assert_eq!(saved.vote_id(), Some(0));
    }

    #[test]
    fn replaced_or_removed_vote_is_never_reissued() {
        let mut writer = Writer {
            id: "run",
            progress: Progress::default(),
            check: &|_| Ok(()),
            save: &mut |_| Ok(()),
        };
        assert_eq!(writer.vote(None, || Ok(91)).unwrap(), 91);
        assert!(writer.vote(Some(92), || panic!()).is_err());
        assert!(writer.vote(None, || panic!()).is_err());
        assert_eq!(writer.vote(Some(91), || panic!()).unwrap(), 91);
    }

    #[test]
    fn failed_checkpoint_prevents_the_http_write() {
        let mut writer = Writer {
            id: "run",
            progress: Progress::default(),
            check: &|_| Ok(()),
            save: &mut |_| anyhow::bail!("disk full"),
        };
        assert!(writer.vote(None, || panic!()).is_err());
        assert!(writer
            .note(None, "text", true, |_| Ok(None), |_| panic!())
            .is_err());
    }
}
