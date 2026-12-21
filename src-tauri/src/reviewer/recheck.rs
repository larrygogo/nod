//! A bounded second opinion for specific edge cases. It uses the same engine
//! in a fresh context, without passing it the first verdict. Only a complete
//! primary review can reach this point. A recheck can never authorize approval.
use super::api_tools::{is_low_value, is_secondary_path, FileDiff, Tools};
use crate::config::Config;
use crate::forge::{commentable_lines, right_side_lines, Pr};
use crate::review::{self, trace, Meta, Verdict};
use anyhow::{ensure, Result};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_FILES: usize = 3;
const MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    RepeatedWrite,
    Identity,
    MissingObservation,
    Intermediate,
    Focus,
}

impl Case {
    fn question(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::RepeatedWrite, true) => "Trace a successful write with a lost response followed by a retry. Inspect the transaction or deduplication boundary and the caller's error handling.",
            (Self::RepeatedWrite, false) => "推演写入成功、响应丢失、调用方重试的时序。核对事务或去重边界，以及调用方的异常处理。",
            (Self::Identity, true) => "Try two independent records sharing a key but belonging to different scopes, then a genuine retry. Trace which result survives and what consumes it.",
            (Self::Identity, false) => "分别代入键相同但作用域不同的两条记录，以及同一记录的两次重试。追踪哪条结果保留、下游如何使用。",
            (Self::MissingObservation, true) => "Trace a positive measurement followed by a skipped or missing observation. Check the writer and whether the consumer can distinguish missing data from a measured zero.",
            (Self::MissingObservation, false) => "取一次非零结果，随后一次跳过或缺测。核实写入路径以及展示端能否区分缺测与实测零值。",
            (Self::Intermediate, true) => "Trace an intermediate artifact without a final event, then an event that was later reversed. Use the writer to establish reachability. Compare totals and detail for each.",
            (Self::Intermediate, false) => "分别代入已有中间产物但尚无最终事件、以及原事件保留但已撤销的记录。从写入端确认可达性，再比较汇总和详情。",
            (Self::Focus, true) => "Keep focus in a different input and hover without clicking. Trace dismissal through the actual event listeners, including inherited and global handlers.",
            (Self::Focus, false) => "保持焦点在另一个输入框，只悬停不点击。沿实际事件监听器推演关闭操作，核对父级和全局处理。",
        }
    }
}

/// Locate test bodies in the head file, including when neither the attribute
/// nor the module declaration is in the patch. Token groups handle braces in
/// comments and strings. No macro expansion or project code is executed.
fn rust_test_lines(source: &str) -> Option<Vec<bool>> {
    use proc_macro2::{Delimiter, TokenStream, TokenTree};
    let mut lines = vec![false; source.lines().count() + 1];
    let mut pending = vec![source.parse::<TokenStream>().ok()?];
    while let Some(stream) = pending.pop() {
        let mut tokens = stream.into_iter().peekable();
        let mut test = false;
        let mut item = false;
        while let Some(token) = tokens.next() {
            match token {
                TokenTree::Punct(p) if p.as_char() == '#' => {
                    if let Some(TokenTree::Group(attr)) = tokens.peek() {
                        if attr.delimiter() == Delimiter::Bracket {
                            let text = attr.span().source_text()?;
                            let compact = text.split_whitespace().collect::<String>();
                            test |= matches!(compact.as_str(), "[cfg(test)]" | "[test]");
                            tokens.next();
                        }
                    }
                }
                TokenTree::Ident(name) if name == "mod" || name == "fn" => item = true,
                TokenTree::Group(body) if body.delimiter() == Delimiter::Brace => {
                    if test && item {
                        let span = body.span();
                        lines
                            .get_mut(span.start().line..=span.end().line)?
                            .fill(true);
                    } else {
                        pending.push(body.stream());
                    }
                    test = false;
                    item = false;
                }
                TokenTree::Punct(p) if p.as_char() == ';' => {
                    test = false;
                    item = false;
                }
                _ => {}
            }
        }
    }
    Some(lines)
}

