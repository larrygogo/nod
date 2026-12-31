//! Bounded, local caller search. The evidence is the numbered source around
//! each candidate, never just the occurrence of a name in search results.
use super::api_tools::{is_low_value, is_secondary_path, FileDiff, Tools};
use crate::config::{Callers, Config};
use crate::review::Verdict;
use crate::review_context::{Inputs, Window};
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
    local_bindings: BTreeSet<String>,
    // Empty owners mean a free function or an unresolved declaration.
    rust_owners: BTreeMap<String, BTreeSet<String>>,
    sites: BTreeSet<(String, usize)>,
    gaps: BTreeSet<String>,
    reduced_radius: Option<usize>,
}

fn language(path: &str) -> Option<&'static str> {
    match path.rsplit('.').next()? {
        "rs" => Some("rust"),
        "go" => Some("go"),
        "py" => Some("python"),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "astro" | "vue"
        | "svelte" => Some("js"),
        _ => None,
    }
}

// An executable script is called by path. Its shebang may be outside
// the changed hunk, so inspect the checked-out first line without running it.
fn shell_entrypoint(tools: &Tools, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.contains('.') && !name.ends_with(".sh") && !name.ends_with(".bash") {
        return false;
    }
    let Some(body) = tools.small_source(path) else {
        return false;
    };
    let Some(command) = body.lines().next().and_then(|s| s.strip_prefix("#!")) else {
        return false;
    };
    let mut words = command.split_whitespace();
    let interpreter = match words.next() {
        Some("/usr/bin/env" | "/bin/env") => words.next(),
        Some("/bin/sh" | "/bin/bash" | "/usr/bin/sh" | "/usr/bin/bash") => return true,
        _ => return false,
    };
    matches!(interpreter, Some("sh" | "bash"))
}

fn command_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Makefile" | "Dockerfile" | "Jenkinsfile" | "package.json"
    ) || matches!(
        name.rsplit_once('.'),
        Some((_, "yml" | "yaml" | "sh" | "bash"))
    ) || (!name.contains('.') && path.split('/').any(|p| p == "scripts" || p == "bin"))
}

// Variable lists declare nothing callable. `.envrc` and `.env.sh` are scripts.
fn env_file(name: &str) -> bool {
    let kind = name
        .strip_prefix(".env")
        .or_else(|| name.strip_prefix("env."))
        .map(|s| s.trim_start_matches('.'));
    name == ".env"
        || name.ends_with(".env")
        || (!name.starts_with(".envrc")
            && kind.is_some_and(|s| {
                s.split('.').all(|part| {
                    matches!(
                        part,
                        "example"
                            | "sample"
                            | "template"
                            | "dist"
                            | "defaults"
                            | "local"
                            | "dev"
                            | "development"
                            | "test"
                            | "staging"
                            | "prod"
                            | "production"
                    )
                })
            }))
}

fn declarative(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    env_file(&name)
        || name.ends_with(".toml.example")
        || name == "dockerfile"
        || name.starts_with("dockerfile-")
        || name.starts_with("dockerfile.")
        || matches!(
            name.rsplit('.').next(),
            Some(
                "json"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "css"
                    | "scss"
                    | "svg"
                    | "lock"
                    | "html"
                    | "htm"
                    | "sql"
                    | "proto"
                    | "dockerignore"
                    | "gitignore"
            )
        )
}

