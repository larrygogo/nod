//! The models each review engine can use, for the model pickers in the window. Nothing is written into the app:
//!
//! - Kimi Code and Codex list their own (`kimi provider list --json`, `codex debug models`), so what is set up there
//!   (providers, aliases, sign-in) is what shows;
//! - Claude Code and Antigravity have no such command: the public models.dev catalog (Anthropic's and Google's
//!   models) stands in, keeping those that can call tools and are not retired;
//! - an API engine asks its endpoint.
//!
//! The last list per engine is kept in the database, so the picker fills at once and still works offline.

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{ApiModel, Config};
use crate::util::{run_raw, which, RunOpts};

/// The public catalog Claude Code and Antigravity models come from.
const CATALOG: &str = "https://models.dev/api.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize, ts_rs::TS)]
#[ts(rename = "ModelList")]
pub struct Listed {
    pub models: Vec<ApiModel>,
    /// When the list was fetched (seconds since the epoch).
    pub at: f64,
    /// Why the last refresh failed, when it did (the list is then the one before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn cache_key(engine: &str) -> String {
    format!("models.{engine}")
}

fn is_api_engine(engine: &str) -> bool {
    engine == "api" || engine.starts_with("api:")
}

fn endpoint_hash(protocol: &str, base_url: &str) -> String {
    use sha2::{Digest, Sha256};
    let proto = match protocol.trim().to_ascii_lowercase().as_str() {
        "" => "openai".to_string(),
        p => p.to_string(),
    };
    let mut h = Sha256::new();
    h.update(proto.as_bytes());
    h.update(b"\0");
    h.update(base_url.trim().trim_end_matches('/').as_bytes());
    format!("{:x}", h.finalize())
}

fn endpoint_fingerprint(cfg: &Config, engine: &str) -> Option<String> {
    is_api_engine(engine)
        .then(|| cfg.api_for(engine))
        .flatten()
        .map(|a| endpoint_hash(&a.protocol, &a.base_url))
}

#[derive(Serialize, Deserialize)]
struct CachedListed {
    #[serde(flatten)]
    list: Listed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
}

fn cached_from(c: &rusqlite::Connection, engine: &str, expected: Option<&str>) -> Option<Listed> {
    let raw = crate::db::get(c, &cache_key(engine))?;
    let entry: CachedListed = serde_json::from_str(&raw).ok()?;
    if is_api_engine(engine) && (expected.is_none() || entry.endpoint.as_deref() != expected) {
        return None;
    }
    Some(entry.list)
}

/// The last list fetched for `engine`, if any. For API engines, only returns it when it matches the saved
/// `(protocol, base_url)` endpoint.
pub fn cached(engine: &str) -> Option<Listed> {
    let c = crate::db::open().ok()?;
    let expected = if is_api_engine(engine) {
        let cfg = crate::db::get(&c, "config").and_then(|t| crate::config::parse(&t).ok())?;
        endpoint_fingerprint(&cfg, engine)
    } else {
        None
    };
    cached_from(&c, engine, expected.as_deref())
}

/// Fetch `engine`'s models now and keep them; on failure the last list stays (only when it belongs to the same API
/// endpoint), with the error.
pub fn refresh(cfg: &Config, engine: &str) -> Listed {
    let fp = endpoint_fingerprint(cfg, engine);
    match fetch(cfg, engine) {
        Ok(models) => {
            let l = Listed {
                models,
                at: crate::util::now(),
                error: None,
            };
            let entry = CachedListed {
                list: l.clone(),
                endpoint: fp,
            };
            if let Ok(s) = serde_json::to_string(&entry) {
                let _ = crate::db::set_value(&cache_key(engine), &s);
            }
            l
        }
        Err(e) => {
            let previous = crate::db::open()
                .ok()
                .and_then(|c| cached_from(&c, engine, fp.as_deref()));
            Listed {
                error: Some(format!("{e:#}")),
                ..previous.unwrap_or_default()
            }
        }
    }
}

/// The models `engine` can use now.
pub fn fetch(cfg: &Config, engine: &str) -> Result<Vec<ApiModel>> {
    if let Some(b) = super::registry::builtin(engine) {
        return (b.models)(cfg);
    }
    match engine {
        e if e == "api" || e.starts_with("api:") => {
            let a = cfg.api_for(e).ok_or_else(|| anyhow!("no engine {e}"))?;
            if a.base_url.trim().is_empty() {
                bail!("set the endpoint address first");
            }
            super::api::list_models(a, &cfg.language)
        }
        e => bail!("{e} has no model list"),
    }
}