/// Signals select questions, never findings. Restrict them to changes in the
/// same file. Do not trigger a second model call on prose, tests or filenames.
fn detect(f: &FileDiff, checkout: &Tools) -> Option<Case> {
    if is_secondary_path(&f.path) || is_low_value(&f.path) || f.text.len() > MAX_BYTES {
        return None;
    }
    let ext = f.path.rsplit('.').next()?;
    let ui = matches!(ext, "tsx" | "jsx" | "js" | "ts" | "vue" | "svelte" | "mjs");
    if !ui
        && !matches!(
            ext,
            "rs" | "py" | "go" | "java" | "kt" | "cs" | "rb" | "php" | "cpp" | "swift"
        )
    {
        return None;
    }
    let lines = || right_side_lines(&f.text).map(|(_, line)| line);
    let candidate = signals(ui, lines())?;
    if ext != "rs" {
        return Some(candidate);
    }
    // A hunk may start well inside a test function. Only read the head source
    // when additions would otherwise trigger another model call.
    let Some(tests) = checkout
        .small_source(&f.path)
        .and_then(|source| rust_test_lines(&source))
    else {
        // Keep the patch-only check for oversized or unavailable sources.
        return signals(
            false,
            lines().take_while(|line| line[1..].trim() != "#[cfg(test)]"),
        );
    };
    signals(
        false,
        right_side_lines(&f.text)
            .filter(|(n, _)| tests.get(*n as usize) != Some(&true))
            .map(|(_, line)| line),
    )
}

fn signals<'a>(ui: bool, lines: impl Iterator<Item = &'a str>) -> Option<Case> {
    let (mut retry, mut write, mut failure) = (false, false, false);
    let (mut map, mut lookup, mut replace) = (false, false, false);
    let (mut hover, mut escape, mut count, mut state) = (false, false, false, false);
    let (mut series, mut length, mut comparison) = (false, false, false);
    for raw in lines {
        let Some(line) = raw.strip_prefix('+') else {
            continue;
        };
        let line = line.trim_start();
        if line.starts_with(['/', '*', '#']) || line.starts_with("++ ") || line.len() > 2048 {
            continue;
        }
        let has = |terms: &[&str]| terms.iter().any(|s| line.contains(s));
        retry |= has(&["retry", "Retry", "backoff", "attempts"]);
        write |= has(&[
            ".post(",
            ".send(",
            ".insert(",
            ".save(",
            ".commit(",
            ".execute(",
            ".publish(",
            ".post_review(",
        ]);
        failure |= has(&[
            "Err(",
            "catch ",
            "catch(",
            "except ",
            "err != nil",
            "timeout",
            "Timeout",
        ]);
        map |= has(&["HashMap", "new Map(", "new Map<", "BTreeMap", "make(map["]);
        lookup |= has(&[".get(", ".entry(", ".contains_key("]);
        replace |= has(&[".insert(", ".set(", ".and_modify("]);
        if ui {
            hover |= has(&["onMouseEnter", "onPointerEnter", "mouseenter"]);
            escape |= line.contains("Escape");
            count |= has(&["++", "+= 1"]);
            state |= has(&[".event ===", ".state ===", ".status ===", "switch ("]);
            series |= has(&[".reverse()", ".toReversed()", ".reduce("]);
            length |= line.contains(".length");
            comparison |= has(&[
                ".length - 1",
                ".length-1",
                ".at(-1)",
                "Math.max(",
                "Math.min(",
            ]);
        }
    }
    if hover && escape {
        Some(Case::Focus)
    } else if retry && write && failure {
        Some(Case::RepeatedWrite)
    } else if map && lookup && replace {
        Some(Case::Identity)
    } else if series && length && comparison {
        Some(Case::MissingObservation)
    } else if count && state {
        Some(Case::Intermediate)
    } else {
        None
    }
}

pub(super) struct Plan(Vec<(FileDiff, Case)>);

