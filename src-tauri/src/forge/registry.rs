//! The built-in code hosts, each described once by an `ENTRY` in its own file: its kind, the name people know it by,
//! its address when the account leaves it empty, how to make it, its settings form. Adding a built-in code host means
//! its file, its kind in `config::FORGES`, and a line here.
//!
//! `ext:<plugin>` (third-party plugins) is not listed: it is made from the plugin.

use std::sync::Arc;

use super::{gitea, gitee, github, gitlab, Forge};
use crate::config::{Config, ForgeAccount};
use crate::plugins::form::{Plugin, L};

/// One built-in code host.
pub struct Builtin {
    /// Its kind in `[[forges]]`.
    pub id: &'static str,
    /// The name people know it by (the review prompt, messages).
    pub name: &'static str,
    /// The host an account of this kind is on when its address is empty ("" = there is no public one).
    pub default_host: &'static str,
    /// Made from an account and the settings.
    pub make: fn(&ForgeAccount, &Config) -> Arc<dyn Forge>,
    /// Its entry on the Plugins page.
    pub plugin: fn(&L) -> Plugin,
}

/// In the order the Plugins page shows them.
pub static BUILTIN: [&Builtin; 4] = [&github::ENTRY, &gitlab::ENTRY, &gitee::ENTRY, &gitea::ENTRY];

/// The built-in code host of kind `id`.
pub fn builtin(id: &str) -> Option<&'static Builtin> {
    BUILTIN.iter().copied().find(|b| b.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings accept exactly the built-in kinds: one added to one list and not the other is either refused by
    /// the settings or never made.
    #[test]
    fn the_settings_list_every_builtin_code_host_and_nothing_else() {
        let mut ids: Vec<&str> = BUILTIN.iter().map(|b| b.id).collect();
        let mut settings = crate::config::FORGES.to_vec();
        ids.sort();
        settings.sort();
        assert_eq!(ids, settings);
    }

    #[test]
    fn each_code_host_is_described_under_its_own_kind() {
        for b in BUILTIN {
            let p = (b.plugin)(&L("en"));
            assert_eq!((p.id.as_str(), p.kind.as_str()), (b.id, "forge"));
        }
        assert_eq!(crate::reviewer::platform("gitee"), "Gitee");
        assert_eq!(crate::reviewer::platform("ext:x"), "Git");
        assert_eq!(builtin("github").unwrap().default_host, "github.com");
    }
}
