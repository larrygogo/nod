//! Validate the entire proposal before admitting any new work. Only the
//! host knows what f1..fN mean and which reviewer may execute a job.
use crate::config::Config;
use crate::reviewer::api::module_key;
use crate::reviewer::api_tools::{is_low_value, is_secondary_path, FileDiff};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(super) fn trigger(files: &[FileDiff], cfg: &Config) -> Option<String> {
    let mut count = 0;
    let mut lines = 0;
    let mut modules = HashSet::new();
    let mut migration = false;
    let mut public = false;
    for f in files.iter().filter(|f| !is_low_value(&f.path)) {
        count += 1;
        modules.insert(module_key(&f.path));
        let runtime = !is_secondary_path(&f.path);
        migration |= runtime
            && f.path
                .split('/')
                .any(|s| matches!(s, "migrations" | "migration" | "migrate"));
        for line in f.text.lines().skip_while(|s| !s.starts_with("@@ -")) {
            if !line.starts_with(['+', '-']) {
                continue;
            }
            lines += 1;
            let code = line[1..].trim_start();
            public |= runtime
                && [
                    "pub fn ",
                    "pub async fn ",
                    "pub trait ",
                    "pub struct ",
                    "export ",
                    "public ",
                ]
                .iter()
                .any(|s| code.starts_with(s));
        }
    }
    let en = cfg.language == "en";
    let s = &cfg.review.orchestration.smart;
    let mut reasons = Vec::new();
    if migration {
        reasons.push(if en { "migration" } else { "数据库迁移" }.to_string());
    }
    if public {
        reasons.push(
            if en {
                "public interface"
            } else {
                "公开接口"
            }
            .to_string(),
        );
    }
    for (actual, limit, label) in [
        (count, s.files, if en { "files" } else { "文件" }),
        (
            lines,
            s.changed_lines,
            if en { "changed lines" } else { "增删行" },
        ),
        (
            modules.len(),
            s.modules,
            if en { "modules" } else { "模块" },
        ),
    ] {
        if actual >= limit {
            reasons.push(format!("{label} {actual} ≥ {limit}"));
        }
    }
    (!reasons.is_empty()).then(|| reasons.join(" · "))
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Module,
    Bugs,
    Contract,
    Verify,
    #[serde(skip_deserializing)]
    Second,
}