impl Plan {
    pub(super) fn select(files: Vec<FileDiff>, ctx: &Path, wt: &Path) -> Self {
        let checkout = Tools::new(wt, Vec::new(), 0);
        // Only additions since the last completed review can trigger another
        // pass. Still show the full PR diff for each selected file.
        let incremental = review::Previous::read(ctx)
            .and_then(|_| super::coverage::incremental_files(ctx))
            .map(|diffs| {
                diffs
                    .into_iter()
                    .filter_map(|f| detect(&f, &checkout).map(|case| (f.path, case)))
                    .collect::<HashMap<_, _>>()
            });
        let mut left = MAX_BYTES;
        let mut selected = Vec::new();
        for f in files {
            if f.text.len() > left {
                continue;
            }
            let case = match &incremental {
                Some(changes) => changes.get(&f.path).copied(),
                None => detect(&f, &checkout),
            };
            if let Some(case) = case {
                left -= f.text.len();
                selected.push((f, case));
                if selected.len() == MAX_FILES {
                    break;
                }
            }
        }
        Self(selected)
    }

    fn context(&self, ctx: &Path, en: bool) -> Result<tempfile::TempDir> {
        let dir = tempfile::Builder::new()
            .prefix("recheck-")
            .tempdir_in(ctx)?;
        let root = dir.path();
        let mut task = String::from(if en {
            "\n## Independent counterexample review\nOnly the selected files are in this supplemental diff. Trace each scenario to a real producer, caller or listener in the checkout. Check existing protections. These are hypotheses. Discard inapplicable ones. For each file without a finding, include a separate line in summary using the format \"path:line input -> result or guard\". Use the exact relative path and a right-side line from the supplied diff. Give a concrete input and state what happens or which guard prevents it. Anchor confirmed new findings on the relevant diff line. Do not resolve prior issues. If evidence is missing, set unable_reason.\n"
        } else {
            "\n## 独立反例复核\n本轮补充材料仅含选中的文件。沿每个场景追踪检出代码中的实际写入者、调用方或监听器，核对已有保护。场景仅是假设，不适用的要排除。没有发现问题的文件在 summary 中各写一行，格式为「相对路径:行号 具体输入 -> 实际结果或保护条件」。用完整相对路径和本轮 diff 右侧的行号。确认的新问题定位到相关改动区块内，不处理历史问题。证据不足时填写 unable_reason。\n"
        });
        let mut patch = String::new();
        let mut names = String::new();
        let mut stat = String::new();
        for (file, case) in &self.0 {
            let path = serde_json::to_string(&file.path)?;
            task.push_str(&format!("- {path} {}\n", case.question(en)));
            stat.push_str(&format!("{path}\n"));
            names.push_str(&file.path);
            names.push('\0');
            patch.push_str(&file.text);
        }
        fs::write(root.join(review::RECHECK), task)?;
        fs::write(root.join("diff.patch"), patch)?;
        fs::write(root.join(super::coverage::MANIFEST), names)?;
        fs::write(root.join("diffstat.txt"), stat)?;
        for name in ["commits.txt", "merge_base.txt"] {
            fs::copy(ctx.join(name), root.join(name))?;
        }
        Ok(dir)
    }

    fn validate(&self, v: &Verdict) -> Result<()> {
        ensure!(
            v.unable_reason.trim().is_empty()
                && v.meta.unseen.is_empty()
                && v.meta.unseen_minor.is_empty()
                && v.resolved.is_empty(),
            "incomplete recheck"
        );
        for (file, _) in &self.0 {
            let lines = commentable_lines(&file.text);
            let mut found = false;
            for f in v.findings.iter().filter(|f| f.path == file.path) {
                ensure!(
                    lines.contains(&f.line)
                        && f.line > 0
                        && f.issue_id.is_empty()
                        && (f.status.is_empty() || f.status == "new")
                        && !f.body.trim().is_empty()
                        && !f.title.trim().is_empty()
                        && (!matches!(f.severity.as_str(), "medium" | "high")
                            || !f.verification.trim().is_empty()),
                    "unverified finding"
                );
                found = true;
            }
            ensure!(
                found || has_trace(&v.summary, &file.path, &lines),
                "missing counterexample trace"
            );
        }
        ensure!(
            v.findings
                .iter()
                .all(|f| self.0.iter().any(|(file, _)| file.path == f.path)),
            "finding outside recheck"
        );
        Ok(())
    }

