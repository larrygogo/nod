//! Bounded, local caller search. The evidence is the numbered source around
//! each candidate, never just the occurrence of a name in search results.
use super::api_tools::{is_low_value, is_secondary_path, FileDiff, Tools};
use crate::config::{Callers, Config};
use crate::review::Verdict;
use crate::review_task::{Inputs, Window};
use regex_lite::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

const SOURCE_LIMIT: usize = 32 * 1024 * 1024;
const MAX_INPUT: usize = 24 * 1024;
const MAX_SITES: usize = 512;
const MAX_FILES: usize = 8192;

#[derive(Default)]
pub(super) struct Audit {
    pub windows: Arc<Vec<Window>>,
    symbols: BTreeSet<String>,
    sites: BTreeSet<(String, usize)>,
    gaps: BTreeSet<String>,
}

fn supported(path: &str) -> bool {
    matches!(
        path.rsplit('.').next(),
        Some("rs" | "go" | "py" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts")
    )
}

fn production(path: &str) -> bool {
    !is_secondary_path(path) && !is_low_value(path) && !path.ends_with(".d.ts")
}

fn declarations() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(
        r"^(?:(?:export|default|async|unsafe|extern|const|public|static|abstract|declare|pub(?:\([^)]*\))?)\s+)*(?:fn|def|class|function\s*\*?|func(?:\s+\([^)]*\))?|(?:const|let|var))\s+([A-Za-z_$][A-Za-z0-9_$]*)"
    ).unwrap())
}

fn declaration(line: &str) -> Option<&str> {
    declarations()
        .captures(line.trim_start())?
        .get(1)
        .map(|m| m.as_str())
}

fn public(path: &str, code: &str, name: &str) -> bool {
    match path.rsplit('.').next() {
        Some("rs") => code.starts_with("pub"),
        Some("go") => name.starts_with(char::is_uppercase),
        Some("py") => !name.starts_with('_'),
        _ => code.starts_with("export") || code.starts_with("public"),
    }
}

