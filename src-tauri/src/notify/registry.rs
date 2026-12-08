//! The built-in notification channels, each described once by an `ENTRY` (or, for the group robots that share a
//! file, a named static) next to its code: its id, how to make it, its settings form. Adding a built-in channel means
//! its file, its settings in `config` (with its id in `config::CHANNELS`), and a line here.
//!
//! `ext:<plugin>` (third-party plugins) and `none` are not listed: they are made apart.

use std::sync::Arc;

use super::{feishu, robot, system, webhook, Notifier};
use crate::config::Config;
use crate::plugins::form::{Plugin, L};

/// One built-in channel.
pub struct Builtin {
    /// Its id in the settings (`notify.channels`).
    pub id: &'static str,
    /// Made from the settings; `me` is the code-host user Nod reviews as.
    pub make: fn(&Config, &str) -> Arc<dyn Notifier>,
    /// Its entry on the Plugins page.
    pub plugin: fn(&L) -> Plugin,
}

/// In the order the Plugins page shows them.
pub static BUILTIN: [&Builtin; 7] = [
    &system::ENTRY,
    &feishu::ENTRY,
    &robot::FEISHU_BOT,
    &robot::DINGTALK,
    &robot::WECOM,
    &robot::SLACK,
    &webhook::ENTRY,
];

/// The built-in channel `id`.
pub fn builtin(id: &str) -> Option<&'static Builtin> {
    BUILTIN.iter().copied().find(|b| b.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings accept exactly the built-in channels (and "none"): a channel added to one and not the other is
    /// either refused by the settings or never made.
    #[test]
    fn the_settings_list_every_builtin_channel_and_nothing_else() {
        let mut ids: Vec<&str> = BUILTIN.iter().map(|b| b.id).chain(["none"]).collect();
        let mut settings = crate::config::CHANNELS.to_vec();
        ids.sort();
        settings.sort();
        assert_eq!(ids, settings);
    }

    #[test]
    fn each_channel_is_made_and_described_under_its_own_id() {
        let cfg = Config::default();
        for b in BUILTIN {
            let _ = (b.make)(&cfg, "me");
            assert_eq!((b.plugin)(&L("en")).id, b.id);
            assert_eq!((b.plugin)(&L("en")).kind, "notify");
        }
    }
}