    pub(super) fn run(
        &self,
        cfg: &Config,
        pr: &Pr,
        ctx: &Path,
        start: Instant,
        v: &mut Verdict,
        ask: impl FnOnce(&Config, &Path) -> Result<Verdict>,
    ) -> Result<()> {
        if self.0.is_empty()
            || !v.approve_recommended
            || !v.unable_reason.is_empty()
            || !v.meta.unseen.is_empty()
            || !v.meta.unseen_minor.is_empty()
            || v.findings.iter().any(review::blocks_approval)
            || v.meta.no_approve
        {
            return Ok(());
        }
        let en = cfg.language == "en";
        let now = Instant::now();
        let time_left = Duration::from_secs_f64(cfg.review.timeout_min * 60.)
            .saturating_sub(now.duration_since(start));
        let cap = cfg.review.recheck_timeout_seconds;
        let remaining = time_left.min(Duration::from_secs(cap.into()));
        trace::emit(pr, "review.recheck.start", || {
            json!({"files":self.0.len(),"budget_ms":remaining.as_millis(),
                "review_remaining_ms":time_left.as_millis(),"cap_s":cap})
        });
        let result = (|| {
            ensure!(
                remaining >= Duration::from_secs(15),
                "too little time for recheck"
            );
            let dir = self.context(ctx, en)?;
            let mut limited = cfg.clone();
            let budget = remaining.saturating_sub(now.elapsed());
            ensure!(!budget.is_zero(), "no time left for recheck");
            limited.review.timeout_min = budget.as_secs_f64() / 60.;
            let response = ask(&limited, dir.path());
            if response.is_err() {
                v.meta.partial_usage = true;
            }
            let second = response?;
            add_usage(&mut v.meta, &second.meta);
            ensure!(now.elapsed() <= remaining, "recheck timed out");
            self.validate(&second)?;
            Ok::<_, anyhow::Error>(second)
        })();
        ensure!(
            !crate::util::was_aborted(&pr.tracking_key()),
            "the review was stopped"
        );
        v.meta.duration_s = start.elapsed().as_secs();
        trace::emit(
            pr,
            "review.recheck.end",
            || json!({"elapsed_ms":now.elapsed().as_millis(),"verified":result.is_ok(),"findings":result.as_ref().ok().map(|x|x.findings.len())}),
        );
        match result {
            Ok(second) => {
                v.approve_recommended &= second.approve_recommended
                    && !second.meta.no_approve
                    && !second.findings.iter().any(review::blocks_approval);
                for f in second.findings {
                    if let Some(old) = v
                        .findings
                        .iter_mut()
                        .find(|old| old.line == f.line && old.subject() == f.subject())
                    {
                        v.approve_recommended &= !old.merge_duplicate(f);
                    } else {
                        v.findings.push(f);
                    }
                }
                if !v.approve_recommended && !second.summary.trim().is_empty() {
                    v.summary = second.summary;
                } else if !second.summary.trim().is_empty() {
                    v.summary.push_str(&crate::i18n::tf(
                        &cfg.language,
                        "review.recheck_summary",
                        &[("summary", second.summary.trim())],
                    ));
                }
            }
            Err(err) => {
                // Keep the first review's findings. Never publish raw transport
                // errors, which can contain endpoints and credentials.
                v.approve_recommended = false;
                if err.is::<super::CoverageFailure>() {
                    v.meta.unseen = self.0.iter().map(|(f, _)| f.path.clone()).collect();
                }
                v.summary = if remaining < Duration::from_secs(15) {
                    crate::i18n::t(&cfg.language, "review.recheck_skipped")
                } else if now.elapsed() >= remaining {
                    crate::i18n::tf(
                        &cfg.language,
                        "review.recheck_timeout",
                        &[("seconds", &remaining.as_secs().to_string())],
                    )
                } else {
                    crate::i18n::t(&cfg.language, "review.recheck_incomplete")
                };
                let paths = self
                    .0
                    .iter()
                    .map(|(f, _)| f.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                v.unable_reason =
                    crate::i18n::tf(&cfg.language, "review.recheck_manual", &[("files", &paths)]);
            }
        }
        Ok(())
    }
}

/// A path alone is just another read marker. Require a trace tied to a
/// commentable line, without assuming we can verify its meaning in code.
fn has_trace(summary: &str, path: &str, lines: &HashSet<u64>) -> bool {
    summary.lines().any(|line| {
        let line = line.trim_start();
        let line = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .unwrap_or(line);
        let Some(tail) = line
            .trim_start_matches('`')
            .strip_prefix(path)
            .and_then(|s| s.strip_prefix([':', '：']))
        else {
            return false;
        };
        let n = tail.bytes().take_while(u8::is_ascii_digit).count();
        if !tail[..n]
            .parse::<u64>()
            .is_ok_and(|line| line > 0 && lines.contains(&line))
        {
            return false;
        }
        let trace = tail[n..].trim_start_matches('`');
        trace.starts_with(char::is_whitespace)
            && ["->", "→", "=>"].iter().any(|arrow| {
                trace.split_once(arrow).is_some_and(|(input, output)| {
                    input.contains(char::is_alphanumeric) && output.contains(char::is_alphanumeric)
                })
            })
    })
}

fn add_usage(meta: &mut Meta, other: &Meta) {
    meta.partial_usage |= other.partial_usage
        || meta.input_tokens.is_some() != other.input_tokens.is_some()
        || meta.output_tokens.is_some() != other.output_tokens.is_some();
    for (total, extra) in [
        (&mut meta.input_tokens, other.input_tokens),
        (&mut meta.output_tokens, other.output_tokens),
        (&mut meta.cached_tokens, other.cached_tokens),
        (&mut meta.turns, other.turns),
    ] {
        if let Some(n) = extra {
            *total = Some(total.unwrap_or(0).saturating_add(n));
        }
    }
    if let Some(cost) = other.cost_usd {
        *meta.cost_usd.get_or_insert(0.) += cost;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::tests::{clean, finding, pr};
    use crate::reviewer::api_tools::split_diff;

    fn patch(path: &str, added: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1 @@\n+{added}\n"
        )
    }

    const HOVER: &str = "onMouseEnter(() => hideOn('Escape'))";
    const RETRY: &str = "if let Err(e) = client.post(url) { retry(e) }";

    fn fixture() -> (tempfile::TempDir, Plan) {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("commits.txt"), "a commit").unwrap();
        fs::write(d.path().join("merge_base.txt"), "abcdef").unwrap();
        let plan = Plan::select(
            split_diff(&patch("a.py", "try: retry(client.post(url, timeout=5))")),
            d.path(),
            d.path(),
        );
        assert_eq!(plan.0.len(), 1);
        (d, plan)
    }

