//! The list of files comes from Git independently of the patch parser. File-based
//! reviewers also return the markers in their per-attempt copy of the patch.
use super::api_tools::{opaque_section, split_diff, FileDiff};
use crate::review::{CoverageFailure, Verdict};
use crate::review_context::{Read, Source};
use crate::util::digest;
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io::{BufWriter, Write};
use std::path::Path;

pub(crate) const MANIFEST: &str = "changed-files.z";
const INPUT: &str = "review-input.patch";

fn check(patch: &str, names: &str) -> Result<Vec<FileDiff>> {
    let files = split_diff(patch);
    let expected: BTreeSet<_> = names.split_terminator('\0').collect();
    let actual: BTreeSet<_> = files.iter().map(|f| f.path.as_str()).collect();
    ensure!(
        names.is_empty() || names.ends_with('\0'),
        "truncated Git file list"
    );
    ensure!(
        patch.is_empty() || patch.starts_with("diff --git "),
        "invalid Git patch header"
    );
    ensure!(
        actual == expected && !expected.contains("") && !names.contains('\u{fffd}'),
        "Git patch does not match changed files ({} expected, {} parsed, first difference: {:?})",
        expected.len(),
        actual.len(),
        expected.symmetric_difference(&actual).next()
    );
    Ok(files)
}

/// Use the same rename and submodule settings for the independent list and patch.
/// A user's global color, prefix or external diff settings must not affect parsing.
pub(super) fn generate(
    wt: &Path,
    ctx: &Path,
    base: &str,
    env: Option<&HashMap<String, String>>,
    incremental: bool,
) -> Result<Vec<FileDiff>> {
    let diff = |flags: &[&str]| {
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--ignore-submodules=none",
            "--submodule=short",
            "--find-renames",
        ];
        args.extend_from_slice(flags);
        args.extend([base, "HEAD", "--"]);
        super::git(&args, wt, 600, env)
    };
    let names = diff(&["--name-only", "-z"])?;
    let patch = diff(&["--patch", "-U8"])?;
    let files = check(&patch, &names)?;
    if !incremental {
        ensure!(!files.is_empty(), "Git found no changed files to review");
        fs::write(ctx.join(MANIFEST), names)?;
        fs::write(ctx.join("diff.patch"), patch)?;
    }
    Ok(files)
}

pub(crate) fn load(ctx: &Path) -> Result<Vec<FileDiff>> {
    let patch = fs::read_to_string(ctx.join("diff.patch")).context("cannot read diff.patch")?;
    let names = fs::read_to_string(ctx.join(MANIFEST)).context("cannot read Git file list")?;
    ensure!(!names.is_empty(), "no changed files to review");
    check(&patch, &names)
}

/// A stable description of the verified Git input, independent of pagination.
pub(crate) fn patch_manifest(ctx: &Path) -> Result<String> {
    let mut files = load(ctx)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let manifest: Vec<_> = files
        .into_iter()
        .map(|f| {
            serde_json::json!({
                "path": f.path, "bytes": f.text.len(),
                "sha256": digest(&f.text)
            })
        })
        .collect();
    Ok(serde_json::to_string(&manifest)?)
}

/// An absent manifest cannot imply that the last review saw every file.
/// Degrade to a full review if the two incremental inputs disagree.
pub(super) fn incremental_files(ctx: &Path) -> Option<Vec<FileDiff>> {
    let patch = fs::read_to_string(ctx.join(crate::review::INCREMENTAL_PATCH)).ok()?;
    let list = fs::read_to_string(ctx.join(crate::review::INCREMENTAL_FILES)).ok()?;
    let names: String = list.lines().map(|s| format!("{s}\0")).collect();
    check(&patch, &names).ok()
}

pub(super) fn valid_increment(ctx: &Path) -> bool {
    incremental_files(ctx).is_some()
}

pub(super) fn opaque_reason(paths: &[String], en: bool) -> String {
    let listed = paths
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    crate::i18n::tf(
        if en { "en" } else { "zh-CN" },
        "review.opaque",
        &[("count", &paths.len().to_string()), ("files", &listed)],
    )
}

