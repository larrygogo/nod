//! Which engine and model review a pull request, and in what order the others take over.
//!
//! Every engine switched on takes part with the models listed for it in `review.pool` (or, when none is listed, the
//! one model it is set to use). Each (engine, model) has a weight: it goes first with a chance in proportion to it,
//! and the rest follow in the same weighted draw, so a model that fails hands over to another drawn the same way.
//! An engine a per-repository rule names, and an engine picked by hand for one review, go before the draw.

use crate::config::{Config, Pick, PoolModel};

use super::registry::configured_model;

/// The models of `engine` in the draw, with their weights: the ones listed with a weight above 0 (each model once),
/// or else the one it is set to use, weight 1.
pub fn pool_of(cfg: &Config, engine: &str) -> Vec<PoolModel> {
    let mut out: Vec<PoolModel> = vec![];
    for m in cfg.review.pool.get(engine).into_iter().flatten() {
        if m.weight > 0
            && (cfg.api_for(engine).is_none() || !m.model.trim().is_empty())
            && !out.iter().any(|x| x.model == m.model)
        {
            out.push(m.clone());
        }
    }
    if out.is_empty() {
        out.push(PoolModel {
            model: configured_model(cfg, engine),
            weight: 1,
        });
    }
    out
}

/// The (engine, model) pairs to try for `repo`, in order (see the module comment).
pub fn review_order(cfg: &Config, repo: &str, me: &str) -> Vec<Pick> {
    review_order_with(cfg, repo, me, &mut clock_rng())
}

pub fn review_order_with(
    cfg: &Config,
    repo: &str,
    me: &str,
    rng: &mut dyn FnMut() -> f64,
) -> Vec<Pick> {
    // before the draw: an engine picked by hand for this review, then the one a per-repository rule names
    let mut first: Vec<String> = vec![];
    if !cfg.engine_first.is_empty() {
        first.push(cfg.engine_first.clone());
    }
    if let Some(r) = cfg
        .review
        .per_repo
        .iter()
        .find(|r| cfg.engine_on(&r.engine) && crate::config::repo_matches(&r.repo, repo, me))
    {
        if !first.contains(&r.engine) {
            first.push(r.engine.clone());
        }
    }
    let mut units: Vec<(Pick, u32)> = vec![];
    // an engine picked by hand takes part even when it is switched off (with its own models, when none was picked)
    let mut engines = cfg.enabled_engines();
    if !cfg.engine_first.is_empty() && !engines.contains(&cfg.engine_first) {
        engines.push(cfg.engine_first.clone());
    }
    for e in engines {
        for m in pool_of(cfg, &e) {
            units.push((
                Pick {
                    engine: e.clone(),
                    model: m.model,
                },
                m.weight,
            ));
        }
    }
    let mut order = weighted_order(units, rng);
    // a hand pick with a model runs that model first of all; the engine's other models follow
    let mut front: Vec<Pick> = vec![];
    for (i, e) in first.iter().enumerate() {
        if i == 0 && !cfg.engine_first.is_empty() && !cfg.model_first.is_empty() {
            let picked = Pick {
                engine: e.clone(),
                model: cfg.model_first.clone(),
            };
            order.retain(|p| *p != picked);
            front.push(picked);
        }
        let (mine, rest): (Vec<Pick>, Vec<Pick>) = order.into_iter().partition(|p| p.engine == *e);
        front.extend(mine);
        order = rest;
    }
    front.extend(order);
    front.retain(|p| cfg.api_for(&p.engine).is_none() || !p.model.trim().is_empty());
    front
}

/// The engines of `review_order`, each once (for tests and messages that name engines, not models).
#[cfg(test)]
pub fn engines_in_order(cfg: &Config, repo: &str, me: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for p in review_order(cfg, repo, me) {
        if !out.contains(&p.engine) {
            out.push(p.engine);
        }
    }
    out
}

