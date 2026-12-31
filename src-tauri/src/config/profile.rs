//! Named review profiles and repository-specific configuration resolution.
//!
//! This module owns the profile layer. The rest of the configuration model remains in
//! [`super`], while callers keep using `config::ReviewProfile` and `Config::for_repo`.

use super::{repo_matches, Callers, Config, EngineRule, Followup, Pick, ReviewMode, Smart};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewProfile {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Repository patterns bound to this profile (first matching profile wins).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    pub mode: ReviewMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub followup: Option<Followup>,
    pub callers: Callers,
    pub deletion_checks: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smart: Option<Smart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_lines: Option<u16>,
    /// Preferred primary engine (tried first when enabled).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub engine: String,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub preferred_models: std::collections::BTreeMap<String, Pick>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_timeout_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_children: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_per_pr: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_replans: Option<usize>,
    /// "auto", "never", or empty (inherit global `approve.mode`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub approve_mode: String,
}

impl Default for ReviewProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            repos: vec![],
            mode: ReviewMode::Single,
            followup: None,
            callers: Callers::Off,
            deletion_checks: false,
            smart: None,
            context_lines: None,
            engine: String::new(),
            preferred_models: Default::default(),
            timeout_min: None,
            max_requests: None,
            recheck_timeout_seconds: None,
            max_children: None,
            parallel_per_pr: None,
            max_replans: None,
            approve_mode: String::new(),
        }
    }
}

impl Config {
    pub fn has_profiles(&self) -> bool {
        !self.review_profiles.is_empty()
    }

    pub fn profile_for(&self, repo: &str, me: &str) -> Option<&ReviewProfile> {
        self.review_profiles
            .iter()
            .find(|p| p.repos.iter().any(|pat| repo_matches(pat, repo, me)))
            .or_else(|| {
                (!self.default_profile.is_empty())
                    .then(|| {
                        self.review_profiles
                            .iter()
                            .find(|p| p.id == self.default_profile)
                    })
                    .flatten()
            })
    }

    /// Resolve any matching review profile onto a cloned `Config`. Idempotent:
    /// `review_profiles` and `default_profile` are cleared on the returned copy.
    pub fn for_repo(&self, repo: &str, me: &str) -> Config {
        let Some(p) = self.profile_for(repo, me) else {
            return self.clone();
        };
        let mut out = self.clone();
        out.active_profile = p.id.clone();
        out.review_profiles.clear();
        out.default_profile.clear();
        out.review.orchestration.mode = p.mode;
        out.review.orchestration.per_repo.clear();
        out.review.orchestration.followup = p.followup;
        if let Some(f) = p.followup {
            out.review.targeted_recheck = f != Followup::Off;
        }
        out.review.orchestration.callers = p.callers;
        out.review.orchestration.deletion_checks = p.deletion_checks;
        if let Some(s) = &p.smart {
            out.review.orchestration.smart = s.clone();
        }
        if let Some(l) = p.context_lines {
            out.review.orchestration.context_lines = l;
        }
        out.review.orchestration.preferred_models = p.preferred_models.clone();
        if !p.engine.is_empty() {
            out.review.per_repo = vec![EngineRule {
                repo: "*".into(),
                engine: p.engine.clone(),
            }];
        }
        if let Some(v) = p.timeout_min {
            out.review.timeout_min = v;
        }
        if let Some(v) = p.max_requests {
            out.review.max_requests = v;
        }
        if let Some(v) = p.recheck_timeout_seconds {
            out.review.recheck_timeout_seconds = v;
        }
        if let Some(v) = p.max_children {
            out.review.orchestration.max_children = v;
        }
        if let Some(v) = p.parallel_per_pr {
            out.review.orchestration.parallel_per_pr = v;
        }
        if let Some(v) = p.max_replans {
            out.review.orchestration.max_replans = v;
        }
        if !p.approve_mode.is_empty() {
            out.approve.mode = p.approve_mode.clone();
        }
        out
    }
}
