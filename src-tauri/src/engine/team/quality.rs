//! A bounded, independent static check. Observation never enters the model
//! payload, planner, public review, required policy hash or request budget.
mod report;
mod signals;
#[cfg(test)]
mod tests;
use super::*;
use crate::config::{
    quality::{Pack, Quality, Rule, VERSION},
    Callers,
};
use crate::review_context::{Read, Source};
use crate::util::truncate;
use serde_json::json;

pub(super) fn added_lines(patch: &str) -> impl Iterator<Item = (u64, &str)> {
    signals::changed(patch)
        .filter(|line| !line.old)
        .map(|line| (line.number, line.text))
}

/// Match draft trigger settings against one in-memory hunk only. The path
/// is a label for the matcher and is never opened. Show disabled matches too.
pub(crate) fn preview_rules(
    profile: &Quality,
    path: &str,
    sample: &str,
) -> Option<Vec<(String, Callers, String)>> {
    let path = path.trim();
    if path.is_empty()
        || path.len() > 512
        || path.chars().any(char::is_control)
        || sample.len() > 8192
        || sample.trim().is_empty()
        || !sample.lines().all(|line| line.starts_with(['+', '-']))
        || !profile.valid_entries()
    {
        return None;
    }
    let file = FileDiff {
        path: path.to_owned(),
        text: format!("@@ -1 +1 @@\n{sample}"),
    };
    let mut hits = Vec::new();
    for pack in [
        Pack::Sql,
        Pack::Concurrency,
        Pack::Payments,
        Pack::Contract,
        Pack::Reliability,
        Pack::Frontend,
    ] {
        if let Some(at) = pack.matches(&file) {
            let mode = profile.packs.get(&pack).copied().unwrap_or_default();
            hits.push((pack.name().into(), mode, at));
        }
    }
    for rule in &profile.rules {
        if let Some(at) = signals::custom(rule, &file) {
            hits.push((
                format!("custom/{}@{}", rule.id, rule.version),
                rule.mode,
                at,
            ));
        }
    }
    Some(hits)
}

struct Check {
    kind: &'static str,
    reference: String,
    instruction: String,
    cap: String,
    required: bool,
    files: Vec<usize>,
}

#[derive(Default)]
struct Audit {
    checks: Vec<Check>,
    notes: Vec<String>,
    missing: Vec<String>,
}

impl Audit {
    fn requires_team(&self) -> bool {
        // More clauses from the same discipline do not add another role.
        let mut roles = self.checks.iter().filter(|c| c.required).map(|c| {
            if c.kind == "rule" {
                c.reference.as_str()
            } else {
                c.kind
            }
        });
        let Some(first) = roles.next() else {
            return false;
        };
        roles.any(|role| role != first)
    }