/// Run an engine's command line and return what it printed.
pub(super) fn run(exe: &str, args: &[&str]) -> Result<String> {
    let path = which(exe).ok_or_else(|| anyhow!("{exe} not found on PATH"))?;
    let path = path.to_string_lossy().to_string();
    let mut argv = vec![path.as_str()];
    argv.extend_from_slice(args);
    let o = run_raw(
        &argv,
        RunOpts {
            timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )?;
    if o.timed_out {
        bail!("{exe} did not answer within 30 seconds");
    }
    if o.status != Some(0) {
        bail!(
            "{exe} exited {:?}: {}",
            o.status,
            crate::util::cli_error(&o.stderr, 300)
        );
    }
    Ok(o.stdout)
}

pub(super) fn get_catalog() -> Result<Value> {
    let r = crate::http_client::agent()
        .get(CATALOG)
        .timeout(Duration::from_secs(20))
        .set("User-Agent", concat!("nod/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| anyhow!("models.dev: {e}"))?;
    Ok(r.into_json()?)
}

/// The first JSON value in a command's output (some print a notice before it).
fn json_in(out: &str) -> Result<Value> {
    let start = out
        .find('{')
        .ok_or_else(|| anyhow!("no JSON in the output"))?;
    Ok(serde_json::Deserializer::from_str(&out[start..])
        .into_iter::<Value>()
        .next()
        .ok_or_else(|| anyhow!("no JSON in the output"))??)
}

/// `kimi provider list --json`: every model alias set up in Kimi Code (the alias is what `--model` takes).
pub(super) fn kimi_list(out: &str) -> Result<Vec<ApiModel>> {
    let v = json_in(out)?;
    let models = v["models"]
        .as_object()
        .ok_or_else(|| anyhow!("Kimi Code listed no models"))?;
    // Kimi's own models (its managed provider) first, then the providers added by hand
    let mut list: Vec<(&String, &Value)> = models.iter().collect();
    list.sort_by_key(|(alias, m)| {
        (
            !m["provider"].as_str().unwrap_or("").starts_with("managed:"),
            alias.to_string(),
        )
    });
    Ok(list
        .into_iter()
        .map(|(alias, m)| ApiModel {
            id: alias.clone(),
            context: m["maxContextSize"].as_u64().unwrap_or(0),
            name: m["displayName"].as_str().unwrap_or_default().to_string(),
        })
        .collect())
}

/// `codex debug models`: the models Codex offers in its picker, in its order.
pub(super) fn codex_list(out: &str) -> Result<Vec<ApiModel>> {
    let v = json_in(out)?;
    let mut list: Vec<&Value> = v["models"]
        .as_array()
        .ok_or_else(|| anyhow!("Codex listed no models"))?
        .iter()
        .filter(|m| m["visibility"] != "hide")
        .collect();
    list.sort_by_key(|m| m["priority"].as_i64().unwrap_or(i64::MAX));
    Ok(list
        .into_iter()
        .filter_map(|m| {
            Some(ApiModel {
                id: m["slug"].as_str()?.to_string(),
                context: m["context_window"].as_u64().unwrap_or(0),
                name: m["display_name"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect())
}

/// One provider's models in the models.dev catalog that can review: they call tools, answer in text and are not
/// retired. Newest first.
pub(super) fn provider_catalog(v: &Value, provider: &str) -> Result<Vec<ApiModel>> {
    let models = v[provider]["models"]
        .as_object()
        .ok_or_else(|| anyhow!("models.dev lists no {provider} models"))?;
    let mut list: Vec<(&str, ApiModel)> = models
        .iter()
        .filter(|(_, m)| {
            m["tool_call"] == true
                && m["status"] != "deprecated"
                && m["modalities"]["output"]
                    .as_array()
                    .is_none_or(|o| o.iter().any(|x| x == "text"))
        })
        .map(|(id, m)| {
            (
                m["release_date"].as_str().unwrap_or(""),
                ApiModel {
                    id: id.clone(),
                    context: m["limit"]["context"].as_u64().unwrap_or(0),
                    name: m["name"].as_str().unwrap_or_default().to_string(),
                },
            )
        })
        .collect();
    list.sort_by(|a, b| b.0.cmp(a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    Ok(list.into_iter().map(|(_, m)| m).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kimi_aliases_are_the_ids() {
        let out = r#"note: something first
{"providers": {"p": {"apiKey": "SECRET"}}, "models": {
  "kimi-code/k3": {"provider": "managed:kimi-code", "model": "k3", "maxContextSize": 1048576, "displayName": "K3"},
  "relay/claude-opus-5-5": {"provider": "r", "model": "claude-opus-5-5"}}}"#;
        let m = kimi_list(out).unwrap();
        assert_eq!(m.len(), 2);
        let k3 = &m[0];
        assert_eq!(k3.id, "kimi-code/k3", "Kimi's own models first");
        assert_eq!((k3.context, k3.name.as_str()), (1048576, "K3"));
        assert!(!format!("{m:?}").contains("SECRET"), "keys never leave");
    }

    #[test]
    fn codex_keeps_its_picker_in_order() {
        let out = json!({"models": [
            {"slug": "b", "display_name": "B", "visibility": "list", "priority": 2, "context_window": 1},
            {"slug": "hidden", "visibility": "hide", "priority": 0},
            {"slug": "a", "display_name": "A", "visibility": "list", "priority": 1, "context_window": 2},
        ]})
        .to_string();
        let ids: Vec<String> = codex_list(&out)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn the_catalog_keeps_models_that_can_review() {
        let v = json!({"anthropic": {"models": {
            "old": {"name": "Old", "tool_call": true, "release_date": "2025-01-01", "limit": {"context": 200000}},
            "new": {"name": "New", "tool_call": true, "release_date": "2026-11-01", "limit": {"context": 1000000},
                    "modalities": {"output": ["text"]}},
            "retired": {"tool_call": true, "status": "deprecated", "release_date": "2026-01-01"},
            "no-tools": {"tool_call": false, "release_date": "2026-01-01"},
            "image": {"tool_call": true, "release_date": "2026-02-01", "modalities": {"output": ["image"]}},
        }}});
        let m = provider_catalog(&v, "anthropic").unwrap();
        let ids: Vec<&str> = m.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["new", "old"]);
        assert_eq!(m[0].context, 1000000);
        assert!(provider_catalog(&v, "google").is_err());
    }

    #[test]
    fn cache_is_scoped_to_endpoint_and_ignores_legacy_api_entries() {
        let c = crate::db::open_at(std::path::Path::new(":memory:")).unwrap();
        let fp_v1 = endpoint_hash("openai", "https://relay.example/v1/");
        let fp_v1_empty = endpoint_hash("", "https://relay.example/v1");
        let fp_v1beta = endpoint_hash("google", "https://relay.example/v1beta");
        assert_eq!(fp_v1, fp_v1_empty);
        assert_ne!(fp_v1, fp_v1beta);

        let list = Listed {
            models: vec![ApiModel {
                id: "m1".into(),
                context: 1000,
                name: "M1".into(),
            }],
            at: 10.0,
            error: None,
        };
        let stored = serde_json::to_string(&CachedListed {
            list: list.clone(),
            endpoint: Some(fp_v1.clone()),
        })
        .unwrap();
        crate::db::set(&c, &cache_key("api"), &stored).unwrap();
        assert_eq!(
            cached_from(&c, "api", Some(&fp_v1)).unwrap().models[0].id,
            "m1"
        );
        assert!(cached_from(&c, "api", Some(&fp_v1beta)).is_none());
        assert!(cached_from(&c, "api", None).is_none());

        // Legacy entries without endpoint fingerprint are ignored for API engines, kept for CLIs.
        let legacy = serde_json::to_string(&list).unwrap();
        crate::db::set(&c, &cache_key("api"), &legacy).unwrap();
        assert!(cached_from(&c, "api", Some(&fp_v1)).is_none());
        crate::db::set(&c, &cache_key("claude"), &legacy).unwrap();
        assert_eq!(cached_from(&c, "claude", None).unwrap().models[0].id, "m1");
    }

    /// Against the real command lines and catalog: `cargo test live_model_lists -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_model_lists() {
        let c = Config::default();
        for e in ["kimi", "codex", "claude", "antigravity"] {
            match fetch(&c, e) {
                Ok(m) => println!(
                    "{e}: {} e.g. {:?}",
                    m.len(),
                    m.iter().take(3).map(|x| &x.id).collect::<Vec<_>>()
                ),
                Err(err) => println!("{e}: ERROR {err:#}"),
            }
        }
    }
}