// A parameter edit can leave the declaration line outside the hunk.
fn multiline_signatures(path: &str, source: &str, changed: &BTreeSet<usize>, audit: &mut Audit) {
    let mut signature = None;
    let mut depth = 0_i32;
    for (i, raw) in source.lines().enumerate() {
        let line = raw.trim_start();
        if let Some(name) =
            declaration(line).filter(|s| public(path, line, s) && !s.starts_with("test_"))
        {
            signature = Some(name);
            depth = 0;
        }
        if let Some(name) = signature {
            if changed.contains(&(i + 1)) {
                audit.symbols.insert(name.into());
            }
            for b in line.bytes() {
                match b {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
            }
            if depth <= 0 {
                signature = None;
            }
        }
    }
}

fn changed_sites(f: &FileDiff, audit: &mut Audit) -> BTreeSet<usize> {
    let mut lines = BTreeSet::new();
    let mut cursor = None;
    for raw in f.text.lines() {
        if let Some(hunk) = raw.strip_prefix("@@ -") {
            cursor = hunk
                .split_once(" +")
                .and_then(|(_, s)| s.split([',', ' ']).next()?.parse::<usize>().ok());
            continue;
        }
        let Some(n) = cursor else { continue };
        if raw.starts_with(['+', ' ']) {
            cursor = n.checked_add(1);
        }
        if !raw.starts_with(['+', '-']) {
            continue;
        }
        lines.insert(n.max(1));
        let code = raw[1..].trim_start();
        if let Some(name) = declaration(code) {
            if code.starts_with("let ")
                || code.starts_with("var ")
                || code.starts_with("const ") && !code.contains("=>")
            {
                continue;
            }
            let private_new = raw.starts_with('+') && !public(&f.path, code, name);
            if !private_new && !name.starts_with("test_") {
                audit.symbols.insert(name.to_string());
            }
        } else if code.starts_with("export ")
            || code.starts_with("pub fn ")
            || code.starts_with("def ")
            || code.starts_with("func ")
        {
            audit.gaps.insert(format!("{}:{n}", f.path));
        }
    }
    lines
}

/// Mask quoted data and comments before looking for direct calls. This is
/// deliberately limited to lexical references, including receivers.
fn code_only(line: &str, python: bool, block: &mut bool) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    let mut quote = None;
    while let Some(c) = chars.next() {
        if *block {
            if c == '*' && chars.next_if_eq(&'/').is_some() {
                *block = false;
                out.push(' ');
            }
        } else if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
        } else if (python && c == '#') || (!python && c == '/' && chars.peek() == Some(&'/')) {
            break;
        } else if !python && c == '/' && chars.next_if_eq(&'*').is_some() {
            *block = true;
        } else if matches!(c, '\'' | '"' | '\u{60}') {
            quote = Some(c);
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

/// Keep all production call sites. Only overlapping windows are combined,
/// so two uses of one symbol with different preconditions stay visible.
fn search(audit: &mut Audit, tools: &Tools, paths: &str, cfg: &Config, key: &str) {
    let mut scanned = 0;
    let mut bytes = 0;
    let mut unresolved = BTreeSet::new();
    for path in paths
        .split_terminator('\0')
        .filter(|p| production(p) && supported(p))
    {
        scanned += 1;
        if scanned > MAX_FILES
            || bytes > SOURCE_LIMIT
            || crate::util::stop_requested(key)
            || cfg.task.as_ref().is_some_and(|t| t.remaining().is_err())
        {
            audit.gaps.insert(format!("… {path}"));
            break;
        }
        let Some(body) = tools.small_source(path) else {
            audit.gaps.insert(path.into());
            continue;
        };
        bytes += body.len();
        if bytes > SOURCE_LIMIT {
            audit.gaps.insert(format!("… {path}"));
            break;
        }
        if !audit.symbols.iter().any(|name| body.contains(name)) {
            continue;
        }
        let tests = path
            .ends_with(".rs")
            .then(|| super::recheck::rust_test_lines(&body))
            .flatten();
        let mut block = false;
        for (i, line) in body.lines().enumerate() {
            let clean = code_only(line, path.ends_with(".py"), &mut block);
            if tests.as_ref().and_then(|ts| ts.get(i + 1)) == Some(&true)
                || !audit.symbols.iter().any(|name| clean.contains(name))
            {
                continue;
            }
            let clean = clean.trim_start();
            let declared = declarations()
                .captures(clean)
                .and_then(|m| m.get(1))
                .map(|m| m.start());
            let is_ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
            for (at, _) in clean.match_indices(is_ident) {
                if clean[..at].ends_with(is_ident) {
                    continue;
                }
                let token = clean[at..]
                    .split(|c: char| !is_ident(c))
                    .next()
                    .unwrap_or_default();
                if !audit.symbols.contains(token) {
                    continue;
                }
                let rest = clean[at + token.len()..].trim_start();
                let before = clean[..at].trim();
                if declared == Some(at) {
                    continue;
                }
                if rest.starts_with('(') || rest.starts_with("?.(") || rest.starts_with("::<") {
                    if audit.sites.len() >= MAX_SITES {
                        audit.gaps.insert(format!("… {path}:{}", i + 1));
                        return;
                    }
                    audit.sites.insert((path.into(), i + 1));
                } else if rest.starts_with("as ")
                    || !(before.starts_with("import ") || before.starts_with("use "))
                {
                    unresolved.insert(format!("{path}:{}", i + 1));
                    if unresolved.len() >= MAX_SITES {
                        audit.gaps.extend(unresolved);
                        return;
                    }
                }
            }
        }
    }
    audit.gaps.extend(unresolved);
}

fn intervals(mut points: Vec<usize>, lines: usize, around: usize) -> Vec<(usize, usize)> {
    points.sort_unstable();
    let mut ranges: Vec<(usize, usize)> = vec![];
    for n in points {
        if lines == 0 {
            break;
        }
        let n = n.clamp(1, lines);
        let start = n.saturating_sub(around).max(1);
        let end = n.saturating_add(around).min(lines);
        if let Some(prev) = ranges.last_mut().filter(|(_, last)| start <= *last + 1) {
            prev.1 = end.max(prev.1);
        } else {
            ranges.push((start, end));
        }
    }
    ranges
}

impl Audit {
    pub fn prepare(cfg: &Config, wt: &Path, files: &[FileDiff], key: &str) -> Self {
        let policy = &cfg.review.orchestration;
        let mut audit = Self::default();
        if policy.callers == Callers::Off {
            return audit;
        }
        let tools = Tools::new(wt, vec![], 0);
        let mut anchors: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for f in files.iter().filter(|f| production(&f.path)) {
            if !supported(&f.path) {
                if !matches!(
                    f.path.rsplit('.').next(),
                    Some("json" | "toml" | "yaml" | "yml" | "css" | "scss" | "svg" | "lock")
                ) {
                    audit.gaps.insert(f.path.clone());
                }
                continue;
            }
            let lines = changed_sites(f, &mut audit);
            // For deletion the base-side lines are already in the full patch.
            if !lines.is_empty() && !f.text.lines().any(|s| s == "+++ /dev/null") {
                if let Some(body) = tools.small_source(&f.path) {
                    multiline_signatures(&f.path, &body, &lines, &mut audit);
                }
                anchors.insert(f.path.clone(), lines);
            }
        }
        if audit.symbols.len() > 64 {
            audit.gaps.insert("… >64".into());
        } else if !audit.symbols.is_empty() {
            match super::git(&["ls-files", "--cached", "-z", "--"], wt, 10, None) {
                Ok(paths) if paths.ends_with('\0') && !paths.contains('\u{fffd}') => {
                    search(&mut audit, &tools, &paths, cfg, key)
                }
                _ => {
                    audit.gaps.insert("git ls-files".into());
                }
            }
        }
        for (path, line) in &audit.sites {
            anchors.entry(path.clone()).or_default().insert(*line);
        }
        let mut room = MAX_INPUT;
        let mut windows = Vec::new();
        for (path, points) in anchors {
            let Some(body) = tools.small_source(&path) else {
                audit.gaps.insert(path);
                continue;
            };
            let mut offsets = vec![0];
            for s in body.split_inclusive('\n') {
                offsets.push(offsets.last().unwrap() + s.len());
            }
            for (first, last) in intervals(
                points.into_iter().collect(),
                offsets.len() - 1,
                policy.context_lines as usize,
            ) {
                let start = offsets[first - 1];
                let text = &body[start..offsets[last]];
                let caller = audit
                    .sites
                    .range((path.clone(), first)..=(path.clone(), last))
                    .next()
                    .is_some();
                let w = Window {
                    path: path.clone(),
                    first,
                    last,
                    start,
                    caller,
                    text: text.into(),
                };
                if w.render().len() > room
                    || !crate::review::find_secrets(&serde_json::json!({"body":text})).is_empty()
                {
                    audit.gaps.insert(format!("{path}:{first}-{last}"));
                    continue;
                }
                room -= w.render().len();
                windows.push(w);
            }
        }
        if policy.callers != Callers::Observe {
            audit.windows = Arc::new(windows);
        }
        audit
    }

    pub fn finish(&self, cfg: &Config, v: &mut Verdict) {
        let mode = cfg.review.orchestration.callers;
        if mode == Callers::Off {
            return;
        }
        let en = cfg.language == "en";
        let mut gaps = self.gaps.clone();
        if !self.windows.is_empty()
            && cfg
                .inputs
                .as_ref()
                .is_none_or(|x| x.delivered.get().is_none())
        {
            for w in self.windows.iter() {
                gaps.insert(format!("{}:{}-{}", w.path, w.first, w.last));
            }
        }
        let n = self.sites.len();
        let count = self.symbols.len();
        let seen = self.windows.len();
        let mut msg = match (en, mode == Callers::Observe) {
            (true, true) => format!("Local scan only · Symbols {count} · Candidate calls {n}"),
            (false, true) => format!("仅本地观察 · {count} 个符号 · {n} 处候选调用"),
            (true, false) => format!(
                "Caller check · Symbols {count} · Candidate calls {n} · Source windows {seen}"
            ),
            (false, false) => {
                format!("调用方核验 · {count} 个符号 · {n} 处候选调用 · {seen} 段源码")
            }
        };
        if !self.sites.is_empty() {
            let locations = self
                .sites
                .iter()
                .take(4)
                .map(|(p, n)| format!("{p}:{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            msg.push_str(&format!(" · {locations}"));
            if self.sites.len() > 4 {
                msg.push_str(" …");
            }
        }
        if !gaps.is_empty() {
            msg.push_str(if en {
                " · Unverified "
            } else {
                " · 待核对 "
            });
            msg.push_str(&gaps.iter().take(5).cloned().collect::<Vec<_>>().join(", "));
            if gaps.len() > 5 {
                msg.push_str(&format!(" … ({})", gaps.len()));
            }
            if mode == Callers::Required {
                v.require_manual(msg.clone());
            }
        }
        v.meta.checks.push(msg);
    }
    pub fn inputs(&self) -> Arc<Inputs> {
        Arc::new(Inputs {
            windows: self.windows.clone(),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{api_tools::split_diff, coverage::FileReview};
    use super::*;
    use crate::review::tests::clean;
    use std::fs;

    const PATCH:&str="diff --git a/core.ts b/core.ts\n--- a/core.ts\n+++ b/core.ts\n@@ -1 +1 @@\n-export function oldFee(cents: number) {}\n+export function fee(amount: number) {}\n";

    fn repo() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path();
        super::super::git(&["init", "-q", "--template="], wt, 10, None).unwrap();
        for (path, body) in [
            ("core.ts", "export function fee(amount: number) {}\n"),
            (
                "pay.ts",
                "// fee(ignored)\nconst note='fee(ignored)';\nconst x=fee(12);\n",
            ),
            ("history.ts", "oldFee(100);\n/* oldFee(x) */\n"),
            ("refund.ts", "if (refunded) fee(-12);\n"),
            ("bill.test.ts", "fee(0); oldFee(0);\n"),
        ] {
            fs::write(wt.join(path), body).unwrap();
        }
        super::super::git(&["add", "-f", "."], wt, 10, None).unwrap();
        let mut cfg = Config::default();
        cfg.review.orchestration.callers = Callers::Required;
        (dir, cfg)
    }

    #[test]
    fn clips_each_edge_and_unions_overlapping_windows() {
        assert_eq!(
            intervals(vec![1, 50, 51, 92, 100], 100, 4),
            [(1, 5), (46, 55), (88, 100)]
        );
        assert_eq!(intervals(vec![0, usize::MAX], 1, 20), [(1, 1)]);
        assert!(intervals(vec![1], 0, 20).is_empty());
    }

    #[test]
    fn discovers_both_names_and_all_production_calls_but_not_tests_or_comments() {
        let (repo, mut cfg) = repo();
        let audit = Audit::prepare(&cfg, repo.path(), &split_diff(PATCH), "caller-test");
        assert_eq!(
            audit.symbols,
            BTreeSet::from(["oldFee".into(), "fee".into()])
        );
        assert_eq!(
            audit.sites,
            BTreeSet::from([
                ("pay.ts".into(), 3),
                ("refund.ts".into(), 1),
                ("history.ts".into(), 1)
            ])
        );
        assert!(audit.gaps.is_empty(), "{:?}", audit.gaps);
        assert_eq!(audit.windows.len(), 4);
        cfg.inputs = Some(audit.inputs());
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(v.meta.has_coverage_gap());
        assert!(v.unable_reason.contains("pay.ts:1-3"));
        cfg.inputs.as_ref().unwrap().confirm(None).unwrap();
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(v.approve_recommended && !v.partial());
    }

    #[test]
    fn file_engine_must_return_every_caller_marker_not_just_patch_markers() {
        let (repo, mut cfg) = repo();
        let audit = Audit::prepare(&cfg, repo.path(), &split_diff(PATCH), "caller-file");
        let ctx = tempfile::tempdir().unwrap();
        fs::write(ctx.path().join("diff.patch"), PATCH).unwrap();
        fs::write(ctx.path().join("changed-files.z"), "core.ts\0").unwrap();
        for skip in [true, false] {
            cfg.inputs = Some(audit.inputs());
            let input = FileReview::prepare_for(ctx.path(), &cfg).unwrap();
            let body = fs::read_to_string(ctx.path().join("review-input.patch")).unwrap();
            assert!(body.contains("fee(-12)") && body.contains("oldFee(100)"));
            let mut v = clean();
            v.coverage = body
                .lines()
                .filter_map(|line| {
                    line.strip_prefix("[NOD-READ ")?
                        .strip_suffix(']')
                        .map(String::from)
                })
                .collect();
            assert_eq!(v.coverage.len(), 5);
            if skip {
                v.coverage.pop();
            }
            input.verify_for(&cfg, &mut v).unwrap();
            audit.finish(&cfg, &mut v);
            assert_eq!(v.partial(), skip);
            assert_eq!(v.approve_recommended, !skip);
        }
    }

    #[test]
    fn partial_search_and_unsupported_language_hold_only_required_mode() {
        let (repo, mut cfg) = repo();
        fs::remove_file(repo.path().join("history.ts")).unwrap();
        let mut files = split_diff(PATCH);
        files.push(FileDiff {
            path: "unknown.sc".into(),
            text: "+class Foo".into(),
        });
        for mode in [Callers::Observe, Callers::On, Callers::Required] {
            cfg.review.orchestration.callers = mode;
            let audit = Audit::prepare(&cfg, repo.path(), &files, "caller-partial");
            assert_eq!(audit.windows.is_empty(), mode == Callers::Observe);
            cfg.inputs = Some(audit.inputs());
            cfg.inputs.as_ref().unwrap().confirm(None).unwrap();
            let mut v = clean();
            audit.finish(&cfg, &mut v);
            assert!(v.meta.checks[0].contains("unknown.sc"));
            assert!(v.meta.checks[0].contains("history.ts"));
            assert_eq!(v.partial(), mode == Callers::Required);
        }
    }

    #[test]
    fn recognizes_public_declarations_and_skips_new_private_helpers() {
        let mut multi = Audit::default();
        multiline_signatures(
            "f.rs",
            "pub fn fee(\n  cents: u32,\n) {}\n",
            &BTreeSet::from([2]),
            &mut multi,
        );
        assert!(multi.symbols.contains("fee"));
        for (path, decl) in [
            ("f.rs", "pub async fn fee(a: u32) {}"),
            ("f.py", "async def fee(a):"),
            ("f.go", "func (s *Svc) Fee(a int) {}"),
            ("f.js", "export const fee = () => 1;"),
        ] {
            let f = FileDiff {
                path: path.into(),
                text: format!("@@ -0,0 +1 @@\n+{decl}\n"),
            };
            let mut audit = Audit::default();
            changed_sites(&f, &mut audit);
            assert!(
                audit.symbols.iter().any(|s| s.eq_ignore_ascii_case("fee")),
                "{decl}"
            );
        }
        let f = FileDiff {
            path: "foo.rs".into(),
            text: "@@ -1 +1 @@\n-let old = 1;\n+fn helper() {}\n".into(),
        };
        let mut audit = Audit::default();
        changed_sites(&f, &mut audit);
        assert!(audit.symbols.is_empty());
    }
}
