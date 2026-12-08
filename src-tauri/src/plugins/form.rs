//! What the window builds a plugin's settings form from: the plugin, its fields and badges, and small builders for
//! them. Built-in plugins describe themselves with these (see `catalog`).

use serde::Serialize;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, TS)]
pub struct Field {
    /// Config path for engines and channels (`review.codex.model`); a field of the account for code hosts (`url`).
    pub key: String,
    pub label: String,
    /// text | password | number | bool | select
    #[ts(type = "\"text\" | \"password\" | \"number\" | \"bool\" | \"select\"")]
    pub kind: String,
    pub options: Vec<(String, String)>,
    pub placeholder: String,
    pub help: String,
    /// Stored in the system keychain; the window never receives the value.
    pub secret: bool,
    /// Works when left as it is (detected or defaulted): first-run setup folds it away.
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct Badge {
    /// good | warn | info
    #[ts(type = "\"good\" | \"warn\" | \"info\"")]
    pub tone: &'static str,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct Plugin {
    /// `github`, `codex`, `feishu`, `ext:<name>` …
    pub id: String,
    /// forge | engine | notify (`invalid`: a third-party plugin whose plugin.toml cannot be read)
    #[ts(type = "\"forge\" | \"engine\" | \"notify\" | \"invalid\"")]
    pub kind: String,
    pub name: String,
    pub description: String,
    /// Icon name the window knows (brand or generic).
    pub icon: String,
    pub builtin: bool,
    pub fields: Vec<Field>,
    pub badges: Vec<Badge>,
    /// Setup guide.
    pub help_url: String,
    /// Could not be loaded (external plugins).
    pub error: Option<String>,
}

/// The window's language, for texts given in both.
pub struct L<'a>(pub &'a str);
impl L<'_> {
    pub fn t(&self, zh: &str, en: &str) -> String {
        if self.0 == "en" { en } else { zh }.to_string()
    }
    /// A page of Nod's own docs, in this language.
    pub fn doc(&self, name: &str) -> String {
        format!(
            "{DOCS}/{name}{}.md",
            if self.0 != "en" { ".zh-CN" } else { "" }
        )
    }
}

/// Nod's docs on GitHub.
pub const DOCS: &str = "https://github.com/larrygogo/nod/blob/main/docs";

/// A settings field: `key` is its path in the configuration.
pub fn f(key: &str, label: String, kind: &str) -> Field {
    Field {
        key: key.into(),
        label,
        kind: kind.into(),
        options: vec![],
        placeholder: String::new(),
        help: String::new(),
        secret: kind == "password",
        optional: false,
    }
}

impl Field {
    pub fn ph(mut self, p: &str) -> Self {
        self.placeholder = p.into();
        self
    }
    pub fn help(mut self, h: String) -> Self {
        self.help = h;
        self
    }
    pub fn opt(mut self) -> Self {
        self.optional = true;
        self
    }
    pub fn options(mut self, o: &[(&str, &str)]) -> Self {
        self.options = o
            .iter()
            .map(|(v, l)| (v.to_string(), l.to_string()))
            .collect();
        self
    }
}

pub fn b(tone: &'static str, text: String) -> Badge {
    Badge { tone, text }
}

#[allow(clippy::too_many_arguments)]
/// A built-in plugin.
pub fn p(
    id: &str,
    kind: &str,
    name: &str,
    description: String,
    icon: &str,
    fields: Vec<Field>,
    badges: Vec<Badge>,
    help_url: &str,
) -> Plugin {
    Plugin {
        id: id.into(),
        kind: kind.into(),
        name: name.into(),
        description,
        icon: icon.into(),
        builtin: true,
        fields,
        badges,
        help_url: help_url.into(),
        error: None,
    }
}
