//! A linked review is a local dependency graph, not part of a model prompt,
//! a notification, or the public single-repository verdict.
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
pub(crate) struct LinkedMember {
    pub key: String,
    pub head: String,
    pub base: String,
    pub base_sha: String,
    pub author: String,
}

impl From<&crate::forge::Pr> for LinkedMember {
    fn from(pr: &crate::forge::Pr) -> Self {
        Self {
            key: pr.key(),
            head: pr.head.clone(),
            base: pr.base.clone(),
            base_sha: pr.base_sha.clone(),
            author: pr.author.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
pub(crate) struct LinkedPlan {
    pub account: String,
    pub policy: String,
    pub fields: Vec<String>,
    #[serde(default)]
    pub criteria: Vec<String>,
    // Producer first, followed by consumers sorted by key.
    pub members: Vec<LinkedMember>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
pub(crate) struct ContractFact {
    pub field: String,
    pub path: String,
    pub line: u64,
    pub types: Vec<String>,
    #[serde(default)]
    pub previous: Vec<String>,
    pub changed: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
pub(crate) struct ContractEdge {
    pub field: String,
    pub consumer: String,
    pub result: String,
    #[serde(default)]
    pub order: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
pub(crate) struct LinkedReview {
    pub id: String,
    pub plan: LinkedPlan,
    pub state: String,
    // Facts for this member only. Empty or ambiguous evidence cannot prove compatibility.
    pub facts: Vec<ContractFact>,
    pub edges: Vec<ContractEdge>,
}

impl LinkedReview {
    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "reviewing" | "ready" | "posted")
    }
    pub fn conflicts(&self, key: &str) -> usize {
        let producer = self.plan.members.first().is_some_and(|m| m.key == key);
        self.edges
            .iter()
            .filter(|edge| edge.conflict() && (producer || edge.consumer == key))
            .count()
    }
}

impl ContractEdge {
    pub fn conflict(&self) -> bool {
        self.result == "incompatible" || self.order == "bridge"
    }
}