    #[test]
    fn only_changed_runtime_code_triggers_a_bounded_recheck() {
        let tmp = tempfile::tempdir().unwrap();
        let select = |diff: &str| Plan::select(split_diff(diff), tmp.path(), tmp.path());
        for (path, line) in [
            ("component.test.tsx", HOVER),
            ("docs/demo.js", HOVER),
            ("tests/retry.rs", RETRY),
            ("sample.ts", "// onMouseEnter Escape"),
            ("src/tip.ts", "onMouseEnter(show)"),
            ("src/lib.rs", "client.post(url)"),
            (
                "src/lib.rs",
                "#[cfg(test)]\n+client.post(url).retry(timeout)",
            ),
            ("src/list.js", "const n = xs.reverse().length"),
            (
                "src/old.tsx",
                "show()\n-onMouseEnter(() => hideOn('Escape'))",
            ),
        ] {
            assert!(select(&patch(path, line)).0.is_empty(), "{path}");
        }
        let diff: String = (0..6)
            .map(|i| patch(&format!("src/f{i}.rs"), RETRY))
            .collect();
        let plan = select(&diff);
        assert_eq!(plan.0.len(), MAX_FILES);
        assert!(plan.0.iter().all(|(_, c)| *c == Case::RepeatedWrite));
        let large = format!("{RETRY}\n+{}", "a".repeat(MAX_BYTES / 2));
        let diff =
            patch("src/a.rs", &large) + &patch("src/b.rs", &large) + &patch("tip.tsx", HOVER);
        let plan = select(&diff);
        assert_eq!(plan.0.len(), 2);
        assert_eq!(plan.0[1].0.path, "tip.tsx");
        assert!(plan.0.iter().map(|(f, _)| f.text.len()).sum::<usize>() <= MAX_BYTES);
    }

