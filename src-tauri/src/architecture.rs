//! The direction of dependencies between Nod's modules, checked on every `cargo test`: the window shell (app, tray,
//! update) sits on top and is the only part that knows Tauri; storage, keychain and settings sit at the bottom and do
//! not reach up. A dependency is a `crate::x` (or `super::…` up to the crate root) in code that is not test code.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The window shell: only these may use Tauri.
const SHELL: [&str; 3] = ["app", "tray", "update"];

/// Functions of Tauri plugin crates that need no running app (no window, no app handle), allowed outside the shell:
/// (module, path). Desktop notifications open the PR when clicked, in the reviewing process.
const TAURI_HELPERS: [(&str, &str); 1] = [("osnotify", "tauri_plugin_opener::open_url")];

/// Dependencies that must not exist: (from, to). Lower layers must not reach up.
const FORBIDDEN: [(&str, &str); 10] = [
    // storage keeps raw JSON; it does not know what a review record is
    ("db", "engine"),
    // the keychain is the bottom layer: settings use it, not the other way round
    ("secrets", "config"),
    ("secrets", "plugins"),
    ("config", "plugins"),
    ("config", "vault"),
    // persisted settings do not reach into storage, credentials or review adapters. The
    // Config value has a few serde-skipped runtime handles in the shared context primitive.
    ("config", "db"),
    ("config", "secrets"),
    // code hosts are told what to do; they do not drive the reviewing process
    ("forge", "supervisor"),
    // only the shell itself reaches the shell (below, as a rule for every module)
    ("update", "app"),
    ("rename", "app"),
];

/// Source with comments, string and char literals emptied, so braces and paths in them do not count.
fn code_only(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 0;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if c == b'r' && matches!(b.get(i + 1), Some(b'"') | Some(b'#')) && !ident_byte(b, i)
        {
            // raw string r"…" / r#"…"#
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&b'"') {
                // r#name, a raw identifier: the name itself
                if hashes == 1
                    && b.get(j)
                        .is_some_and(|x| x.is_ascii_alphabetic() || *x == b'_')
                {
                    i = j;
                } else {
                    out.push(c as char);
                    i += 1;
                }
                continue;
            }
            j += 1;
            loop {
                if j >= b.len() {
                    break;
                }
                if b[j] == b'"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&b'#')) {
                    j += 1 + hashes;
                    break;
                }
                j += 1;
            }
            out.push_str("\"\"");
            i = j;
        } else if c == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            out.push_str("\"\"");
        } else if c == b'\'' && b.get(i + 2) == Some(&b'\'') {
            out.push_str("' '");
            i += 3;
        } else if c == b'\'' && b.get(i + 1) == Some(&b'\\') {
            // '\n', '\'', '\u{…}': the escaped character, then up to the closing quote
            let mut j = i + 3;
            while j < b.len() && b[j] != b'\'' {
                j += 1;
            }
            out.push_str("' '");
            i = j + 1;
        } else {
            // copy one UTF-8 character
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn ident_byte(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
}

/// `code` without the items marked `#[cfg(test)]` (a test module, function or import).
fn without_tests(code: &str) -> String {
    let mut out = String::new();
    let mut rest = code;
    while let Some(at) = rest.find("#[cfg(test)]") {
        out.push_str(&rest[..at]);
        let item = &rest[at..];
        // the item ends at its first `;` or `,` outside brackets, at the brace closing its first `{`, or (a variant,
        // a field, a match arm) just before the bracket closing what it sits in
        let mut depth = 0;
        let mut end = item.len();
        for (k, ch) in item.char_indices() {
            match ch {
                '{' | '(' | '[' => depth += 1,
                '}' | ')' | ']' => {
                    depth -= 1;
                    if depth < 0 {
                        end = k;
                        break;
                    }
                    if depth == 0 && ch == '}' {
                        end = k + 1;
                        break;
                    }
                }
                ',' if depth == 0 && !is_item(&item["#[cfg(test)]".len()..]) => {
                    end = k + 1;
                    break;
                }
                ';' if depth == 0 => {
                    end = k + 1;
                    break;
                }
                _ => {}
            }
        }
        rest = &item[end..];
    }
    out.push_str(rest);
    out
}

/// Whether what follows an attribute is an item or a statement (whose `,` in `Result<A, B>` does not end it),
/// rather than an enum variant, a field or a match arm (which a `,` does end).
fn is_item(s: &str) -> bool {
    const ITEMS: [&str; 17] = [
        "fn",
        "mod",
        "impl",
        "use",
        "struct",
        "enum",
        "const",
        "static",
        "type",
        "trait",
        "macro_rules",
        "thread_local",
        "let",
        "extern",
        "async",
        "unsafe",
        "union",
    ];
    let mut s = s.trim_start();
    // further attributes
    while let Some(r) = s.strip_prefix("#[") {
        s = r.split_once(']').map_or("", |(_, r)| r).trim_start();
    }
    if let Some(r) = s.strip_prefix("pub") {
        let r = r.trim_start();
        s = match r.strip_prefix('(') {
            Some(r) => r.split_once(')').map_or("", |(_, r)| r),
            None => r,
        }
        .trim_start();
    }
    ITEMS.contains(&ident_at(s))
}

/// `a::b::c` at the start of `s` (stops at `{`, `(`, `<`, a space…).
fn path_at(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    loop {
        let id = ident_at(rest);
        out.push_str(id);
        rest = &rest[id.len()..];
        match rest.strip_prefix("::") {
            Some(r) if !ident_at(r).is_empty() => {
                out.push_str("::");
                rest = r;
            }
            _ => return out,
        }
    }
}

fn ident_at(s: &str) -> &str {
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    &s[..end]
}

/// The top-level modules `code` names. `path` is the file's module path (`["forge", "github"]`).
fn uses(code: &str, path: &[String]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    // crate::x and crate::{x, y::z, …}
    // (`$crate::x` in a macro is the crate's x too: the module defining the macro depends on it)
    for (at, _) in code.match_indices("crate::") {
        let after = &code[at + "crate::".len()..];
        if let Some(group) = after.strip_prefix('{') {
            let mut depth = 0;
            let mut start = true;
            for (k, ch) in group.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    ',' if depth == 0 => start = true,
                    c if c.is_whitespace() => {}
                    _ if start && depth == 0 => {
                        found.insert(ident_at(&group[k..]).to_string());
                        start = false;
                    }
                    _ => start = false,
                }
            }
        } else {
            found.insert(ident_at(after).to_string());
        }
    }
    // super::super::x reaching the crate root from a nested module
    for (at, _) in code.match_indices("super::") {
        if at >= "super::".len() && code[..at].ends_with("super::") {
            continue; // counted from the first `super::` of the chain
        }
        let mut n = 0;
        let mut s = &code[at..];
        while let Some(r) = s.strip_prefix("super::") {
            n += 1;
            s = r;
        }
        if n >= path.len() {
            found.insert(ident_at(s).to_string());
        }
    }
    found
}