// A call inside a factory initializer (e.g. export const route = makeRoute(...))
// isn't the signature of an exported function. Keep arrow and function values.
fn callable(code: &str) -> bool {
    let line = code.strip_prefix("export ").unwrap_or(code).trim_start();
    if !line.starts_with("const ") && !line.starts_with("let ") && !line.starts_with("var ") {
        return true;
    }
    if line.starts_with("const fn ") {
        return true;
    }
    line.split_once('=').is_some_and(|(_, rhs)| {
        let rhs = rhs.trim_start();
        let rhs = rhs.strip_prefix("async ").unwrap_or(rhs).trim_start();
        rhs.starts_with("function")
            || rhs.starts_with('(')
            || rhs.starts_with('<')
            || rhs.contains("=>")
    })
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
        if let Some(name) = declaration(line)
            .filter(|s| callable(line) && public(path, line, s) && !s.starts_with("test_"))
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
            if !callable(code) {
                continue;
            }
            if name.starts_with("test_") {
                continue;
            }
            if public(&f.path, code, name) {
                audit.symbols.insert(name.to_string());
            } else if language(&f.path) == Some("js") {
                // A removed local binding has no cross-file callers unless
                // it is exported separately from its declaration.
                audit.local_bindings.insert(name.to_owned());
            } else if raw.starts_with('-') {
                // Preserve the conservative base-side search for other
                // languages, e.g. a package-private Go helper in another file.
                audit.symbols.insert(name.to_string());
            }
        } else if code.starts_with("export type ")
            || code.starts_with("export interface ")
            || (language(&f.path) == Some("js")
                && f.path
                    .rsplit_once('.')
                    .is_some_and(|(stem, _)| stem.ends_with(".config"))
                && code
                    .strip_prefix("export default ")
                    .and_then(|s| s.trim_start().strip_prefix("defineConfig("))
                    .is_some_and(|s| s.trim_start().starts_with('{')))
        {
            // Type exports and a configuration object's default export
            // don't declare functions. Other unknown exports still need review.
            continue;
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

fn separate_exports(audit: &mut Audit, body: &str) {
    if audit.local_bindings.is_empty() {
        return;
    }
    static EXPORT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let export = EXPORT.get_or_init(|| Regex::new(
        r"(?:\bexport\s+default\s+|\bexport\s*|\b(?:module\.)?exports(?:\.\w+)?\s*=\s*)(\{[^}]*\}|[A-Za-z_$][A-Za-z0-9_$]*)"
    ).unwrap());
    for item in export.captures_iter(body) {
        for token in item[1].split(|c: char| !c.is_alphanumeric() && !matches!(c, '$' | '_')) {
            if audit.local_bindings.contains(token) {
                audit.symbols.insert(token.to_owned());
            }
        }
    }
}

// Scope explicit Type::method references when the changed signature is
// inside a simple inherent impl. Unresolved declarations keep the broad
// search. Never infer the type of a value.method() receiver from its spelling.
fn rust_owners(body: &str, names: &BTreeSet<String>) -> BTreeMap<String, BTreeSet<String>> {
    use proc_macro2::{Delimiter, TokenStream, TokenTree};
    let mut owners = BTreeMap::<String, BTreeSet<String>>::new();
    let Ok(tokens) = body.parse::<TokenStream>() else {
        return owners;
    };
    let mut pending = vec![(tokens, None::<String>)];
    let mut unresolved = BTreeSet::new();
    while let Some((stream, owner)) = pending.pop() {
        let mut prev = String::new();
        let mut before = String::new();
        for token in stream {
            let mut current = String::new();
            match token {
                TokenTree::Ident(ident) => {
                    current = ident.to_string();
                    if prev == "fn" && names.contains(&current) {
                        if let Some(ty) = &owner {
                            owners
                                .entry(current.clone())
                                .or_default()
                                .insert(ty.clone());
                        } else {
                            unresolved.insert(current.clone());
                        }
                    }
                }
                TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                    let ty = (before == "impl" && !prev.is_empty()).then(|| prev.clone());
                    pending.push((group.stream(), ty));
                }
                _ => {}
            }
            before = prev;
            prev = current;
        }
    }
    owners.retain(|name, _| !unresolved.contains(name));
    owners
}

fn rust_aliases(source: &str) -> BTreeSet<&str> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bas\s+(\w+)\s*[,;}]|\btype\s+(\w+)\s*=").unwrap())
        .captures_iter(source)
        .filter_map(|m| m.get(1).or_else(|| m.get(2)).map(|v| v.as_str()))
        .collect()
}

