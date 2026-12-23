//! Only local configuration selects checks. Checkout files, PR text and
//! reviewer output cannot create rules, grant exceptions or change scope.
use super::{Callers, Review};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub(crate) const VERSION: &str = "1.0.0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clause {
    pub id: String,
    pub source: String,
    pub version: String,
    pub text: String,
    #[serde(default)]
    pub pr: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub version: String,
    pub mode: Callers,
    pub instruction: String,
    pub max_severity: String,
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub suffixes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pack {
    Sql,
    Concurrency,
    Payments,
    Contract,
    Reliability,
    Frontend,
}

impl Pack {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Concurrency => "concurrency",
            Self::Payments => "payments",
            Self::Contract => "contract",
            Self::Reliability => "reliability",
            Self::Frontend => "frontend",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Quality {
    pub account: String,
    pub repo: String,
    pub spec: Callers,
    pub standards: Callers,
    pub requirements: Vec<Clause>,
    pub guidelines: Vec<Clause>,
    pub packs: BTreeMap<Pack, Callers>,
    pub rules: Vec<Rule>,
    pub use_lessons: bool,
    pub feishu_feedback: bool,
}

impl Callers {
    pub(crate) fn formal(self) -> bool {
        matches!(self, Self::On | Self::Required)
    }
}

impl Quality {
    pub(crate) fn for_pr(&self, number: u64) -> Self {
        let mut selected = self.clone();
        let matches = |c: &Clause| c.pr == 0 || c.pr == number;
        selected.requirements.retain(matches);
        selected.guidelines.retain(matches);
        selected
    }
    fn modes(&self) -> impl Iterator<Item = Callers> + '_ {
        [self.spec, self.standards]
            .into_iter()
            .chain(self.packs.values().copied())
            .chain(self.rules.iter().map(|r| r.mode))
    }
    pub(crate) fn formal(&self) -> bool {
        self.modes().any(Callers::formal)
    }
    pub(crate) fn required(&self) -> bool {
        self.modes().any(|x| x == Callers::Required)
    }
    // Observation must not invalidate a checkpoint or change an approval
    // while CI is pending. Keep only inputs that can enter an actual check.
    pub(crate) fn effective(&self) -> Option<Self> {
        if !self.formal() {
            return None;
        }
        let mut q = self.clone();
        q.feishu_feedback = false;
        if !q.spec.formal() {
            q.spec = Callers::Off;
            q.requirements.clear();
        }
        if !q.standards.formal() {
            q.standards = Callers::Off;
            q.guidelines.clear();
        }
        q.packs.retain(|_, m| m.formal());
        q.rules.retain(|r| r.mode.formal());
        Some(q)
    }
    pub(crate) fn fingerprint(&self) -> String {
        crate::review_task::digest(
            serde_json::to_vec(&(VERSION, self.effective())).expect("quality policy"),
        )
    }
    fn valid(&self) -> bool {
        !self.account.trim().is_empty()
            && super::is_repo_pattern(&self.repo)
            && !self.repo.contains(['*', '@'])
            && !self.repo.split('/').any(|p| matches!(p, "." | ".."))
            && self.valid_entries()
    }

    pub(crate) fn valid_entries(&self) -> bool {
        let text = |s: &str, n| {
            !s.trim().is_empty()
                && s.len() <= n
                && !s
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                && crate::sensitive::detect(s).is_empty()
        };
        let id = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && crate::sensitive::detect(s).is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        };
        let mut ids = HashSet::new();
        self.requirements.len() + self.guidelines.len() <= 32
            && self.rules.len() <= 16
            && self.requirements.iter().chain(&self.guidelines).all(|c| {
                id(&c.id)
                    && ids.insert(&c.id)
                    && text(&c.text, 2048)
                    && text(&c.source, 256)
                    && id(&c.version)
            })
            && self.rules.iter().all(|r| {
                id(&r.id)
                    && ids.insert(&r.id)
                    && id(&r.version)
                    && text(&r.instruction, 1536)
                    && matches!(r.max_severity.as_str(), "high" | "medium" | "low" | "nit")
                    && (1..=24).contains(&(r.added.len() + r.removed.len() + r.suffixes.len()))
                    && r.added
                        .iter()
                        .chain(&r.removed)
                        .chain(&r.suffixes)
                        .all(|s| text(s, 64))
            })
    }
}

impl Review {
    // build_engine narrows these to the signed-in account before any PR
    // processing. Dispatch checks the store account again before sending data.
    pub(crate) fn quality_for(&self, repo: &str) -> Option<&Quality> {
        self.quality.iter().find(|q| q.repo == repo)
    }
    pub(super) fn validate_quality(
        &self,
        accounts: &[super::ForgeAccount],
        errors: &mut Vec<String>,
    ) {
        let mut scopes = HashSet::new();
        if self.quality.len() > 128 {
            errors.push("review.quality: at most 128 repositories".into());
            return;
        }
        for (i, q) in self.quality.iter().enumerate() {
            let exists = if accounts.is_empty() {
                q.account == "github"
            } else {
                accounts.iter().any(|a| a.id == q.account)
            };
            if !exists || !scopes.insert((&q.account, &q.repo)) || !q.valid() {
                errors.push(format!("review.quality[{}]: use a unique account and exact repository, unique IDs, versioned nonempty clauses and bounded literal triggers without credentials",i+1));
            }
        }
    }
}