/// A binary marker describes a change without showing its contents. Keep the
/// text review available, but never certify this round or reuse it as a baseline.
pub(super) fn mark_opaque(v: &mut Verdict, paths: Vec<String>, en: bool) {
    if paths.is_empty() {
        return;
    }
    let reason = opaque_reason(&paths, en);
    v.unable_reason = format!("{reason}\n{}", v.unable_reason)
        .trim_end()
        .to_owned();
    v.approve_recommended = false;
    v.meta.unseen = paths;
}

/// The pages of one diff, each at most `size` bytes: cut at line ends, and a longer line is cut into pieces of its
/// own (at character boundaries), so no page is ever shortened on the way to the model.
pub(super) fn pages(text: &str, size: usize) -> Vec<&str> {
    let size = size.max(4);
    let mut out = vec![];
    let mut start = 0;
    let mut end = 0;
    for l in text.split_inclusive('\n') {
        if end > start && end - start + l.len() > size {
            out.push(&text[start..end]);
            start = end;
        }
        end += l.len();
        while end - start > size {
            let mut cut = start + size;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push(&text[start..cut]);
            start = cut;
        }
    }
    if end > start || out.is_empty() {
        out.push(&text[start..end]);
    }
    out
}

/// Per-attempt, half-open byte ranges in the original per-file patch.
/// Never add ranges from a different snapshot, agent or failed attempt.
#[derive(Default)]
pub(super) struct Intervals<'a> {
    by_file: HashMap<&'a str, Vec<(usize, usize)>>,
}

impl<'a> Intervals<'a> {
    pub(super) fn from_ranges(ranges: &'a [(String, usize, usize)]) -> Self {
        let mut result = Self::default();
        for (path, start, end) in ranges {
            result.add(path, *start, *end);
        }
        result
    }

    fn add(&mut self, path: &'a str, start: usize, end: usize) {
        self.by_file.entry(path).or_default().push((start, end));
    }

    pub(super) fn gaps(&self, path: &str, len: usize) -> Vec<std::ops::Range<usize>> {
        let mut received = self.by_file.get(path).cloned().unwrap_or_default();
        received.sort_unstable();
        let mut gaps = Vec::new();
        let mut cursor = 0;
        for (start, end) in received {
            // An impossible receipt cannot stand in for the tail of the file.
            if start >= end || end > len {
                continue;
            }
            if start > cursor {
                gaps.push(cursor..start);
            }
            cursor = cursor.max(end);
        }
        if cursor < len {
            gaps.push(cursor..len);
        }
        gaps
    }

    pub(super) fn partial_gaps(&self, files: &[FileDiff]) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for f in files
            .iter()
            .filter(|f| self.by_file.contains_key(f.path.as_str()))
        {
            let gaps = self.gaps(&f.path, f.text.len());
            if !gaps.is_empty() {
                out.insert(f.path.clone(), describe_gaps(&gaps));
            }
        }
        out
    }
}

fn describe_gaps(gaps: &[std::ops::Range<usize>]) -> String {
    let mut ranges = gaps
        .iter()
        .take(4)
        .map(|g| format!("[{}, {})", g.start, g.end))
        .collect::<Vec<_>>()
        .join(", ");
    if gaps.len() > 4 {
        ranges.push_str(", …");
    }
    format!("bytes {ranges}")
}

struct PageMarker {
    token: String,
    sha256: String,
    file: usize,
    start: usize,
    end: usize,
}

/// A fresh marker per file and per long section. These are acknowledgements
/// of the supplied input, not proof of the model's reasoning.
pub(super) struct FileReview {
    markers: Vec<PageMarker>,
    context_markers: HashSet<String>,
    recheck: bool,
    lengths: Vec<(String, usize)>,
    opaque: Vec<String>,
    en: bool,
}

impl FileReview {
    #[cfg(test)]
    pub(super) fn prepare(ctx: &Path, en: bool) -> Result<Self> {
        Self::prepare_for(
            ctx,
            &crate::config::Config {
                language: if en { "en" } else { "zh-CN" }.into(),
                ..Default::default()
            },
        )
    }

