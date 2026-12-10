//! The built-in review engines, each described once by an `ENTRY` in its own file: everything the rest of Nod needs
//! to know about one (its name, how to make it, which setting holds its model, how to sign it in again, how to list
//! its models, its settings form). Adding a built-in engine means its file, its settings in `config` (with its id in
//! `config::ENGINES`), and a line here.
//!
//! `api` / `api:<id>` (OpenAI-compatible endpoints, any number of them) and `ext:<plugin>` (third-party plugins) are
//! not listed: they are made from their settings.

use anyhow::{anyhow, Result};

use super::{antigravity, api, claude, codex, external, kimi, Engine};
use crate::config::{ApiModel, Config, Review};
use crate::plugins::form::{Plugin, L};

/// One built-in engine.
pub struct Builtin {
    /// Its id in the settings and in review records.
    pub id: &'static str,
    /// The name people know it by (the review's signature, messages).
    pub name: &'static str,
    pub make: fn() -> Box<dyn Engine>,
    /// The setting that holds the model it uses (empty = its own default).
    pub model: fn(&Review) -> &String,
    pub model_mut: fn(&mut Review) -> &mut String,
    /// How to get it working again when it is signed out, in a few words: (Chinese, English).
    pub signin_fix: (&'static str, &'static str),
    /// The models it can use now.
    pub models: fn(&Config) -> Result<Vec<ApiModel>>,
    /// Its entry on the Plugins page.
    pub plugin: fn(&L) -> Plugin,
}

/// In the order the Plugins page shows them. The first is also what records from before engines were named were
/// reviewed by.
pub static BUILTIN: [&Builtin; 4] = [
    &claude::ENTRY,
    &codex::ENTRY,
    &antigravity::ENTRY,
    &kimi::ENTRY,
];

/// The built-in engine `id` ("" = the one records from before engines were named mean).
pub fn builtin(id: &str) -> Option<&'static Builtin> {
    if id.is_empty() {
        return Some(BUILTIN[0]);
    }
    BUILTIN.iter().copied().find(|b| b.id == id)
}

/// The engine called `name`: built-in, `api` / `api:<id>`, or `ext:<plugin>`.
pub fn engine_named(cfg: &Config, name: &str) -> Result<Box<dyn Engine>> {
    if let Some(b) = BUILTIN.iter().find(|b| b.id == name) {
        return Ok((b.make)());
    }
    Ok(match name {
        "api" => Box::new(api::Api),
        n if n.starts_with("api:") => Box::new(api::ApiAt(n.to_string())),
        n if n.starts_with("ext:") => Box::new(external::ExternalEngine::new(cfg, &n[4..])?),
        n => return Err(anyhow!("unknown review engine {n:?}")),
    })
}

/// The model `engine` is set to use in the settings; empty = the engine's own default (or an external plugin's).
pub fn configured_model(cfg: &Config, engine: &str) -> String {
    match BUILTIN.iter().find(|b| b.id == engine) {
        Some(b) => (b.model)(&cfg.review).clone(),
        None => cfg
            .api_for(engine)
            .map(|a| a.model.clone())
            .unwrap_or_default(),
    }
}

/// These settings with `engine` tried first and, when `model` is not empty, using that model.
pub fn with_pick(cfg: &Config, engine: &str, model: &str) -> Config {
    let mut c = with_model(cfg, engine, model);
    c.engine_first = engine.to_string();
    c.model_first = model.to_string();
    c
}

/// These settings with `engine` using `model` (empty = as they are).
pub fn with_model(cfg: &Config, engine: &str, model: &str) -> Config {
    if model.is_empty() {
        return cfg.clone();
    }
    with_exact_model(cfg, engine, model)
}

/// These settings with `engine` using exactly `model`; empty = the engine's own default, not the model it is set to
/// use (a pool row "default" means the engine's default).
pub fn with_exact_model(cfg: &Config, engine: &str, model: &str) -> Config {
    let mut c = cfg.clone();
    if let Some(b) = BUILTIN.iter().find(|b| b.id == engine) {
        *(b.model_mut)(&mut c.review) = model.into();
    } else if engine == "api" {
        c.review.api.model = model.into();
    } else if let Some(a) = engine
        .strip_prefix("api:")
        .and_then(|id| c.review.apis.iter_mut().find(|a| a.id == id))
    {
        a.model = model.into();
    }
    c
}

/// The engine's name as people know it, for the review's signature.
pub fn display_name(id: &str) -> String {
    match builtin(id) {
        Some(b) => b.name.into(),
        None if id == "api" || id.starts_with("api:") => "AI".into(),
        None => id.trim_start_matches("ext:").to_string(),
    }
}

/// How to get an engine that cannot run working again, in a few words.
pub fn signin_fix(lang: &str, engine: &str) -> String {
    let zh = lang != "en";
    let (z, e) = builtin(engine).map(|b| b.signin_fix).unwrap_or(GENERIC_FIX);
    if zh { z } else { e }.to_string()
}

/// For engines without a sign-in of their own to renew.
pub const GENERIC_FIX: (&str, &str) = (
    "到「插件」页检查审查引擎",
    "check the review engine on the Plugins page",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_list_every_builtin_and_nothing_else() {
        let mut ids: Vec<&str> = BUILTIN.iter().map(|b| b.id).collect();
        ids.push("api");
        assert_eq!(ids, crate::config::ENGINES);
    }

    #[test]
    fn a_pick_sets_the_model_of_that_engine_only() {
        let mut c = Config::default();
        for b in BUILTIN {
            let p = with_pick(&c, b.id, "m-1");
            assert_eq!(p.engine_first, b.id);
            assert_eq!(configured_model(&p, b.id), "m-1");
            for other in BUILTIN.iter().filter(|o| o.id != b.id) {
                assert_eq!(
                    configured_model(&p, other.id),
                    configured_model(&c, other.id)
                );
            }
        }
        assert_eq!(
            with_pick(&c, "api", "deepseek-chat").review.api.model,
            "deepseek-chat"
        );
        c.review.apis.push(crate::config::ApiEngine {
            id: "ds".into(),
            ..Default::default()
        });
        assert_eq!(with_pick(&c, "api:ds", "x").review.apis[0].model, "x");
        assert_eq!(
            configured_model(&with_pick(&c, "api:ds", "x"), "api:ds"),
            "x"
        );
        // no model given: only the order changes
        assert_eq!(
            with_pick(&c, "codex", "").review.codex.model,
            c.review.codex.model
        );
    }

    #[test]
    fn a_default_row_runs_the_engines_default_not_its_set_model() {
        let mut c = Config::default();
        c.review.model = "opus".into();
        assert_eq!(
            configured_model(&with_exact_model(&c, "claude", ""), "claude"),
            ""
        );
        assert_eq!(
            configured_model(&with_model(&c, "claude", ""), "claude"),
            "opus"
        );
    }

    #[test]
    fn names_and_fixes() {
        assert_eq!(display_name(""), BUILTIN[0].name);
        assert_eq!(display_name("api:ds"), "AI");
        assert_eq!(display_name("ext:my-engine"), "my-engine");
        for b in BUILTIN {
            assert_eq!(display_name(b.id), b.name);
            assert!(engine_named(&Config::default(), b.id).is_ok());
        }
        assert_eq!(signin_fix("en", "ext:x"), GENERIC_FIX.1);
        assert!(engine_named(&Config::default(), "nope").is_err());
    }
}