fn unrelated_type(before: &str, owners: &BTreeSet<String>, aliases: &BTreeSet<&str>) -> bool {
    if owners.is_empty() {
        return false;
    }
    let Some(mut prefix) = before.strip_suffix("::").map(str::trim_end) else {
        // Associated functions cannot be called as free functions. Keep
        // method syntax and split lines where the path is on the line above.
        return !before.is_empty() && !before.ends_with('.');
    };
    // Skip the balanced type arguments in Map::<K, Vec<V>>::new().
    if prefix.ends_with('>') {
        let mut depth = 0;
        for (offset, c) in prefix.char_indices().rev() {
            match c {
                '>' => depth += 1,
                '<' => {
                    depth -= 1;
                    if depth == 0 {
                        prefix = prefix[..offset]
                            .trim_end()
                            .trim_end_matches("::")
                            .trim_end();
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    let ty = prefix
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default();
    ty.starts_with(char::is_uppercase)
        && ty != "Self"
        && !owners.contains(ty)
        && !aliases.contains(ty)
}

/// Keep all production call sites. Only overlapping windows are combined,
/// so two uses of one symbol with different preconditions stay visible.
fn search(
    audit: &mut Audit,
    tools: &Tools,
    paths: &str,
    cfg: &Config,
    key: &str,
    symbols: &BTreeMap<&str, BTreeSet<String>>,
) {
    let mut scanned = 0;
    let mut bytes = 0;
    for path in paths.split_terminator('\0').filter(|p| production(p)) {
        let lang = language(path).or_else(|| command_file(path).then_some("shell"));
        let Some(names) = lang.and_then(|lang| symbols.get(lang)) else {
            continue;
        };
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
        if !names.iter().any(|name| body.contains(name)) {
            continue;
        }
        if lang == Some("shell") {
            // CI commands frequently quote paths or embed them in YAML.
            // Preserve the actual command as evidence, including its quotes.
            for (i, line) in body.lines().enumerate() {
                if line.trim_start().starts_with('#')
                    || !names.iter().any(|name| line.contains(name))
                {
                    continue;
                }
                if audit.sites.len() + audit.gaps.len() >= MAX_SITES {
                    audit.gaps.insert(format!("… {path}:{}", i + 1));
                    return;
                }
                audit.sites.insert((path.into(), i + 1));
            }
            continue;
        }
        let aliases = if lang == Some("rust") {
            rust_aliases(&body)
        } else {
            BTreeSet::new()
        };
        let tests = path
            .ends_with(".rs")
            .then(|| super::recheck::rust_test_lines(&body))
            .flatten();
        let mut block = false;
        for (i, line) in body.lines().enumerate() {
            let clean = code_only(line, path.ends_with(".py"), &mut block);
            if tests.as_ref().and_then(|ts| ts.get(i + 1)) == Some(&true)
                || !names.iter().any(|name| clean.contains(name))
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
                if !names.contains(token) {
                    continue;
                }
                let rest = clean[at + token.len()..].trim_start();
                let before = clean[..at].trim();
                if declared == Some(at)
                    || (lang == Some("rust")
                        && audit
                            .rust_owners
                            .get(token)
                            .is_some_and(|owners| unrelated_type(before, owners, &aliases)))
                {
                    continue;
                }
                if audit.sites.len() + audit.gaps.len() >= MAX_SITES {
                    audit.gaps.insert(format!("… {path}:{}", i + 1));
                    return;
                }
                if rest.starts_with("as ") {
                    audit.gaps.insert(format!("{path}:{}", i + 1));
                } else if !(before.starts_with("import ") || before.starts_with("use ")) {
                    // A bare reference can be a handler passed to a router.
                    // Deliver its context instead of declaring it unverifiable.
                    audit.sites.insert((path.into(), i + 1));
                }
            }
        }
    }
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

// Fit every candidate before spending spare room on surrounding source.
// If the requested radius overflows, retry with less padding around ALL
// calls. Never truncate a line or remove an unmatched caller to make it fit.
#[derive(Default)]
struct Windows {
    items: Vec<Window>,
    used: usize,
    full: bool,
    missing: BTreeSet<String>,
}

impl Windows {
    fn append(
        &mut self,
        tools: &Tools,
        points: &BTreeMap<String, BTreeSet<usize>>,
        around: usize,
        caller: bool,
    ) {
        for (path, lines) in points {
            if !caller && self.used == MAX_INPUT {
                break;
            }
            let Some(body) = tools.small_source(path) else {
                if caller {
                    self.missing.insert(path.clone());
                }
                continue;
            };
            let mut offsets = vec![0];
            for line in body.split_inclusive('\n') {
                offsets.push(offsets.last().unwrap() + line.len());
            }
            for (first, last) in
                intervals(lines.iter().copied().collect(), offsets.len() - 1, around)
            {
                if !caller
                    && self
                        .items
                        .iter()
                        .any(|w| w.caller && &w.path == path && first <= w.last && last >= w.first)
                {
                    continue;
                }
                let start = offsets[first - 1];
                let text = &body[start..offsets[last]];
                let window = Window {
                    path: path.clone(),
                    first,
                    last,
                    start,
                    caller,
                    text: text.into(),
                };
                let bytes = window.render().len();
                if self.used + bytes > MAX_INPUT {
                    self.full = true;
                    if caller && around > 1 {
                        // This provisional layout will be retried at a smaller radius.
                        return;
                    }
                } else if crate::review::find_secrets(&serde_json::json!({"body":text})).is_empty()
                {
                    self.used += bytes;
                    self.items.push(window);
                    continue;
                }
                if caller {
                    self.missing.insert(format!("{path}:{first}-{last}"));
                }
            }
        }
    }
}

impl Audit {
    pub fn prepare(cfg: &Config, wt: &Path, files: &[FileDiff], key: &str) -> Self {
        let policy = &cfg.review.orchestration;
        let mut audit = Self::default();
        if policy.callers == Callers::Off {
            return audit;
        }
        let tools = Tools::new(wt, vec![], 0);
        let mut symbols = BTreeMap::<_, BTreeSet<String>>::new();
        let mut anchors: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for f in files.iter().filter(|f| production(&f.path)) {
            let Some(lang) = language(&f.path) else {
                if shell_entrypoint(&tools, &f.path) {
                    audit.symbols.insert(f.path.clone());
                    symbols.entry("shell").or_default().insert(f.path.clone());
                } else if !declarative(&f.path) {
                    audit.gaps.insert(f.path.clone());
                }
                continue;
            };
            let mut local = Self::default();
            let lines = changed_sites(f, &mut local);
            separate_exports(&mut local, &f.text);
            // For deletion the base-side lines are already in the full patch.
            if !lines.is_empty() && !f.text.lines().any(|s| s == "+++ /dev/null") {
                if let Some(body) = tools.small_source(&f.path) {
                    multiline_signatures(&f.path, &body, &lines, &mut local);
                    separate_exports(&mut local, &body);
                    if lang == "rust" && !local.symbols.is_empty() {
                        local.rust_owners = rust_owners(&body, &local.symbols);
                    }
                    anchors.insert(f.path.clone(), lines);
                } else {
                    // An unreadable signature is different from finding no symbols.
                    audit.gaps.insert(f.path.clone());
                }
            }
            if lang == "rust" {
                for name in &local.symbols {
                    let types = local.rust_owners.remove(name).unwrap_or_default();
                    audit
                        .rust_owners
                        .entry(name.clone())
                        .and_modify(|known| {
                            if types.is_empty() {
                                known.clear();
                            } else if !known.is_empty() {
                                known.extend(types.iter().cloned());
                            }
                        })
                        .or_insert(types);
                }
            }
            audit.gaps.extend(local.gaps);
            if !local.symbols.is_empty() {
                audit.symbols.extend(local.symbols.iter().cloned());
                symbols.entry(lang).or_default().extend(local.symbols);
            }
        }
        if audit.symbols.len() > 64 {
            audit.gaps.insert("… >64".into());
        } else if !audit.symbols.is_empty() {
            match super::git(&["ls-files", "--cached", "-z", "--"], wt, 10, None) {
                Ok(paths) if paths.ends_with('\0') && !paths.contains('\u{fffd}') => {
                    search(&mut audit, &tools, &paths, cfg, key, &symbols)
                }
                _ => {
                    audit.gaps.insert("git ls-files".into());
                }
            }
        }
        // The full diff is already mandatory. Extra context around changed
        // lines is useful only when comparing it with a candidate caller.
        if audit.sites.is_empty() || policy.callers == Callers::Observe {
            return audit;
        }
        let mut callers: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for (path, line) in &audit.sites {
            callers.entry(path.clone()).or_default().insert(*line);
        }
        // Pack actual callers first. A long changed hunk must neither crowd
        // out nor inflate a small mandatory window in the same file.
        let around = policy.context_lines as usize;
        let mut radius = around;
        let mut pack = Windows::default();
        loop {
            pack.append(&tools, &callers, radius, true);
            if !pack.full || radius <= 1 {
                break;
            }
            radius = (radius / 2).max(1);
            pack = Windows::default();
        }
        if radius < around {
            audit.reduced_radius = Some(radius);
        }
        audit.gaps.append(&mut pack.missing);
        pack.append(&tools, &anchors, around, false);
        audit.windows = Arc::new(pack.items);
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
        if let Some(radius) = self.reduced_radius {
            msg.push_str(&if en {
                format!(" · Caller context reduced to ±{radius} lines")
            } else {
                format!(" · 调用点上下文缩至前后各 {radius} 行")
            });
        }
        if gaps.is_empty() && count == 0 {
            msg.push_str(if en {
                " · No applicable declarations"
            } else {
                " · 无适用声明"
            });
        } else if gaps.is_empty() && n == 0 {
            msg.push_str(if en {
                " · No candidate calls found"
            } else {
                " · 未发现候选调用"
            });
        }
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
            let mut list = gaps.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            if gaps.len() > 5 {
                list.push_str(&format!(" … ({})", gaps.len()));
            }
            msg.push_str(&list);
            if mode == Callers::Required {
                v.require_manual(if en {
                    format!(
                        "Nod could not check what else uses this code. Check it by hand: {list}"
                    )
                } else {
                    format!("无法自动确认哪些代码受这些改动影响，请人工核对：{list}")
                });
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
    fn removed_local_js_bindings_do_not_search_every_script_and_component() {
        let (repo, cfg) = repo();
        fs::write(repo.path().join("core.ts"), "").unwrap();
        let patch = PATCH
            .replace(
                "-export function oldFee(cents: number) {}",
                "-    const oldFee = (err: unknown) => {",
            )
            .replace(
                "+export function fee(amount: number) {}",
                "-const fee = [...lines.map((x) => x)];",
            );
        let audit = Audit::prepare(&cfg, repo.path(), &split_diff(&patch), "private-js");
        assert!(audit.symbols.is_empty() && audit.sites.is_empty());
    }

    #[test]
    fn separate_js_exports_keep_named_and_commonjs_references() {
        let mut audit = Audit::default();
        audit
            .local_bindings
            .extend(["oldFee", "pay", "fee", "fail"].map(String::from));
        separate_exports(
            &mut audit,
            "export { oldFee as old };\nmodule.exports.pay = pay;\nexport default fee;",
        );
        assert_eq!(
            audit.symbols,
            BTreeSet::from(["oldFee", "pay", "fee"].map(String::from))
        );
        assert!(declarative("conf/keys.toml.example"));
        assert!(!declarative("unknown.example"));
        for path in [
            ".env",
            "app/.env.example",
            ".env.production.local",
            "env.sample",
            "ci/prod.env",
        ] {
            assert!(declarative(path), "{path}");
        }
        for path in [
            ".envrc",
            ".env.sh",
            ".environment",
            "env.run",
            ".env.example.py",
        ] {
            assert!(!declarative(path), "{path}");
        }
    }

    #[test]
    fn an_env_template_does_not_hold_a_required_check_but_an_unknown_file_does() {
        let (repo, cfg) = repo();
        for (path, held) in [(".env.example", false), ("unknown.example", true)] {
            let patch = format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1,2 @@\n A=1\n+# note\n"
            );
            fs::write(repo.path().join(path), "A=1\n# note\n").unwrap();
            let audit = Audit::prepare(&cfg, repo.path(), &split_diff(&patch), "o/r#1");
            let mut v = clean();
            audit.finish(&cfg, &mut v);
            assert_eq!(v.partial(), held, "{path}");
            assert_eq!(v.unable_reason.contains(path), held);
        }
    }

    #[test]
    fn rust_constructor_search_keeps_each_owner_and_ambiguous_receivers() {
        let (repo, cfg) = repo();
        let wt = repo.path();
        let mut files = vec![];
        for name in ["Shop", "Store"] {
            let body = format!("impl {name} {{\n    pub fn new() -> Self {{ todo!() }}\n}}\n");
            fs::write(wt.join(format!("{name}.rs")), &body).unwrap();
            files.push(FileDiff {
                path: format!("{name}.rs"),
                text: format!("@@ -0,0 +1,3 @@\n+{}", body.replace('\n', "\n+")),
            });
        }
        fs::write(wt.join("main.rs"), "use Shop as Market;\nfn f() {\n Arc::new(1);\n Shop::new();\n m::Store::new();\n Market::new();\n Self::new();\n let new = arc as Arc<dyn X>;\n Map::<K, Vec<V>>::new();\n}\n").unwrap();
        super::super::git(&["add", "-f", "."], wt, 10, None).unwrap();
        let audit = Audit::prepare(&cfg, wt, &files, "rust-receivers");
        assert_eq!(
            audit.sites,
            (4..=7).map(|n| ("main.rs".into(), n)).collect()
        );
        files.push(FileDiff {
            path: "old.rs".into(),
            text: "+++ /dev/null\n@@ -1 +0,0 @@\n-pub fn new() {}\n".into(),
        });
        let audit = Audit::prepare(&cfg, wt, &files, "rust-deleted");
        assert!(audit.sites.contains(&("main.rs".into(), 3)));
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
    fn strict_skips_non_callable_changes_without_spending_the_context_budget() {
        let (dir, mut cfg) = repo();
        cfg.language = "en".into();
        let long = "x".repeat(MAX_INPUT + 1);
        fs::write(dir.path().join("dashboard.ts"), &long).unwrap();
        let files = ["index.html", "migrations/init.sql", "dashboard.ts"].map(|path| FileDiff {
            path: path.into(),
            text: format!("@@ -1 +1 @@\n-a\n+{long}\n"),
        });
        let audit = Audit::prepare(&cfg, dir.path(), &files, "caller-inapplicable");
        assert!(audit.windows.is_empty());
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(!v.partial() && v.meta.checks[0].contains("No applicable"));
        let files = [FileDiff {
            path: "dashboard.ts".into(),
            text: "@@ -0,0 +1 @@\n+export function noCallers() {}\n".into(),
        }];
        let audit = Audit::prepare(&cfg, dir.path(), &files, "caller-empty");
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(!v.partial() && v.meta.checks[0].contains("No candidate calls"));
    }

    #[test]
    fn handlers_and_direct_calls_fit_by_reducing_padding_without_losing_a_site() {
        let (dir, mut cfg) = repo();
        let wt = dir.path();
        let pad = format!("// {}\n", "x".repeat(600)).repeat(20);
        fs::write(
            wt.join("widget.astro"),
            format!("{pad}register(fee);\n{pad}"),
        )
        .unwrap();
        fs::write(wt.join("unrelated.rs"), "fn other() { fee(1); }\n").unwrap();
        super::super::git(&["add", "-f", "."], wt, 10, None).unwrap();
        let audit = Audit::prepare(&cfg, wt, &split_diff(PATCH), "handler");
        assert!(audit.reduced_radius.is_some());
        assert!(audit.gaps.is_empty());
        assert!(audit.sites.contains(&("widget.astro".into(), 21)));
        assert_eq!(audit.sites.len(), 4);
        for (path, line) in &audit.sites {
            assert!(audit
                .windows
                .iter()
                .any(|w| w.caller && w.path == *path && (w.first..=w.last).contains(line)));
        }
        assert!(
            audit
                .windows
                .iter()
                .map(|w| w.render().len())
                .sum::<usize>()
                <= MAX_INPUT
        );
        cfg.inputs = Some(audit.inputs());
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(v.partial());
        cfg.inputs.as_ref().unwrap().confirm(None).unwrap();
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(!v.partial());
    }

    #[test]
    fn unresolved_alias_still_holds_after_direct_calls_are_delivered() {
        let (dir, mut cfg) = repo();
        fs::write(
            dir.path().join("pay.ts"),
            "import { fee as charge } from './core';\ncharge(12);\n",
        )
        .unwrap();
        let audit = Audit::prepare(&cfg, dir.path(), &split_diff(PATCH), "alias");
        cfg.inputs = Some(audit.inputs());
        cfg.inputs.as_ref().unwrap().confirm(None).unwrap();
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(v.partial() && v.unable_reason.contains("pay.ts:1"));
    }

    #[test]
    fn shebang_outside_hunk_finds_the_quoted_workflow_command_and_requires_delivery() {
        let (dir, mut cfg) = repo();
        let wt = dir.path();
        let script = "scripts/batch-regression";
        let workflow = ".github/workflows/check.yml";
        fs::create_dir_all(wt.join("scripts")).unwrap();
        fs::create_dir_all(wt.join(".github/workflows")).unwrap();
        fs::write(wt.join(script), "#!/usr/bin/env bash\nset -e\nrun_tests\n").unwrap();
        fs::write(
            wt.join(workflow),
            "# ./scripts/batch-regression\n- run: bash './scripts/batch-regression'\n",
        )
        .unwrap();
        super::super::git(&["add", "-f", "."], wt, 10, None).unwrap();
        let file = [FileDiff {
            path: script.into(),
            text: "@@ -3 +3 @@\n-test\n+run_tests\n".into(),
        }];
        let audit = Audit::prepare(&cfg, wt, &file, "shell");
        assert!(audit.gaps.is_empty());
        assert_eq!(audit.sites, BTreeSet::from([(workflow.into(), 2)]));
        assert!(audit.windows[0]
            .text
            .contains("bash './scripts/batch-regression'"));
        cfg.inputs = Some(audit.inputs());
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(v.partial());
        cfg.inputs.as_ref().unwrap().confirm(None).unwrap();
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(!v.partial());
        fs::write(wt.join(script), "#!/usr/bin/env other\nrun_tests\n").unwrap();
        let unknown = Audit::prepare(&cfg, wt, &file, "shell");
        assert!(unknown.gaps.contains(script));
    }

    #[test]
    fn config_object_does_not_mask_unresolved_exports_or_real_calls() {
        let (dir, cfg) = repo();
        let path = "playwright.config.ts";
        let scan = |extra: &str| {
            let body = format!("import {{ defineConfig }} from '@playwright/test'\nexport default defineConfig({{\n  timeout: 30000,\n}})\n{extra}");
            fs::write(dir.path().join(path), &body).unwrap();
            let changes = body.lines().map(|s| format!("+{s}\n")).collect::<String>();
            let file = FileDiff {
                path: path.into(),
                text: format!("@@ -0,0 +1,5 @@\n{changes}"),
            };
            Audit::prepare(&cfg, dir.path(), &[file], "config-export")
        };
        let audit = scan("");
        assert!(audit.gaps.is_empty() && audit.symbols.is_empty());
        assert!(scan("export default otherFactory()")
            .gaps
            .contains("playwright.config.ts:5"));
        assert!(scan("export function fee() {}")
            .sites
            .contains(&("pay.ts".into(), 3)));
    }

    #[test]
    fn object_initializers_and_type_exports_are_not_callable_signatures() {
        let (dir, cfg) = repo();
        let body = "export const Route = makeRoute({\n  path: '/x',\n});\nexport const MAP = {};\nexport type T = string;\n";
        fs::write(dir.path().join("core.ts"), body).unwrap();
        let changes = body.lines().map(|s| format!("+{s}\n")).collect::<String>();
        let files = [FileDiff {
            path: "core.ts".into(),
            text: format!("@@ -0,0 +1,5 @@\n{changes}"),
        }];
        let audit = Audit::prepare(&cfg, dir.path(), &files, "objects");
        assert!(audit.symbols.is_empty() && audit.gaps.is_empty());
    }

    #[test]
    fn strict_reserves_room_for_callers_and_still_holds_on_missing_call_evidence() {
        let (dir, mut cfg) = repo();
        let long = "x".repeat(MAX_INPUT + 1);
        fs::write(
            dir.path().join("core.ts"),
            format!("export function fee() {{}} // {long}"),
        )
        .unwrap();
        let audit = Audit::prepare(&cfg, dir.path(), &split_diff(PATCH), "caller-priority");
        assert!(audit.gaps.is_empty());
        assert_eq!(audit.windows.len(), 3);
        assert!(audit.windows.iter().all(|w| w.caller));
        fs::write(dir.path().join("pay.ts"), format!("fee(42); // {long}")).unwrap();
        let audit = Audit::prepare(&cfg, dir.path(), &split_diff(PATCH), "caller-oversize");
        cfg.inputs = Some(audit.inputs());
        cfg.inputs.as_ref().unwrap().confirm(None).unwrap();
        let mut v = clean();
        audit.finish(&cfg, &mut v);
        assert!(v.partial() && v.unable_reason.contains("pay.ts"));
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