    pub(super) fn prepare_for(ctx: &Path, cfg: &crate::config::Config) -> Result<Self> {
        let en = cfg.language == "en";
        let files = load(ctx).map_err(CoverageFailure::from)?;
        let mut out = BufWriter::new(fs::File::create(ctx.join(INPUT))?);
        let mut markers = Vec::new();
        let mut lengths = Vec::new();
        let mut opaque = Vec::new();
        let random = RandomState::new();
        for f in files {
            if opaque_section(&f.text) {
                opaque.push(f.path.clone());
            }
            let file = lengths.len();
            lengths.push((f.path, f.text.len()));
            let mut start = 0;
            for page in pages(&f.text, super::api_tools::RESULT_MAX) {
                let token = format!("{:012x}", random.hash_one(markers.len()) >> 16);
                writeln!(out, "{page}\n[NOD-READ {token}]")?;
                let end = start + page.len();
                markers.push(PageMarker {
                    token,
                    sha256: digest(page),
                    file,
                    start,
                    end,
                });
                start = end;
            }
        }
        let mut context_markers = HashSet::new();
        if let Some(inputs) = cfg.inputs.as_ref().filter(|x| !x.windows.is_empty()) {
            writeln!(out, "{}", crate::review_context::Inputs::instruction(en))?;
            for (i, w) in inputs.windows.iter().enumerate() {
                let token = format!("{:012x}", random.hash_one(markers.len() + i) >> 16);
                writeln!(out, "{}\n[NOD-READ {token}]", w.render())?;
                context_markers.insert(token);
            }
        }
        out.flush()?;
        Ok(Self {
            markers,
            context_markers,
            recheck: ctx.join(crate::review::RECHECK).is_file(),
            lengths,
            opaque,
            en,
        })
    }

    #[cfg(test)]
    pub(super) fn verify(self, v: &mut Verdict) -> Result<()> {
        self.verify_for(&crate::config::Config::default(), v)
    }

    pub(super) fn verify_for(self, cfg: &crate::config::Config, v: &mut Verdict) -> Result<()> {
        let mut got = std::mem::take(&mut v.coverage);
        if !self.context_markers.is_empty() {
            let mut left = self.context_markers;
            got.retain(|token| !left.remove(token));
            if left.is_empty() {
                if let Some(inputs) = &cfg.inputs {
                    inputs
                        .confirm(cfg.task.as_deref())
                        .map_err(CoverageFailure::from)?;
                }
            }
        }
        let unique: HashSet<_> = got.iter().collect();
        let mut delivered = Intervals::default();
        let mut reads = Vec::new();
        for marker in &self.markers {
            if unique.contains(&marker.token) {
                let path = &self.lengths[marker.file].0;
                delivered.add(path, marker.start, marker.end);
                if cfg.task.is_some() && !self.opaque.contains(path) {
                    reads.push(Read {
                        path,
                        source: Source::Marker,
                        start: marker.start,
                        end: marker.end,
                        sha256: marker.sha256.clone(),
                    });
                }
            }
        }
        if let Some(task) = &cfg.task {
            task.record_reads(self.recheck, &reads)
                .map_err(CoverageFailure::from)?;
        }
        let missing: Vec<_> = self
            .lengths
            .iter()
            .filter_map(|(path, len)| {
                let gaps = delivered.gaps(path, *len);
                (!gaps.is_empty()).then(|| format!("{path} ({})", describe_gaps(&gaps)))
            })
            .take(12)
            .collect();
        ensure!(
            missing.is_empty() && got.len() == self.markers.len() && unique.len() == got.len(),
            CoverageFailure(format!(
                "incomplete review coverage ({} expected markers, {} returned), missing files: {}",
                self.markers.len(),
                got.len(),
                missing.join(", ")
            ))
        );
        mark_opaque(v, self.opaque, self.en);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::tests::clean;

    #[derive(Debug, Default)]
    struct CapturedReads(std::sync::Mutex<Vec<serde_json::Value>>);

    impl crate::review_context::TaskBudget for CapturedReads {
        fn remaining(&self) -> Result<std::time::Duration> {
            unreachable!()
        }
        fn select_engine(&self, _: &str, _: &str) -> Result<()> {
            unreachable!()
        }
        fn reserve(&self, _: std::time::Duration) -> Result<std::time::Duration> {
            unreachable!()
        }
        fn record_reads(&self, recheck: bool, reads: &[Read<'_>]) -> Result<()> {
            assert!(!recheck);
            self.0
                .lock()
                .unwrap()
                .extend(reads.iter().map(|r| serde_json::to_value(r).unwrap()));
            Ok(())
        }
    }

    #[test]
    fn patch_range_gaps_do_not_mix_attempts_or_credit_duplicates_and_invalid_offsets() {
        let first = Intervals::from_ranges(&[]);
        let missing = first.gaps("a", 20);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0], 0..20);
        let receipts = vec![
            ("a".to_owned(), 10, 16),
            ("a".into(), 0, 4),
            ("a".into(), 0, 4),
            ("a".into(), 12, 18),
            ("b".into(), 4, 10),
            ("a".into(), 4, 21),
            ("a".into(), 18, 10),
            ("a".into(), 18, 18),
        ];
        let a = Intervals::from_ranges(&receipts);
        assert_eq!(a.gaps("a", 20), [4..10, 18..20]);
        assert_eq!(a.gaps("b", 20), [0..4, 10..20]);
        let other = vec![("a".to_owned(), 4, 10), ("a".into(), 18, 20)];
        assert_eq!(Intervals::from_ranges(&other).gaps("a", 20), [0..4, 10..18]);
        let all = [receipts, other].concat();
        assert!(Intervals::from_ranges(&all).gaps("a", 20).is_empty());
    }

