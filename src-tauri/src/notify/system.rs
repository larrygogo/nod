//! System notifications. The worker process cannot show them itself (the desktop app owns the notification
//! identity), so it writes one JSON line per notification to stdout and the app shows it.
//!
//! Only outcomes are announced: a review posted (or failed), a direct approval, and whole-round failures. The
//! intermediate stages (queued, reviewing) are visible in the window and tray instead.

use std::io::Write;
use std::sync::Mutex;

use anyhow::Result;
use serde_json::{json, Value};

use super::registry::Builtin;
use super::Notifier;
use crate::config::Config;
use crate::forge::PrStatus;
use crate::i18n::t;
use crate::plugins::form::{p, Plugin, L};
use crate::record::{Channels, Entry};

const SIG: &str = "system_sig";

pub struct SystemNotifier {
    lang: String,
    dry_run: bool,
    out: Mutex<()>,
}

impl SystemNotifier {
    pub fn new(cfg: &Config) -> Self {
        SystemNotifier {
            lang: cfg.language.clone(),
            dry_run: cfg.dry_run,
            out: Mutex::new(()),
        }
    }

    fn emit(&self, title: &str, body: &str, url: &str) -> Result<()> {
        let line = json!({"type": "notify", "title": title, "body": body, "url": url}).to_string();
        let _g = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = std::io::stdout().lock();
        writeln!(o, "{line}")?;
        o.flush()?;
        Ok(())
    }

    /// What to announce for this entry right now, if anything: (signature, title, body, url).
    pub fn message(&self, key: &str, e: &Entry) -> Option<(String, String, String, String)> {
        let l = &self.lang;
        let (kind, title) = match (e.status.as_str(), e.event.as_deref()) {
            ("direct_approved", _) => ("direct", t(l, "sys.direct")),
            (_, Some("APPROVE")) => ("approve", t(l, "sys.approved")),
            // not this commit, but an earlier approval still counts: the window says "Approved" too
            (_, Some(_)) if e.earlier_approval_counts() => ("approve", t(l, "sys.approved")),
            (_, Some(_)) => ("comment", t(l, "sys.commented")),
            ("failed", _) => ("failed", t(l, "sys.failed")),
            // once per commit: the engine is out of quota and Nod waits for it
            ("retry", _) if e.waits > 0 => ("wait", t(l, "sys.waiting")),
            _ => return None,
        };
        let sig = format!("{kind}:{}", e.sha);
        let body = match (&e.verdict, e.error.as_deref()) {
            (_, Some(err)) if kind == "failed" => crate::util::truncate(err, 160),
            _ if kind == "wait" => e.note.as_ref().map(|n| n.text.clone()).unwrap_or_default(),
            // not approved: why, which says whether it needs you, rather than the summary
            _ if kind == "comment" && !e.reasons.is_empty() => e
                .reasons
                .iter()
                .map(|r| crate::i18n::reason_text(l, r))
                .collect::<Vec<_>>()
                .join(if l == "en" { "; " } else { "；" }),
            (Some(v), _) => crate::util::truncate(&v.summary, 160),
            _ => String::new(),
        };
        let url = e.review_url.clone().unwrap_or_else(|| e.url.clone());
        Some((
            sig,
            format!("{title} · {key}"),
            format!("{}\n{body}", e.title).trim().to_string(),
            url,
        ))
    }
}

impl Notifier for SystemNotifier {
    fn update(
        &self,
        key: &str,
        e: &Entry,
        _st: Option<&PrStatus>,
        channels: &mut Channels,
    ) -> Result<bool> {
        let Some((sig, title, body, url)) = self.message(key, e) else {
            return Ok(true);
        };
        if channels.get(SIG).and_then(Value::as_str) == Some(sig.as_str()) {
            return Ok(true);
        }
        if self.dry_run {
            crate::info!("[dry-run] system notification {key}: {title}");
        } else {
            self.emit(&title, &body, &url)?;
        }
        channels.insert(SIG.into(), Value::String(sig));
        Ok(true)
    }

    fn alert(&self, text: &str) -> Result<()> {
        if self.dry_run {
            crate::info!(
                "[dry-run] system alert: {}",
                crate::util::truncate(text, 200)
            );
            return Ok(());
        }
        self.emit(&t(&self.lang, "card.alert_title"), text, "")
    }

    fn test(&self) -> Result<String> {
        self.emit(
            &t(&self.lang, "card.test_title"),
            &t(&self.lang, "sys.test_body"),
            "",
        )?;
        Ok("sent".into())
    }
}

// ------------------------------------------------------------ registry

/// The system channel, for the registry.
pub static ENTRY: Builtin = Builtin {
    id: "system",
    make: |cfg, _me| std::sync::Arc::new(SystemNotifier::new(cfg)),
    plugin,
};

/// Its entry on the Plugins page.
fn plugin(l: &L) -> Plugin {
    p("system", "notify", l.t("系统通知", "Desktop notifications").as_str(),
      l.t("审查完成或出错时弹系统通知，点击打开 PR。", "A desktop notification when a review is posted or something fails; click it to open the PR."),
      "bell", vec![], vec![], "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announces_outcomes_once() {
        let n = SystemNotifier::new(&Config {
            language: "en".into(),
            dry_run: true,
            ..Default::default()
        });
        let mut e = Entry {
            status: "reviewing".into(),
            sha: "abc".into(),
            title: "Fix".into(),
            url: "https://github.com/a/b/pull/1".into(),
            ..Default::default()
        };
        assert!(n.message("a/b#1", &e).is_none());
        e.status = "posted".into();
        e.event = Some("APPROVE".into());
        let (sig, title, _, url) = n.message("a/b#1", &e).unwrap();
        assert_eq!(sig, "approve:abc");
        assert!(title.starts_with("Approved"));
        assert_eq!(url, "https://github.com/a/b/pull/1");
        let mut ch = crate::record::Channels::new();
        n.update("a/b#1", &e, None, &mut ch).unwrap();
        assert_eq!(ch[SIG], "approve:abc");
        // not approved: says so, with the reasons instead of the summary
        let mut c = e.clone();
        c.event = Some("COMMENT".into());
        c.reasons = vec!["high".into(), "ci_failed".into()];
        let (_, title, body, _) = n.message("a/b#1", &c).unwrap();
        assert!(title.starts_with("Not approved"), "{title}");
        assert_eq!(body, "Fix\nhigh-severity issue found; CI failed");
        // an earlier approval still counts on the code host: "Approved", as the window says
        c.approve_ids = vec![1];
        assert!(n.message("a/b#1", &c).unwrap().1.starts_with("Approved"));
        // unless the code host says yours was dismissed, whoever else approved the PR
        c.last_pr_status = Some(PrStatus {
            decision: "APPROVED".into(),
            mine_approved: Some(false),
            ..Default::default()
        });
        assert!(n
            .message("a/b#1", &c)
            .unwrap()
            .1
            .starts_with("Not approved"));
        // a new commit announces again
        e.sha = "def".into();
        assert_eq!(n.message("a/b#1", &e).unwrap().0, "approve:def");
    }
}
