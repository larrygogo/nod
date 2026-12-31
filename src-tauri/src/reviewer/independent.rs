//! A different engine name or a different configured deployment is not
//! evidence of independence. Compare all model IDs observed on each route.
use super::{draw, engine_named, registry, Config, Pick, Pr, Verdict};
use crate::review_context::Inputs;
use anyhow::{ensure, Result};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(super) struct Unconfirmed;

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("distinct model identities could not be verified")
    }
}
impl std::error::Error for Unconfirmed {}

fn normalize(raw: &str) -> String {
    let mut name = raw
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    static SUFFIX: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let pattern = SUFFIX.get_or_init(|| {
        regex_lite::Regex::new(r"(?:(?:-|_|:)(?:xhigh|high|medium|low|minimal|thinking|latest|20[0-9]{2}-?[01][0-9]-?[0-3][0-9]))+$").unwrap()
    });
    if let Some(m) = pattern.find(&name) {
        name.truncate(m.start());
    }
    name.replace(['.', '_'], "-")
}

pub(crate) fn identity(cfg: &Config, raw: &str) -> Option<String> {
    let aliases = &cfg.review.orchestration.model_aliases;
    let mut id = normalize(raw);
    for _ in 0..=aliases.len() {
        if matches!(
            id.as_str(),
            "" | "unknown" | "default" | "auto" | "latest" | "none"
        ) || id.len() > 200
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-:+".contains(&c))
        {
            return None;
        }
        let Some((_, target)) = aliases.iter().find(|(key, _)| normalize(key) == id) else {
            return Some(id);
        };
        let next = normalize(target);
        if next == id {
            return Some(id);
        }
        id = next;
    }
    None
}

pub(super) fn ids(cfg: &Config) -> Option<BTreeSet<String>> {
    let models = cfg.inputs.as_ref()?.models.lock().ok()?;
    if models.is_empty() {
        return None;
    }
    models.iter().map(|raw| identity(cfg, raw)).collect()
}

pub(crate) fn eligible(cfg: &Config, p: &Pick) -> bool {
    if !cfg.engine_on(&p.engine) || (cfg.api_for(&p.engine).is_none() && p.engine != "claude") {
        return false;
    }
    if let Some(pool) = cfg
        .review
        .pool
        .get(&p.engine)
        .filter(|pool| !pool.is_empty())
    {
        return pool.iter().any(|m| m.model == p.model && m.weight > 0);
    }
    draw::pool_of(cfg, &p.engine)
        .iter()
        .any(|m| m.model == p.model)
}

pub(super) struct Verifier<'a> {
    pub primary: &'a Config,
    pub pick: &'a Pick,
    pub order: &'a [Pick],
    pub pr: &'a Pr,
    pub wt: &'a Path,
    pub discussion: &'a str,
    pub platform: &'a str,
}

impl Verifier<'_> {
    pub fn ask(&self, limited: &Config, ctx: &Path) -> Result<Verdict> {
        let first = ids(self.primary).ok_or(Unconfirmed)?;
        let start = Instant::now();
        let cap = Duration::from_secs_f64(limited.review.timeout_min * 60.);
        let mut failed = false;
        for pick in self.order {
            if pick == self.pick
                || !limited.compatible_route(pick)
                || !eligible(self.primary, pick)
                || identity(self.primary, &pick.model).is_some_and(|name| first.contains(&name))
            {
                continue;
            }
            ensure!(
                !crate::util::stop_requested(&self.pr.tracking_key()),
                "the review was stopped"
            );
            let mut c = registry::with_exact_model(limited, &pick.engine, &pick.model);
            c.inputs = Some(Arc::new(Inputs::default()));
            let mut left = cap.saturating_sub(start.elapsed());
            if let Some(task) = &c.task {
                left = left.min(task.remaining()?);
            }
            // Plan::run checks the 15-second admission threshold before
            // preparing the context. A 15-second cap still gets its first try.
            ensure!(
                !left.is_zero() && (!failed || left >= Duration::from_secs(15)),
                "too little time for independent recheck"
            );
            c.review.timeout_min = left.as_secs_f64() / 60.;
            if let Some(task) = &c.task {
                task.select_engine(&pick.engine, &pick.model)?;
            }
            let result = engine_named(&c, &pick.engine)?.ask(
                &c,
                self.pr,
                self.wt,
                ctx,
                self.discussion,
                self.platform,
            );
            let Ok(mut second) = result else {
                failed = true;
                continue;
            };
            let actual = ids(&c).ok_or(Unconfirmed)?;
            ensure!(first.is_disjoint(&actual), Unconfirmed);
            second.meta.model = format!(
                "{} → {}",
                first.iter().cloned().collect::<Vec<_>>().join(", "),
                actual.into_iter().collect::<Vec<_>>().join(", ")
            );
            second.meta.partial_usage |= failed;
            return Ok(second);
        }
        if failed {
            anyhow::bail!("independent reviewers unavailable");
        }
        Err(Unconfirmed.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PoolModel;

    #[test]
    fn compare_every_turn_and_never_count_an_unknown_as_independent() {
        let mut cfg = Config {
            inputs: Some(Arc::new(Inputs::default())),
            ..Default::default()
        };
        assert!(ids(&cfg).is_none());
        let primary = cfg.inputs.as_ref().unwrap();
        primary.reported("vendor/m-2.1:high");
        primary.reported("m-2.1-20260101");
        primary.reported("m-1");
        let first = ids(&cfg).unwrap();
        assert_eq!(first.len(), 2);
        assert!(first.contains("m-2-1"));
        cfg.inputs = Some(Arc::new(Inputs::default()));
        cfg.inputs.as_ref().unwrap().reported("m-3");
        cfg.inputs.as_ref().unwrap().reported("m-1-high");
        assert!(!ids(&cfg).unwrap().is_disjoint(&first));
        cfg.inputs.as_ref().unwrap().reported("");
        assert!(ids(&cfg).is_none());
        cfg.review
            .orchestration
            .model_aliases
            .insert("a".into(), "b".into());
        cfg.review
            .orchestration
            .model_aliases
            .insert("b".into(), "a".into());
        assert!(identity(&cfg, "a").is_none());
    }

    #[test]
    fn disabled_or_zero_weight_models_are_not_verifiers() {
        let mut cfg = Config::default();
        let p = Pick {
            engine: "api".into(),
            model: "m".into(),
        };
        cfg.review.api.model = "m".into();
        assert!(!eligible(&cfg, &p));
        cfg.review.engines = Some(vec!["api".into()]);
        assert!(eligible(&cfg, &p));
        cfg.review.pool.insert(
            "api".into(),
            vec![PoolModel {
                model: "m".into(),
                weight: 0,
            }],
        );
        assert!(!eligible(&cfg, &p));
    }
}