    fn prepare(q: &Quality, pr: &Pr, files: &[FileDiff], en: bool) -> Self {
        let mut audit = Self::default();
        let observe = if en {
            "Local observation"
        } else {
            "本地观察"
        };
        for (name, mode, clauses, cap) in [
            ("spec", q.spec, &q.requirements, "high"),
            ("standard", q.standards, &q.guidelines, "low"),
        ] {
            if mode == Callers::Off {
                continue;
            }
            let applicable: Vec<_> = clauses
                .iter()
                .filter(|c| c.pr == 0 || c.pr == pr.number)
                .collect();
            if mode == Callers::Observe {
                audit
                    .notes
                    .push(format!("{observe} · {name} · {}", applicable.len()));
                continue;
            }
            if applicable.is_empty() {
                let note = if en {
                    format!("{name} · No applicable versioned source")
                } else {
                    format!("{name} · 没有适用于此 PR 的版本化依据")
                };
                if mode == Callers::Required {
                    audit.missing.push(note);
                } else {
                    audit.notes.push(note);
                }
            }
            for c in applicable {
                audit.checks.push(Check {
                    kind: name,
                    reference: format!("{name}/{}@{} · {}", c.id, c.version, c.source),
                    instruction: c.text.clone(),
                    cap: cap.into(),
                    required: mode == Callers::Required,
                    files: (0..files.len()).collect(),
                });
            }
        }
        let mut select = |name: String,
                          mode: Callers,
                          cap: &str,
                          instruction: &str,
                          trigger: &dyn Fn(&FileDiff) -> Option<String>| {
            if mode == Callers::Off {
                return;
            }
            let hits: Vec<_> = files
                .iter()
                .enumerate()
                .filter_map(|(i, f)| Some((i, trigger(f)?)))
                .collect();
            let examples = hits
                .iter()
                .take(4)
                .map(|(_, pos)| pos.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let status = if mode == Callers::Observe {
                observe
            } else if en {
                "Rule scope"
            } else {
                "专项范围"
            };
            audit
                .notes
                .push(format!("{status} · {name} · {} {examples}", hits.len()));
            if mode.formal() && !hits.is_empty() {
                audit.checks.push(Check {
                    kind: "rule",
                    reference: name,
                    instruction: instruction.into(),
                    cap: cap.into(),
                    required: mode == Callers::Required,
                    files: hits.into_iter().map(|(i, _)| i).collect(),
                });
            }
        };
        for (&pack, &mode) in &q.packs {
            select(
                format!("{}@{VERSION}", pack.name()),
                mode,
                "high",
                pack.instruction(),
                &|f| pack.matches(f),
            );
        }
        for rule in &q.rules {
            select(
                format!("custom/{}@{}", rule.id, rule.version),
                rule.mode,
                &rule.max_severity,
                &rule.instruction,
                &|f| signals::custom(rule, f),
            );
        }
        audit
    }

    fn request(&self, pass: &Pass<'_>, files: &[FileDiff], hints: &[String]) -> Result<String> {
        let selected = |i: usize| self.checks.iter().any(|c| c.files.contains(&i));
        let size: usize = files
            .iter()
            .enumerate()
            .filter(|(i, _)| selected(*i))
            .map(|(_, f)| f.text.len())
            .sum();
        ensure!(
            size <= 96 * 1024 && self.checks.len() <= 32,
            "static review input too large"
        );
        let diffs = files
            .iter()
            .enumerate()
            .filter(|(i, _)| selected(*i))
            .map(|(i, f)| {
                json!({
                    "id":format!("f{}",i+1),"path":f.path,"diff":f.text
                })
            })
            .collect::<Vec<_>>();
        let checks=self.checks.iter().enumerate().map(|(i,c)|json!({
            "id":format!("q{}",i+1),"kind":c.kind,"clause":c.instruction,"max_severity":c.cap,
            "files":c.files.iter().map(|n|format!("f{}",n+1)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>();
        let data = json!({"checks":checks,"changes":diffs,"pr_claims":truncate(&pass.pr.body,3000),
            "discussion":truncate(pass.discussion,3000),"advisory_only":hints})
        .to_string();
        ensure!(
            data.len() <= 160 * 1024 && review::find_secrets(&json!({"body":data})).is_empty(),
            "unsafe or oversized static review"
        );
        Ok(data)
    }

    fn run(
        &self,
        pass: &Pass<'_>,
        files: &[FileDiff],
        started: &(dyn Fn(&str, &str) + Sync),
        hints: &[String],
    ) -> Result<Verdict> {
        let en = pass.cfg.language == "en";
        let data = self.request(pass, files, hints)?;
        let language = if en { "English" } else { "Simplified Chinese" };
        let system = format!("{}\nWrite all explanations in {language}.", report::SYSTEM);
        let input = digest(serde_json::to_vec(&(&data, &system, VERSION))?);
        let candidates = pass.api_candidates("quality", &pass.order());
        ensure!(!candidates.is_empty(), "no enabled API reviewer");
        let ask = |limited: &Config| -> Result<Verdict> {
            let boundary = uuid::Uuid::new_v4();
            let message = format!("BEGIN {boundary}\n{data}\nEND {boundary}");
            let mut usage: Option<review::Meta> = None;
            let mut accepted = vec![None; self.checks.len()];
            let mut tried = None;
            for n in 0..2 {
                pass.active()?;
                let Some(p) = super::lead::candidate(limited, &candidates, tried) else {
                    break;
                };
                tried = Some(p);
                started(&p.engine, &p.model);
                if let Some(task) = &limited.task {
                    task.select_engine(&p.engine, &p.model)?;
                }
                let timeout = pass.run.time_left()?.min(Duration::from_secs(180));
                let instruction = if n == 0 {
                    system.clone()
                } else {
                    format!("{system}\nRepair once. Recheck IDs, evidence, actual changed line, status, severity and fields.")
                };
                let Ok(answer) = reviewer::api::lead(limited, p, &instruction, &message, timeout)
                else {
                    continue;
                };
                if let Some(task) = &limited.task {
                    let reads = files
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| self.checks.iter().any(|c| c.files.contains(i)))
                        .map(|(_, f)| Read {
                            path: &f.path,
                            source: Source::Inline,
                            start: 0,
                            end: f.text.len(),
                            sha256: digest(&f.text),
                        })
                        .collect::<Vec<_>>();
                    task.record_reads(false, &reads)?;
                }
                let mut meta = answer.meta;
                if let Some(previous) = usage.take() {
                    meta.add_usage(&previous);
                } else if n > 0 {
                    meta.partial_usage = true;
                }
                usage = Some(meta);
                if self
                    .accept(&answer.summary, files, en, hints, &mut accepted)
                    .is_ok()
                {
                    break;
                }
            }
            let mut meta = usage.unwrap_or_default();
            meta.partial_usage |= accepted.iter().any(Option::is_none);
            Ok(self.finish(accepted, en, meta))
        };
        pass.run.child(
            pass.phase,
            "quality",
            &input,
            pass.cfg,
            || Permit::acquire(pass, false),
            ask,
        )
    }

    fn merge(self, v: &mut Verdict, result: Option<Result<Verdict>>, en: bool) {
        v.meta.checks.extend(self.notes);
        for missing in self.missing {
            v.require_manual(missing);
        }
        let Some(result) = result else { return };
        let failed: Option<String> = match result {
            Ok(mut extra) => {
                v.meta.add_usage(&extra.meta);
                v.meta.checks.append(&mut extra.meta.checks);
                for mut finding in extra.findings {
                    finding.found_by = vec!["quality".into()];
                    if let Some(old) = v.findings.iter_mut().find(|f| {
                        f.identity() == finding.identity()
                            || (f.subject() == finding.subject() && f.line == finding.line)
                    }) {
                        let conflict = old.introduced_by_pr != finding.introduced_by_pr;
                        if old.merge_duplicate(finding) || conflict {
                            v.require_manual(
                                if en {
                                    "Conflicting review evidence"
                                } else {
                                    "专项核查与原评审证据冲突"
                                }
                                .into(),
                            );
                        }
                    } else {
                        v.findings.push(finding);
                    }
                }
                if v.findings.iter().any(review::blocks_approval) {
                    v.approve_recommended = false;
                }
                if !extra.meta.required_gaps.is_empty() {
                    // The hold reason reaches notification channels. Keep
                    // local source labels and evidence in meta.checks only.
                    let message = if en {
                        "Required static evidence is missing or inconclusive. See the review details in Nod."
                    } else {
                        "必需的专项证据缺失或结论不明确，请在 Nod 查看评审详情。"
                    };
                    v.require_manual(message.into());
                }
                None
            }
            Err(_) => {
                v.meta.partial_usage = true;
                let message = if en {
                    "Static checks unavailable. Check the enabled API model, task budget and input limits."
                } else {
                    "专项核查未完成，请检查已启用的 API 模型、任务预算和输入大小。"
                };
                Some(message.into())
            }
        };
        if let Some(reason) = failed {
            v.meta.checks.push(reason.clone());
            if self.checks.iter().any(|c| c.required) {
                v.meta.task_failed = true;
                v.require_manual(reason);
            }
        }
    }
}

impl Pass<'_> {
    pub(crate) fn ask(
        &self,
        failed: &mut Vec<Failed>,
        started: &(dyn Fn(&str, &str) + Sync),
    ) -> Result<Verdict> {
        let Some(q) = self.cfg.review.quality_for(&self.pr.repo) else {
            return self.primary(failed, started, 0, false);
        };
        ensure!(
            q.account == self.engine.store.account,
            review::CoverageFailure("review account changed".into())
        );
        let en = self.cfg.language == "en";
        let mut files = reviewer::load_patch(self.ctx).map_err(review::CoverageFailure::from)?;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let audit = Audit::prepare(q, self.pr, &files, en);
        let need = !audit.checks.is_empty();
        let dual = self.cfg.review.followup() == Followup::DualFull;
        let room = self.cfg.review.orchestration.max_children > 1 + usize::from(dual);
        let team = audit.requires_team();
        let begin = Instant::now();
        let mut v = self.primary(failed, started, usize::from(need && room), team)?;
        let result = need.then(|| {
            ensure!(room, "no child slot available");
            self.active()?;
            let lessons = if q.use_lessons {
                let scope = files
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| audit.checks.iter().any(|c| c.files.contains(i)))
                    .map(|(_, f)| f)
                    .collect::<Vec<_>>();
                let conn = self
                    .engine
                    .store
                    .conn
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let entries =
                    crate::feedback::lessons(&conn, &q.account, &q.repo, crate::util::now())?;
                drop(conn);
                crate::feedback::applicable(&q.for_pr(self.pr.number), &scope, entries)
            } else {
                vec![]
            };
            let hints = lessons
                .iter()
                .map(|l| l.guidance.clone())
                .collect::<Vec<_>>();
            let mut report = audit.run(self, &files, started, &hints)?;
            for l in lessons {
                let label = if en { "Advisory hint" } else { "核查线索" };
                report.meta.checks.push(format!(
                    "{label} · {} · {}",
                    l.key,
                    crate::util::truncate(&l.event, 8)
                ));
            }
            Ok(report)
        });
        audit.merge(&mut v, result, en);
        v.meta.feishu_feedback = q.feishu_feedback;
        // A new static finding can rediscover an issue the primary reviewer
        // just closed. Keep the finding and let a person resolve the dispute.
        if need
            && v.resolved.iter().any(|r| {
                self.history.findings.iter().any(|old| {
                    old.identity() == r.issue_id
                        && v.findings.iter().any(|f| f.subject() == old.subject())
                })
            })
        {
            v.require_manual(
                if en {
                    "A static check disputes a proposed resolution."
                } else {
                    "专项核查与旧问题的关闭结论存在冲突。"
                }
                .into(),
            );
        }
        if q.formal() && v.partial() {
            v.resolved.clear();
        }
        if need {
            v.meta.duration_s = begin.elapsed().as_secs();
            v.meta.required_policy = self
                .cfg
                .review
                .required_policy(&self.pr.repo, &self.engine.me);
        }
        Ok(v)
    }
}
