//! A notification channel provided by a third-party plugin (see `plugins::external`).

use anyhow::Result;
use serde_json::{json, Value};

use super::system::SystemNotifier;
use super::Notifier;
use crate::config::Config;
use crate::forge::PrStatus;
use crate::plugins::external::Host;
use crate::record::{Channels, Entry};

pub struct ExternalNotifier {
    host: Host,
    outcome: SystemNotifier,
    slot: String,
    dry_run: bool,
}

impl ExternalNotifier {
    pub fn new(cfg: &Config, name: &str) -> Result<Self> {
        Ok(ExternalNotifier {
            host: crate::plugins::host(cfg, name, "notify")?,
            outcome: SystemNotifier::new(cfg),
            slot: format!("ext_{name}_sig"),
            dry_run: cfg.dry_run,
        })
    }

    fn send(&self, kind: &str, key: &str, title: &str, text: &str, url: &str) -> Result<()> {
        if self.dry_run {
            crate::info!("[dry-run] plugin {}: {title}", self.host.manifest.name);
            return Ok(());
        }
        self.host.call(
            "notify.send",
            json!({"kind": kind, "key": key, "title": title, "text": text, "url": url}),
        )?;
        Ok(())
    }
}

impl Notifier for ExternalNotifier {
    fn update(
        &self,
        key: &str,
        e: &Entry,
        _st: Option<&PrStatus>,
        channels: &mut Channels,
    ) -> anyhow::Result<bool> {
        let Some((sig, title, text, url)) = self.outcome.message(key, e) else {
            return Ok(true);
        };
        if channels.get(&self.slot).and_then(Value::as_str) == Some(sig.as_str()) {
            return Ok(true);
        }
        let kind = sig.split(':').next().unwrap_or("");
        self.send(kind, key, &title, &text, &url)?;
        channels.insert(self.slot.clone(), Value::String(sig));
        Ok(true)
    }

    fn alert(&self, text: &str) -> anyhow::Result<()> {
        self.send("alert", "", "nod", text, "")
    }

    fn test(&self) -> anyhow::Result<String> {
        let r = self.host.call("notify.test", json!({}))?;
        Ok(r.as_str().unwrap_or("sent").to_string())
    }
}