    #[test]
    fn missing_patch_bad_headers_and_equal_count_mismatches_are_rejected() {
        let d = tempfile::tempdir().unwrap();
        let ctx = d.path();
        fs::write(ctx.join(MANIFEST), "a.rs\0").unwrap();
        assert!(load(ctx).is_err());
        for patch in [
            "",
            "\x1b[1mdiff --git a/a.rs b/a.rs\n",
            "diff --git a/b.rs b/b.rs\n",
        ] {
            fs::write(ctx.join("diff.patch"), patch).unwrap();
            assert!(load(ctx).is_err());
        }
        assert!(check("diff --git a/a.rs b/a.rs\n", "a.rs\0b.rs\0").is_err());
    }

    #[test]
    fn git_color_and_prefix_settings_cannot_hide_changed_files() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path();
        let g = |args: &[&str]| super::super::git(args, wt, 60, None).unwrap();
        g(&["init", "-q"]);
        g(&["config", "color.diff", "always"]);
        g(&["config", "diff.noprefix", "true"]);
        let commit = || {
            g(&["add", "-A"]);
            g(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "test",
            ]);
        };
        fs::write(wt.join("old name.txt"), "rename this file\n").unwrap();
        fs::write(wt.join("gone.rs"), "-- deleted line\n").unwrap();
        commit();
        fs::rename(wt.join("old name.txt"), wt.join("新名字.txt")).unwrap();
        fs::remove_file(wt.join("gone.rs")).unwrap();
        fs::write(wt.join("logo.png"), b"\x89PNG\0\x01").unwrap();
        commit();
        let ctx = tempfile::tempdir().unwrap();
        generate(wt, ctx.path(), "HEAD^", None, false).unwrap();
        let files = load(ctx.path()).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["新名字.txt", "gone.rs", "logo.png"])
        );
        assert!(files.iter().all(|f| !f.text.contains('\x1b')));
        assert_eq!(files.iter().filter(|f| opaque_section(&f.text)).count(), 1);
    }

    #[test]
    fn file_review_requires_current_markers_for_every_file_and_page() {
        let d = tempfile::tempdir().unwrap();
        let ctx = d.path();
        fs::write(ctx.join(MANIFEST), "src/a.rs\0Cargo.lock\0").unwrap();
        fs::write(
            ctx.join("diff.patch"),
            format!(
                "diff --git a/src/a.rs b/src/a.rs\n+{}\ndiff --git a/Cargo.lock b/Cargo.lock\n+x\n",
                "汉".repeat(14000)
            ),
        )
        .unwrap();
        let prepare = || FileReview::prepare(ctx, true).unwrap();
        let read = || {
            fs::read_to_string(ctx.join(INPUT))
                .unwrap()
                .lines()
                .filter_map(|s| {
                    s.strip_prefix("[NOD-READ ")?
                        .strip_suffix(']')
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>()
        };
        let mut v = clean();
        assert!(prepare().verify(&mut v).is_err());
        let review = prepare();
        v.coverage = read();
        assert!(v.coverage.len() >= 4);
        v.coverage.remove(1);
        let missing = &review.markers[1];
        let location = format!("src/a.rs (bytes [{}, {}))", missing.start, missing.end);
        let receipts = std::sync::Arc::new(CapturedReads::default());
        let cfg = crate::config::Config {
            task: Some(receipts.clone()),
            ..Default::default()
        };
        let missing_start = missing.start;
        let acknowledged = v.coverage.len();
        let err = review.verify_for(&cfg, &mut v).unwrap_err();
        assert!(err.to_string().contains(&location), "{err}");
        let rows = receipts.0.lock().unwrap();
        assert_eq!(rows.len(), acknowledged);
        assert!(rows
            .iter()
            .all(|r| r["source"] == "marker" && r["sha256"].as_str().unwrap().len() == 64));
        assert!(!rows
            .iter()
            .any(|r| r["path"] == "src/a.rs" && r["start"] == missing_start));
        assert!(!rows.iter().any(|r| r.to_string().contains('汉')));
        drop(rows);
        let review = prepare();
        v.coverage = read();
        v.coverage.push(v.coverage[0].clone());
        assert!(review.verify(&mut v).is_err());
        v.coverage = read();
        assert!(
            prepare().verify(&mut v).is_err(),
            "markers cannot be reused"
        );
        let review = prepare();
        v.coverage = read();
        v.coverage.reverse();
        review.verify(&mut v).unwrap();
        assert!(v.coverage.is_empty());
    }

    #[test]
    fn audit_wrong_marker_types_are_coverage_failures_in_cli_verdicts() {
        let mut v = serde_json::to_value(clean()).unwrap();
        for invalid in [
            serde_json::json!(true),
            serde_json::json!(null),
            serde_json::json!([42]),
        ] {
            v["coverage"] = invalid;
            let err = super::super::verdict_from_text(&v.to_string()).unwrap_err();
            assert!(err.is::<CoverageFailure>(), "{err:#}");
        }
    }

    #[test]
    fn audit_mixed_opaque_patch_keeps_coverage_failure_when_text_engine_is_down() {
        use crate::reviewer::{Reviewer, Router, Workspace};
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let ctx = tmp.path();
        fs::write(ctx.join(MANIFEST), "a.rs\0asset.bin\0").unwrap();
        fs::write(ctx.join("diff.patch"), "diff --git a/a.rs b/a.rs\n+x\ndiff --git a/asset.bin b/asset.bin\nBinary files a/asset.bin and b/asset.bin differ\n").unwrap();
        let router = Router {
            ws: Arc::new(Workspace {
                root: ctx.into(),
                account: "test".into(),
                forge: Arc::new(crate::forge::gitea::Gitea::new(
                    "https://example.invalid",
                    "",
                )),
            }),
            platform: "Gitea",
            me: "bob".into(),
        };
        let mut cfg = crate::config::Config::default();
        cfg.review.engines = Some(vec![]);
        let mut p = crate::review::tests::pr("alice");
        p.number = 9519;
        let err = router
            .ask(&cfg, &p, ctx, ctx, "", &mut vec![], &|_, _| {})
            .unwrap_err();
        assert!(err.is::<CoverageFailure>(), "{err:#}");
        assert!(err.to_string().contains("asset.bin"));
    }

    #[test]
    fn failover_does_not_turn_an_unread_patch_into_a_clean_verdict() {
        use crate::config::Pick;
        let d = tempfile::tempdir().unwrap();
        let ctx = d.path();
        fs::write(ctx.join(MANIFEST), "a.rs\0").unwrap();
        fs::write(ctx.join("diff.patch"), "diff --git a/a.rs b/a.rs\n+x\n").unwrap();
        let picks = ["api", "codex", "claude"].map(|name| Pick {
            engine: name.into(),
            model: String::new(),
        });
        let mut failed = vec![];
        let result =
            super::super::with_failover("read-check", &picks, &mut failed, &|_, _| {}, |p| {
                if p.engine == "api" {
                    anyhow::bail!(CoverageFailure("not all files delivered".into()));
                }
                if p.engine == "claude" {
                    anyhow::bail!("unavailable");
                }
                let input = FileReview::prepare(ctx, true)?;
                let mut v = clean();
                input.verify(&mut v)?;
                Ok(v)
            });
        assert!(result.unwrap_err().is::<CoverageFailure>());
        assert_eq!(failed.len(), 3);
        assert!(failed[1].error.contains("a.rs"));
    }
}