/// `items` in a random order where each goes before the others with a chance in proportion to its weight
/// (Efraimidis–Spirakis: sort by u^(1/w), u uniform in (0, 1)). Weight 0 is left out.
pub fn weighted_order<T>(items: Vec<(T, u32)>, rng: &mut dyn FnMut() -> f64) -> Vec<T> {
    let mut keyed: Vec<(f64, T)> = items
        .into_iter()
        .filter(|(_, w)| *w > 0)
        .map(|(x, w)| {
            let u = rng().clamp(f64::MIN_POSITIVE, 1.0);
            (u.powf(1.0 / w as f64), x)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    keyed.into_iter().map(|(_, x)| x).collect()
}

/// Uniform numbers in (0, 1), seeded from the clock (xorshift64*): drawing an engine needs no better randomness.
pub fn clock_rng() -> impl FnMut() -> f64 {
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
        | 1;
    move || {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11;
        (v as f64 + 0.5) / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{parse, EngineRule};

    fn seeded(seed: u64) -> impl FnMut() -> f64 {
        let mut x = seed | 1;
        move || {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            let v = x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11;
            (v as f64 + 0.5) / (1u64 << 53) as f64
        }
    }

    fn firsts(c: &Config, n: usize) -> std::collections::BTreeMap<(String, String), usize> {
        let mut rng = seeded(42);
        let mut out = std::collections::BTreeMap::new();
        for _ in 0..n {
            let p = review_order_with(c, "o/r", "me", &mut rng).remove(0);
            *out.entry((p.engine, p.model)).or_insert(0) += 1;
        }
        out
    }

    #[test]
    fn an_old_file_draws_each_engine_with_its_one_model() {
        let c = parse("[review]\nengines = [\"claude\", \"codex\"]\nmodel = \"opus\"\n[review.codex]\nmodel = \"gpt-x\"\n").unwrap();
        let o = review_order_with(&c, "o/r", "me", &mut seeded(1));
        assert_eq!(o.len(), 2);
        assert!(o.contains(&Pick {
            engine: "claude".into(),
            model: "opus".into()
        }));
        assert!(o.contains(&Pick {
            engine: "codex".into(),
            model: "gpt-x".into()
        }));
        // equal weights: about half each
        let f = firsts(&c, 10_000);
        let claude = f[&("claude".to_string(), "opus".to_string())] as f64 / 10_000.0;
        assert!((claude - 0.5).abs() < 0.03, "{claude}");
    }

    #[test]
    fn weights_set_the_chance_of_going_first_and_zero_sits_out() {
        let c = parse(
            "[review]\nengines = [\"claude\"]\n\
             [[review.pool.claude]]\nmodel = \"opus\"\nweight = 3\n\
             [[review.pool.claude]]\nmodel = \"sonnet\"\nweight = 1\n\
             [[review.pool.claude]]\nmodel = \"haiku\"\nweight = 0\n",
        )
        .unwrap();
        let f = firsts(&c, 10_000);
        let opus = f[&("claude".to_string(), "opus".to_string())] as f64 / 10_000.0;
        assert!((opus - 0.75).abs() < 0.03, "{opus}");
        assert!(!f.contains_key(&("claude".to_string(), "haiku".to_string())));
        // every model left in still takes over when the one before fails
        let o = review_order_with(&c, "o/r", "me", &mut seeded(7));
        assert_eq!(o.len(), 2);
    }

    #[test]
    fn the_weights_of_an_engine_add_up_against_other_engines() {
        let c = parse(
            "[review]\nengines = [\"claude\", \"kimi\"]\n\
             [[review.pool.claude]]\nmodel = \"opus\"\nweight = 1\n\
             [[review.pool.claude]]\nmodel = \"sonnet\"\nweight = 1\n",
        )
        .unwrap();
        // kimi: its one model, weight 1 — a third of the first places
        let f = firsts(&c, 12_000);
        let kimi: usize = f
            .iter()
            .filter(|((e, _), _)| e == "kimi")
            .map(|(_, n)| n)
            .sum();
        assert!((kimi as f64 / 12_000.0 - 1.0 / 3.0).abs() < 0.03);
    }

    #[test]
    fn a_rule_puts_all_of_its_engines_models_first_and_a_pick_its_model() {
        let mut c = parse(
            "[review]\nengines = [\"claude\", \"codex\"]\n\
             [[review.pool.codex]]\nmodel = \"a\"\nweight = 1\n\
             [[review.pool.codex]]\nmodel = \"b\"\nweight = 1\n",
        )
        .unwrap();
        c.review.per_repo.push(EngineRule {
            repo: "o/r".into(),
            engine: "codex".into(),
        });
        for s in 1..50 {
            let o = review_order_with(&c, "o/r", "me", &mut seeded(s));
            assert_eq!(o[0].engine, "codex");
            assert_eq!(o[1].engine, "codex");
            assert_eq!(o[2].engine, "claude");
        }
        let p = crate::reviewer::registry::with_pick(&c, "claude", "haiku");
        let o = review_order_with(&p, "o/r", "me", &mut seeded(3));
        assert_eq!(
            o[0],
            Pick {
                engine: "claude".into(),
                model: "haiku".into()
            }
        );
        assert_eq!(o[1].engine, "codex");
    }

    #[test]
    fn an_engine_picked_by_hand_runs_first_even_when_off_and_without_a_model() {
        let c = parse(
            "[review]\nengines = [\"claude\", \"kimi\"]\n[review.codex]\nmodel = \"gpt-x\"\n",
        )
        .unwrap();
        for s in 1..20 {
            let p = crate::reviewer::registry::with_pick(&c, "codex", "");
            let o = review_order_with(&p, "o/r", "me", &mut seeded(s));
            assert_eq!(
                o[0],
                Pick {
                    engine: "codex".into(),
                    model: "gpt-x".into()
                }
            );
            assert_eq!(o.len(), 3);
        }
    }

    #[test]
    fn weighted_order_keeps_everything_with_a_weight() {
        let o = weighted_order(vec![("a", 1), ("b", 0), ("c", 5)], &mut seeded(9));
        assert_eq!(o.len(), 2);
        assert!(!o.contains(&"b"));
    }
}