struct Crate {
    /// module -> the modules it uses (top-level, outside tests)
    edges: BTreeMap<String, BTreeSet<String>>,
    /// module -> the Tauri paths it uses
    tauri: BTreeMap<String, BTreeSet<String>>,
    /// files that give `crate` another name (`use crate as c;`), which would hide their dependencies
    crate_renamed: BTreeSet<String>,
}

/// Where `word` stands on its own in `code` (not part of a longer name, not `$word`), with what follows it.
fn words<'a>(code: &'a str, word: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    code.match_indices(word).filter_map(move |(at, _)| {
        let before = code[..at].chars().last();
        let standalone = !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
        let rest = &code[at..];
        (standalone && ident_at(rest) == word).then_some(rest)
    })
}

/// The Tauri crates and paths `code` uses: `tauri::x`, `tauri::{…}`, `tauri as t`, `tauri_plugin_x::y`.
fn tauri_uses(code: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (at, _) in code.match_indices("tauri") {
        let before = code[..at].chars().last();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
            continue;
        }
        let rest = &code[at..];
        let id = ident_at(rest);
        if id != "tauri" && !id.starts_with("tauri_plugin") {
            continue; // tauri_winrt_notification and the like: libraries of their own
        }
        let after = rest[id.len()..].trim_start();
        if after.starts_with("::") || after.starts_with("as ") || after.starts_with(';') {
            found.insert(path_at(rest));
        }
    }
    found
}

/// Whether `code` gives `crate` another name.
fn renames_crate(code: &str) -> bool {
    let self_as = |s: &str| {
        s.strip_prefix("self")
            .is_some_and(|r| r.trim_start().starts_with("as "))
    };
    words(code, "crate").any(|rest| {
        let after = rest["crate".len()..].trim_start();
        // `use crate as c`, `extern crate self as c`, `use crate::{self as c}`
        after.starts_with("as ")
            || self_as(after)
            || after.strip_prefix("::").is_some_and(|r| {
                r.trim_start()
                    .strip_prefix('{')
                    .is_some_and(|g| words(g.split('}').next().unwrap_or(""), "self").any(self_as))
            })
    })
}

