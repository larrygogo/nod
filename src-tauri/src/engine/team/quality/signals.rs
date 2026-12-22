//! Signals select hypotheses, never severity or approval. Only in-hunk lines
//! count. Use both coordinates so a removed guard can be traced precisely.
use super::{FileDiff, Pack, Rule};
use crate::reviewer::api_tools::{is_low_value, is_secondary_path};

pub(super) struct Line<'a> {
    pub old: bool,
    pub number: u64,
    pub text: &'a str,
}

pub(super) fn changed(patch: &str) -> impl Iterator<Item = Line<'_>> {
    let mut cursor = None;
    patch.lines().filter_map(move |line| {
        if let Some(header) = line.strip_prefix("@@ -") {
            cursor = header.split_once(" +").and_then(|(left, right)| {
                Some((
                    left.split(',').next()?.parse::<u64>().ok()?,
                    right.split([',', ' ']).next()?.parse::<u64>().ok()?,
                ))
            });
            return None;
        }
        let (a, b) = cursor.as_mut()?;
        let old = line.starts_with('-');
        let new = line.starts_with('+');
        let number = if old { *a } else { *b };
        if old || line.starts_with(' ') {
            *a = a.saturating_add(1);
        }
        if new || line.starts_with(' ') {
            *b = b.saturating_add(1);
        }
        (old || new).then(|| Line {
            old,
            number,
            text: &line[1..],
        })
    })
}

fn match_file(
    file: &FileDiff,
    path: impl Fn(&str) -> bool,
    hit: impl Fn(bool, &str) -> bool,
) -> Option<String> {
    if is_low_value(&file.path) || is_secondary_path(&file.path) {
        return None;
    }
    let by_path = path(&file.path.to_ascii_lowercase());
    for l in changed(&file.text) {
        let text = l.text.trim();
        if text.is_empty()
            || ["//", "/*", "* ", "--", "#", "<!--"]
                .iter()
                .any(|s| text.starts_with(s))
        {
            continue;
        }
        if by_path || hit(l.old, &text.to_ascii_lowercase()) {
            return Some(format!(
                "{}:{}{}",
                file.path,
                if l.old { "-" } else { "+" },
                l.number
            ));
        }
    }
    None
}

pub(super) fn custom(rule: &Rule, file: &FileDiff) -> Option<String> {
    match_file(
        file,
        |p| {
            rule.suffixes
                .iter()
                .any(|s| p.ends_with(&s.to_ascii_lowercase()))
        },
        |old, text| {
            let terms = if old { &rule.removed } else { &rule.added };
            terms.iter().any(|t| text.contains(&t.to_ascii_lowercase()))
        },
    )
}

impl Pack {
    pub(super) fn matches(self, file: &FileDiff) -> Option<String> {
        match_file(
            file,
            |p| {
                self == Self::Sql
                    && (p.ends_with(".sql") || p.split('/').any(|s| s == "migrations"))
            },
            |old, text| {
                let has = |patterns: &[&str]| patterns.iter().any(|s| text.contains(s));
                match self {
                    Self::Sql => {
                        has(&[
                            "select ",
                            "update ",
                            "delete from ",
                            "insert into ",
                            "create index ",
                            "alter table ",
                            ".query(",
                            ".findmany(",
                            ".execute(",
                        ]) || (old
                            && has(&["where ", "limit ", ".limit(", ".where(", "for update"]))
                    }
                    Self::Concurrency => has(&[
                        "mutex",
                        "lock(",
                        "synchronized",
                        "semaphore",
                        "atomic",
                        "spawn(",
                        "compare_exchange",
                        "promise.all(",
                    ]),
                    Self::Payments => has(&[
                        "payment",
                        "refund",
                        "amount",
                        "balance",
                        "currency",
                        "charge(",
                        "order_status",
                        "decimal(",
                    ]),
                    Self::Contract => has(&[
                        "public ",
                        "pub fn ",
                        "pub async fn ",
                        "export ",
                        "dto ",
                        "serialize",
                        "deserialize",
                        "json:",
                        "protobuf",
                    ]),
                    Self::Reliability => has(&[
                        "retry",
                        "idempoten",
                        "dedup",
                        "unique(",
                        "cache.",
                        "upsert",
                        "invalidate(",
                        "on conflict",
                    ]),
                    Self::Frontend => has(&[
                        "onkeydown",
                        "onkeyup",
                        "onblur",
                        "onfocus",
                        "tabindex",
                        "aria-",
                        ".focus(",
                        "addeventlistener",
                        "onmouseenter",
                        "onmouseleave",
                    ]),
                }
            },
        )
    }
    pub(super) fn instruction(self) -> &'static str {
        match self {
            Self::Sql=>"Trace the actual SQL or ORM statement, filters, pagination, indexes and transaction boundary. Test lost WHERE/LIMIT or row locks. Do not assume table size or claim a slow query without evidence.",
            Self::Concurrency=>"Give two reachable execution orders, synchronization conditions and the resulting state. Check whether a lock or atomic operation already prevents the race.",
            Self::Payments=>"Check the specified state transition, precision, retries and idempotency. Trace a concrete double charge or incorrect amount. Never infer business policy.",
            Self::Contract=>"Trace old and new callers, omitted fields, serialization defaults and deployment order. Identify a concrete compatibility break.",
            Self::Reliability=>"Simulate a committed write with a lost response, retry, deduplication and cache invalidation. Identify a reproducible divergent state.",
            Self::Frontend=>"Trace actual event handlers, keyboard focus, empty state and an out-of-order response. Check all affected user entry points.",
        }
    }
}