impl Role {
    pub fn base(self) -> bool {
        matches!(self, Self::Module | Self::Bugs)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Bugs => "bugs",
            Self::Contract => "contract",
            Self::Verify => "verify",
            Self::Second => "second",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proposal {
    #[serde(rename = "ref")]
    label: String,
    member: String,
    role: Role,
    files: Vec<String>,
    focus: String,
    #[serde(default)]
    title: String,
    depends_on: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Countercheck {
    pub id: String,
    pub supported: bool,
    pub quote: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Open,
    Closed,
    Uncertain,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ruling {
    pub id: String,
    pub outcome: Outcome,
    pub line: u64,
    pub quote: String,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Plan {
        version: u8,
        tasks: Vec<Proposal>,
    },
    Extend {
        version: u8,
        tasks: Vec<Proposal>,
    },
    Summarize {
        version: u8,
        summary: String,
        refs: Vec<String>,
        #[serde(default)]
        counterchecks: Vec<Countercheck>,
        #[serde(default)]
        rulings: Vec<Ruling>,
    },
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Job {
    pub label: String,
    pub role: Role,
    pub files: Vec<usize>,
    pub focus: String,
    pub after: Vec<String>,
    /// What the window and the summary call this check. Not part of the assignment a reviewer gets.
    #[serde(skip)]
    pub title: String,
}

/// A name is only for reading. An unusable one is dropped and never fails the plan.
fn short_title(raw: &str) -> String {
    let title = raw.trim();
    if title.chars().count() > 40 || title.chars().any(char::is_control) {
        return String::new();
    }
    title.to_owned()
}

impl Job {
    pub(super) fn display(&self, en: bool) -> &str {
        match (self.label.as_str(), en) {
            ("host_bugs", true) => "Full defect review",
            ("host_bugs", false) => "全量缺陷审查",
            ("host_second", true) => "Second full review",
            ("host_second", false) => "第二路全量审查",
            _ if !self.title.is_empty() => &self.title,
            _ => &self.label,
        }
    }

    fn full(role: Role, n: usize) -> Self {
        Self {
            label: format!("host_{}", role.name()),
            role,
            files: (0..n).collect(),
            focus: String::new(),
            title: String::new(),
            after: vec![],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    pub jobs: Vec<Job>,
    pub reused: bool,
    pub summary: Option<String>,
    pub counterchecks: Vec<Countercheck>,
    pub rulings: Vec<Ruling>,
    pub repaired: usize,
}

impl Plan {
    pub fn fixed(n: usize, dual: bool) -> Self {
        let mut jobs = vec![Job::full(Role::Bugs, n)];
        if dual {
            jobs.push(Job::full(Role::Second, n));
        }
        Self {
            jobs,
            ..Default::default()
        }
    }

    pub fn apply(
        &self,
        text: &str,
        n: usize,
        dual: bool,
        cap: usize,
        extend: bool,
        findings: usize,
    ) -> Result<Self> {
        ensure!(text.len() <= 32 * 1024 && n > 0, "invalid response size");
        let initial = self.jobs.is_empty();
        let mut next = self.clone();
        let batch = match serde_json::from_str::<Reply>(text)? {
            Reply::Plan { version: 1, tasks } if initial => tasks,
            Reply::Extend { version: 1, tasks } if !initial && extend => tasks,
            Reply::Summarize {
                version: 1,
                summary,
                refs,
                counterchecks,
                rulings,
            } if !initial => {
                ensure!(
                    !summary.trim().is_empty() && summary.len() <= 4096,
                    "invalid summary"
                );
                let unique: HashSet<_> = refs.iter().collect();
                ensure!(
                    unique.len() == refs.len()
                        && refs.len() == findings
                        && (1..=findings).all(|i| unique.contains(&format!("i{i}"))),
                    "invalid evidence references"
                );
                next.summary = Some(summary);
                let mut checked = HashSet::new();
                ensure!(
                    counterchecks.iter().all(|c| unique.contains(&c.id)
                        && checked.insert(&c.id)
                        && c.reason.len() <= 1024
                        && !c.reason.trim().is_empty()
                        && c.quote.len() <= 2048),
                    "invalid countercheck"
                );
                next.counterchecks = counterchecks;
                let mut ruled = HashSet::new();
                ensure!(
                    rulings.iter().all(|r| unique.contains(&r.id)
                        && ruled.insert(&r.id)
                        && !r.reason.trim().is_empty()
                        && r.reason.len() <= 1024
                        && r.quote.len() <= 2048),
                    "invalid dispute references"
                );
                next.rulings = rulings;
                return Ok(next);
            }
            _ => anyhow::bail!("invalid lead action"),
        };
        let reserve = usize::from(initial && dual);
        ensure!(
            !batch.is_empty() && next.jobs.len() + batch.len() + reserve <= cap,
            "task budget"
        );
        let mut labels: HashSet<_> = next.jobs.iter().map(|j| j.label.clone()).collect();
        let mut covered = HashSet::new();
        for p in batch {
            ensure!(
                p.member == "p1"
                    && !p.label.is_empty()
                    && p.label.len() <= 32
                    && !p.label.starts_with("host_")
                    && p.label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                    && labels.insert(p.label.clone()),
                "unknown member or duplicate task"
            );
            ensure!(
                !p.files.is_empty()
                    && p.files.len() <= n
                    && p.depends_on.len() <= cap
                    && p.depends_on.iter().all(|id| !id.starts_with("host_"))
                    && p.depends_on.iter().collect::<HashSet<_>>().len() == p.depends_on.len()
                    && !p.focus.trim().is_empty()
                    && p.focus.len() <= 512
                    && !p.focus.chars().any(char::is_control),
                "invalid task fields"
            );
            let mut files = Vec::new();
            for name in p.files {
                let idx = name
                    .strip_prefix('f')
                    .and_then(|raw| raw.parse::<usize>().ok())
                    .unwrap_or_default();
                ensure!(
                    idx > 0 && idx <= n && name == format!("f{idx}"),
                    "unknown file"
                );
                files.push(idx - 1);
            }
            files.sort_unstable();
            ensure!(!files.windows(2).any(|w| w[0] == w[1]), "duplicate file");
            let role = if !initial && p.role.base() {
                Role::Verify
            } else {
                p.role
            };
            if role.base() {
                ensure!(
                    files.iter().all(|&i| covered.insert(i)),
                    "overlapping base scope"
                );
            }
            ensure!(
                !next.jobs.iter().any(|j| j.files == files
                    && j.focus.split_whitespace().eq(p.focus.split_whitespace())
                    && (j.role == role || !initial)),
                "duplicate work"
            );
            next.jobs.push(Job {
                label: p.label,
                role,
                files,
                focus: p.focus,
                title: short_title(&p.title),
                after: p.depends_on,
            });
        }
        // Dependencies can only name proposed work. The host's additional
        // coverage or second opinion cannot be requested, moved or replaced.
        let mut done = HashSet::new();
        while done.len() < next.jobs.len() {
            let before = done.len();
            for job in &next.jobs {
                if job.after.iter().all(|id| done.contains(id)) {
                    done.insert(job.label.clone());
                }
            }
            ensure!(done.len() > before, "cyclic or unknown dependency");
        }
        if initial {
            let missing: Vec<_> = (0..n).filter(|idx| !covered.contains(idx)).collect();
            next.repaired = missing.len();
            if !missing.is_empty() {
                if let Some(job) = next.jobs.iter_mut().find(|job| job.role.base()) {
                    job.files.extend(missing);
                    job.files.sort_unstable();
                } else {
                    ensure!(next.jobs.len() + reserve < cap, "missing base review");
                    next.jobs.insert(0, Job::full(Role::Bugs, n));
                }
            }
            if dual {
                next.jobs.push(Job::full(Role::Second, n));
            }
        }
        Ok(next)
    }
}