fn read_crate() -> Crate {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let main = std::fs::read_to_string(src.join("main.rs")).unwrap();
    let mut modules = BTreeSet::new();
    let mut test_only = BTreeSet::new();
    let mut prev_test = false;
    for line in main.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("mod ").and_then(|s| s.strip_suffix(';')) {
            if prev_test {
                test_only.insert(name.to_string());
            } else {
                modules.insert(name.to_string());
            }
        }
        prev_test = line == "#[cfg(test)]";
    }
    let mut c = Crate {
        edges: BTreeMap::new(),
        tauri: BTreeMap::new(),
        crate_renamed: BTreeSet::new(),
    };
    let mut files = vec![];
    let mut dirs = vec![src.clone()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    for p in files {
        let rel = p.strip_prefix(&src).unwrap().with_extension("");
        let mut path: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if path.last().is_some_and(|l| l == "mod") {
            path.pop();
        }
        let top = path[0].clone();
        if !modules.contains(&top) {
            continue; // main.rs, test-only modules
        }
        let code = without_tests(&code_only(&std::fs::read_to_string(&p).unwrap()));
        let deps = c.edges.entry(top.clone()).or_default();
        for d in uses(&code, &path) {
            if d != top && modules.contains(&d) {
                deps.insert(d);
            }
        }
        let used = tauri_uses(&code);
        if !used.is_empty() {
            c.tauri.entry(top.clone()).or_default().extend(used);
        }
        if renames_crate(&code) {
            c.crate_renamed
                .insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    assert!(c.edges.len() > 20, "found only {:?}", c.edges.keys());
    c
}

/// The groups of modules that depend on each other in a circle.
fn cycles(edges: &BTreeMap<String, BTreeSet<String>>) -> Vec<BTreeSet<String>> {
    let reach = |from: &str| {
        let mut seen = BTreeSet::new();
        let mut todo = vec![from.to_string()];
        while let Some(m) = todo.pop() {
            for d in edges.get(&m).into_iter().flatten() {
                if seen.insert(d.clone()) {
                    todo.push(d.clone());
                }
            }
        }
        seen
    };
    let mut groups: Vec<BTreeSet<String>> = vec![];
    for m in edges.keys() {
        if groups.iter().any(|g| g.contains(m)) {
            continue;
        }
        let from_m = reach(m);
        if !from_m.contains(m) {
            continue;
        }
        let g: BTreeSet<String> = from_m
            .into_iter()
            .filter(|o| reach(o).contains(m))
            .collect();
        groups.push(g);
    }
    groups
}

#[test]
fn lower_layers_do_not_reach_up() {
    let c = read_crate();
    let mut bad = vec![];
    for (from, to) in FORBIDDEN {
        if c.edges.get(from).is_some_and(|d| d.contains(to)) {
            bad.push(format!("{from} -> {to}"));
        }
    }
    // nothing but the shell reaches the shell; nothing at all reaches `app`
    for (from, deps) in &c.edges {
        for to in deps {
            let into_shell = SHELL.contains(&to.as_str()) && from != "app";
            if into_shell && !bad.contains(&format!("{from} -> {to}")) {
                bad.push(format!("{from} -> {to}"));
            }
        }
    }
    assert!(bad.is_empty(), "dependencies against the layering: {bad:?}");
    assert!(
        c.crate_renamed.is_empty(),
        "`crate` renamed (the scan cannot follow it): {:?}",
        c.crate_renamed
    );
}

#[test]
fn no_modules_depend_on_each_other_in_a_circle() {
    let c = read_crate();
    let groups = cycles(&c.edges);
    assert!(
        groups.is_empty(),
        "modules in a dependency circle: {groups:?}"
    );
}

#[test]
fn only_the_window_shell_knows_tauri() {
    let c = read_crate();
    let outside: Vec<_> = c
        .tauri
        .iter()
        .filter(|(m, _)| !SHELL.contains(&m.as_str()))
        .flat_map(|(m, paths)| paths.iter().map(move |p| (m.as_str(), p.as_str())))
        .filter(|used| !TAURI_HELPERS.contains(used))
        .collect();
    assert!(
        outside.is_empty(),
        "Tauri used outside the window shell: {outside:?}"
    );
    assert!(
        c.tauri.contains_key("app"),
        "the scan no longer sees Tauri in app: {:?}",
        c.tauri
    );
}

#[test]
fn configuration_domain_does_not_depend_on_infrastructure_adapters() {
    let c = read_crate();
    let runtime = [
        "app",
        "daemon",
        "db",
        "engine",
        "forge",
        "notify",
        "plugins",
        "review",
        "reviewer",
        "secrets",
        "supervisor",
        "vault",
        "worker",
    ];
    let bad: Vec<_> = c
        .edges
        .get("config")
        .into_iter()
        .flatten()
        .filter(|dependency| runtime.contains(&dependency.as_str()))
        .cloned()
        .collect();
    assert!(
        bad.is_empty(),
        "configuration domain reaches infrastructure adapters: {bad:?}"
    );
}

#[test]
fn extracted_adapters_point_downward() {
    let c = read_crate();
    let storage_bad: Vec<_> = c
        .edges
        .get("config_store")
        .into_iter()
        .flatten()
        .filter(|dependency| !["config", "db"].contains(&dependency.as_str()))
        .cloned()
        .collect();
    assert!(
        storage_bad.is_empty(),
        "config storage adapter has unrelated dependencies: {storage_bad:?}"
    );

    let context_bad: Vec<_> = c
        .edges
        .get("review_context")
        .into_iter()
        .flatten()
        .filter(|dependency| *dependency != "util")
        .cloned()
        .collect();
    assert!(
        context_bad.is_empty(),
        "review context has upward dependencies: {context_bad:?}"
    );
}

#[test]
fn the_scanner_reads_paths_the_way_rust_does() {
    let code = code_only(
        r##"use crate::{config::{self, Config}, db};
// crate::engine in a comment
let s = "crate::vault in a string"; let r = r#"crate::secrets"#;
use super::super::record::Entry;
macro_rules! m { () => { $crate::util::log() } }
#[cfg(test)]
mod tests { use crate::forge; }
#[cfg(test)]
use crate::worker;
"##,
    );
    let code = without_tests(&code);
    let got = uses(&code, &["notify".into(), "feishu".into()]);
    let want: BTreeSet<String> = ["config", "db", "record", "util"].map(String::from).into();
    assert_eq!(got, want);
    // from forge/mod.rs one `super::` is already the crate root
    assert!(uses("super::paths::x()", &["forge".into()]).contains("paths"));
    assert!(!uses("super::http::get()", &["forge".into(), "github".into()]).contains("http"));

    // Tauri however it is imported; other crates whose names start with tauri are not Tauri
    let t = |code: &str| tauri_uses(&code_only(code));
    assert!(t("use tauri::{AppHandle, Manager};").contains("tauri"));
    assert!(t("use tauri as shell;").contains("tauri"));
    assert!(t("use tauri;").contains("tauri"));
    assert!(t("fn f(a: &tauri::AppHandle) {}").contains("tauri::AppHandle"));
    assert!(t("let _ = tauri_plugin_opener::open_url(u, None::<&str>);")
        .contains("tauri_plugin_opener::open_url"));
    assert!(t("use tauri_winrt_notification::Toast; let tauri_ok = 1; // tauri::x").is_empty());
    assert!(t(r#"let s = "tauri::AppHandle";"#).is_empty());
    assert!(renames_crate(&code_only("use crate as c;")));
    assert!(!renames_crate(&code_only(
        "use crate::config as c; macro_rules! m { () => { $crate as x } }"
    )));
    assert!(renames_crate(&code_only("extern crate self as root;")));
    assert!(renames_crate(&code_only(
        "use crate::{config, self as root};"
    )));
    assert!(!renames_crate(&code_only(
        "use crate::config::{self as c};"
    )));

    // what follows `#[cfg(test)]` on a variant, a field or a match arm is ordinary code again
    let real = |code: &str| uses(&without_tests(&code_only(code)), &["db".into()]);
    assert!(real(
        "enum E { A, #[cfg(test)] B }
fn f() { crate::engine::x(); }"
    )
    .contains("engine"));
    assert!(real("struct S { #[cfg(test)] t: u8, u: crate::engine::X }").contains("engine"));
    assert!(
        real("fn f(x: u8) { match x { #[cfg(test)] 1 => {}, _ => crate::engine::x() } }")
            .contains("engine")
    );
    // and a test function whose signature has a comma is still all test code
    assert!(!real(
        "#[cfg(test)]
fn t() -> Result<u8, u8> { crate::engine::x(); Ok(1) }
fn g() {}"
    )
    .contains("engine"));
    // a macro's `$crate::x` and a raw identifier name the module like any path
    assert!(real("macro_rules! m { () => { $crate::engine::x() } }").contains("engine"));
    assert!(real("use crate::r#engine as e;").contains("engine"));
}