    #[test]
    fn rust_test_bodies_outside_diff_context_do_not_supply_runtime_signals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let source = r#"fn configure() {
    options.insert(key, value);
}
#[cfg(test)]
mod tests {
    fn check() {
        let literal = "}"; // }
        let m = HashMap::new();
        assert!(m.get(key).is_none());
    }
}
#[test]
fn retry_test() {
    client.post(url).retry(timeout);
}
fn run() {
    client.post(url).retry(timeout);
}
"#;
        fs::write(root.join("lib.rs"), source).unwrap();
        let diff = "diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/lib.rs\n\
            @@ -1,0 +2 @@ fn configure() {\n+    options.insert(key, value);\n\
            @@ -5,2 +7,3 @@ fn check() {\n     let literal = \"}\"; // }\n-    old();\n\
            +    let m = HashMap::new();\n+    assert!(m.get(key).is_none());\n\
            @@ -10,0 +14 @@ fn retry_test() {\n+    client.post(url).retry(timeout);\n";
        let select = |diff| Plan::select(split_diff(diff), root, root);
        assert!(select(diff).0.is_empty());
        let full =
            format!("{diff}@@ -12,0 +17 @@ fn run() {{\n+    client.post(url).retry(timeout);\n");
        assert_eq!(select(&full).0[0].1, Case::RepeatedWrite);
        // An incremental patch uses line numbers from the same head.
        fs::write(root.join(review::INCREMENTAL_PATCH), diff).unwrap();
        fs::write(root.join(review::INCREMENTAL_FILES), "lib.rs").unwrap();
        assert!(review::Previous {
            sha: "previous".into(),
            ..Default::default()
        }
        .write(root));
        assert!(select(&full).0.is_empty());
    }

    #[test]
    fn incremental_recheck_uses_new_signals_with_the_full_selected_file() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = tmp.path();
        let full = patch("a.tsx", HOVER)
            + &patch("b.tsx", &format!("{HOVER}\n+priorContext()"))
            + &patch("other.rs", RETRY);
        let delta = patch("a.tsx", "label = 'title'") + &patch("b.tsx", HOVER);
        fs::write(ctx.join(review::INCREMENTAL_PATCH), delta).unwrap();
        fs::write(ctx.join(review::INCREMENTAL_FILES), "a.tsx\nb.tsx").unwrap();
        assert!(review::Previous {
            sha: "previous".into(),
            ..Default::default()
        }
        .write(ctx));
        let plan = Plan::select(split_diff(&full), ctx, ctx);
        assert_eq!(plan.0.len(), 1);
        assert_eq!(plan.0[0].0.path, "b.tsx");
        assert!(plan.0[0].0.text.contains("priorContext"));
        fs::write(ctx.join(review::INCREMENTAL_FILES), "bad-path").unwrap();
        assert_eq!(Plan::select(split_diff(&full), ctx, ctx).0.len(), 3);
    }

    #[test]
    fn evidence_must_cover_every_target_and_reference_the_actual_diff() {
        let (tmp, plan) = fixture();
        let mut v = clean();
        for bad in [
            "a.py:1",
            "a.py:1 -> ok",
            "src/a.py:1 retry -> guarded",
            "a.py:2 retry -> guarded",
            "a.py:1 retry ->",
            "a.py:1x retry -> guarded",
        ] {
            v.summary = bad.into();
            assert!(plan.validate(&v).is_err(), "{bad}");
        }
        v.summary = "- `a.py:1` 重试 → 由唯一键去重".into();
        plan.validate(&v).unwrap();
        let two = Plan::select(
            split_diff(&(patch("a.py", RETRY) + &patch("tip.tsx", HOVER))),
            tmp.path(),
            tmp.path(),
        );
        assert!(two.validate(&v).is_err());
        v.summary
            .push_str("\ntip.tsx:1 hover -> window receives Escape");
        two.validate(&v).unwrap();
        v.findings.push(finding("high", true, 1));
        plan.validate(&v).unwrap();
        v.findings[0].verification.clear();
        assert!(plan.validate(&v).is_err());
        v.findings[0].verification = "checked".into();
        v.findings[0].issue_id = "old".into();
        assert!(plan.validate(&v).is_err());
        v.findings[0].issue_id.clear();
        v.findings[0].path = "b.py".into();
        assert!(plan.validate(&v).is_err());
    }

    #[test]
    fn recheck_does_not_retry_or_clear_an_existing_hold() {
        let (tmp, plan) = fixture();
        for i in 0..6 {
            let mut v = clean();
            match i {
                0 => v.approve_recommended = false,
                1 => v.meta.no_approve = true,
                2 => v.meta.unseen.push("other.rs".into()),
                3 => v.meta.unseen_minor.push("x.lock".into()),
                4 => v.unable_reason = "unknown".into(),
                _ => v.findings.push(finding("high", true, 1)),
            }
            let expected = v.clone();
            plan.run(
                &Config::default(),
                &pr("a"),
                tmp.path(),
                Instant::now(),
                &mut v,
                |_, _| panic!(),
            )
            .unwrap();
            assert_eq!(v, expected);
        }
    }

    #[test]
    fn incomplete_recheck_preserves_findings_and_never_publishes_transport_details() {
        let (tmp, plan) = fixture();
        let mut cfg = Config::default();
        cfg.approve.mode = "auto".into();
        cfg.review.recheck_timeout_seconds = 45;
        let p = pr("alice");
        for i in 0..4 {
            let mut v = clean();
            v.findings.push(finding("low", true, 1));
            cfg.review.timeout_min = if i == 0 { 0.1 } else { 25. };
            plan.run(
                &cfg,
                &p,
                tmp.path(),
                Instant::now(),
                &mut v,
                |limited, _| {
                    assert!(limited.review.timeout_min > 0.5 && limited.review.timeout_min <= 0.75);
                    match i {
                        0 => panic!("no budget"),
                        1 => anyhow::bail!("private-key"),
                        2 => Ok(clean()),
                        _ => anyhow::bail!(super::super::CoverageFailure("private-key".into())),
                    }
                },
            )
            .unwrap();
            assert_eq!(v.findings.len(), 1);
            assert!(!v.approve_recommended && v.unable_reason.contains("a.py"));
            assert!(!format!("{v:?}").contains("private-key"));
            let (event, reasons) = review::decide(&cfg, &p, &v, "success", "me");
            assert_eq!(event, "COMMENT");
            assert!(reasons[0].starts_with("unable:"));
            assert!(!reasons.iter().any(|r| r == "model_not_recommended"));
            assert_eq!(v.summary.contains("15"), i == 0);
            assert_eq!(!v.meta.unseen.is_empty(), i == 3);
            assert_eq!(v.meta.partial_usage, i == 1 || i == 3);
        }
    }

    #[test]
    fn verified_trace_adds_usage_and_preserves_approval_and_original_context() {
        let (tmp, plan) = fixture();
        let mut v = clean();
        v.meta.input_tokens = Some(12);
        v.meta.output_tokens = Some(5);
        v.meta.cost_usd = Some(0.1);
        let mut cfg = Config::default();
        cfg.review.timeout_min = 1.;
        plan.run(
            &cfg,
            &pr("a"),
            tmp.path(),
            Instant::now(),
            &mut v,
            |limited, ctx| {
                assert!(limited.review.timeout_min > 0.5 && limited.review.timeout_min <= 1.);
                assert!(!ctx.join("previous.json").exists());
                let input = super::super::coverage::FileReview::prepare(ctx, false)?;
                let mut out = clean();
                out.coverage = fs::read_to_string(ctx.join("review-input.patch"))?
                    .lines()
                    .filter_map(|s| {
                        s.strip_prefix("[NOD-READ ")?
                            .strip_suffix(']')
                            .map(str::to_owned)
                    })
                    .collect();
                input.verify(&mut out)?;
                out.summary = "a.py:1 retry -> unique index rejects duplicate".into();
                out.meta.input_tokens = Some(3);
                out.meta.cost_usd = Some(0.15);
                Ok(out)
            },
        )
        .unwrap();
        assert!(v.approve_recommended && v.summary.contains("a.py:1"));
        assert_eq!(v.meta.input_tokens, Some(15));
        assert!(v.meta.partial_usage);
        assert_eq!(v.meta.cost_usd, Some(0.25));
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }

    #[test]
    fn stronger_recheck_keeps_the_previous_issue_id_and_cannot_be_overruled() {
        let (tmp, plan) = fixture();
        let mut v = clean();
        let mut old = finding("low", true, 1);
        old.issue_id = "old".into();
        old.status = "still_open".into();
        v.findings.push(old);
        plan.run(
            &Config::default(),
            &pr("a"),
            tmp.path(),
            Instant::now(),
            &mut v,
            |_, _| {
                let mut out = clean();
                out.findings.push(finding("high", true, 1));
                Ok(out)
            },
        )
        .unwrap();
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.findings[0].issue_id, "old");
        assert_eq!(v.findings[0].severity, "high");
        assert_eq!(v.findings[0].status, "still_open");
        assert!(!v.approve_recommended);
    }

    #[cfg(feature = "review-bench")]
    #[test]
    #[ignore = "requires historical PR commits in the local clone"]
    fn historical_recheck_targets() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/review_bench/cases.json")).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        for (key, expected) in [
            (
                "pr2_0",
                vec![
                    ("ui/derive.ts", Case::Intermediate),
                    ("ui/pages/reviews.tsx", Case::MissingObservation),
                ],
            ),
            ("pr7_0", vec![("ui/ui.tsx", Case::Focus)]),
            (
                "pr10_0",
                vec![("src-tauri/src/forge/mod.rs", Case::Identity)],
            ),
        ] {
            let case = &cases[key];
            let patch = super::super::git(
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "-U8",
                    case["base"].as_str().unwrap(),
                    case["head"].as_str().unwrap(),
                    "--",
                ],
                root,
                60,
                None,
            )
            .unwrap();
            // Supply the original head for Rust targets so the selector sees
            // the actual test scopes, independent of the current checkout.
            for (path, _) in &expected {
                if path.ends_with(".rs") {
                    let object = format!("{}:{path}", case["head"].as_str().unwrap());
                    let source = super::super::git(&["show", &object], root, 60, None).unwrap();
                    let target = tmp.path().join(path);
                    fs::create_dir_all(target.parent().unwrap()).unwrap();
                    fs::write(target, source).unwrap();
                }
            }
            let plan = Plan::select(split_diff(&patch), tmp.path(), tmp.path());
            let selected: Vec<_> = plan.0.iter().map(|(f, c)| (f.path.as_str(), *c)).collect();
            println!("{key}: {selected:?}");
            for pair in expected {
                assert!(selected.contains(&pair), "{key}: missing {pair:?}");
            }
        }
    }
}
