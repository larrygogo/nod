//! Compare a small, explicitly allowed wire vocabulary. No model sees
//! another member's source. Ambiguous and unsupported declarations fail closed.
use super::{ContractEdge, ContractFact, LinkedPlan};
use crate::reviewer::api_tools::{is_low_value, is_secondary_path, FileDiff};
use std::collections::BTreeSet;

fn primitive(t: &str, rust: bool) -> Option<String> {
    let name = match (rust, t) {
        (true, "String" | "&str") => "string",
        (true, "bool") => "boolean",
        (true, "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64" | "f32" | "f64") => {
            "number"
        }
        (false, "string" | "number" | "boolean" | "null" | "undefined") => t,
        (false, s)
            if s.len() <= 66
                && s.len() > 2
                && s.starts_with(['\'', '"'])
                && s.as_bytes()[0] == s.as_bytes()[s.len() - 1]
                && s.as_bytes()[1..s.len() - 1]
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c)) =>
        {
            return Some(format!("'{}'", &s[1..s.len() - 1]))
        }
        _ => return None,
    };
    Some(name.into())
}

fn types(raw: &str, optional: bool, rust: bool) -> Option<Vec<String>> {
    if raw.len() > 512 || !crate::sensitive::detect(raw).is_empty() {
        return None;
    }
    let t = raw.trim().trim_end_matches([',', ';']).trim();
    let mut values = BTreeSet::new();
    if rust {
        if let Some(inner) = t.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
            values.insert("null".to_string());
            values.insert(primitive(inner.trim(), true)?);
        } else {
            values.insert(primitive(t, true)?);
        }
    } else {
        if optional {
            values.insert("undefined".into());
        }
        for part in t.split('|') {
            values.insert(primitive(part.trim(), false)?);
        }
    }
    (values.len() <= 16).then(|| values.into_iter().collect())
}

pub(super) fn extract(fields: &[String], files: &[FileDiff]) -> Vec<ContractFact> {
    let mut found = vec![None; fields.len()];
    let mut seen = vec![false; fields.len()];
    let mut old = vec![None; fields.len()];
    let mut old_seen = vec![false; fields.len()];
    for f in files {
        let rust = f.path.ends_with(".rs");
        if !(rust || f.path.ends_with(".ts") || f.path.ends_with(".tsx"))
            || is_secondary_path(&f.path)
            || is_low_value(&f.path)
            || f.path.len() > 512
        {
            continue;
        }
        let mut next = None;
        for raw in f.text.lines() {
            if let Some(header) = raw.strip_prefix("@@ -") {
                next = header
                    .split_once(" +")
                    .and_then(|(_, r)| r.split([',', ' ']).next()?.parse::<u64>().ok());
                continue;
            }
            let Some(line) = next else { continue };
            if !raw.starts_with(['+', '-', ' ']) {
                continue;
            }
            if !raw.starts_with('-') {
                next = line.checked_add(1);
            }
            let Some((left, right)) = raw[1..].trim().split_once(':') else {
                continue;
            };
            let left = left.trim();
            let left = left
                .strip_prefix(if rust { "pub " } else { "readonly " })
                .unwrap_or(left)
                .trim();
            let optional = !rust && left.ends_with('?');
            let field = left.trim_end_matches('?').trim();
            let Some(index) = fields.iter().position(|s| s == field) else {
                continue;
            };
            if !raw.starts_with('+') {
                old[index] = if old_seen[index] {
                    None
                } else {
                    types(right, optional, rust).map(|values| (f.path.as_str(), values))
                };
                old_seen[index] = true;
                if raw.starts_with('-') {
                    continue;
                }
            }
            if seen[index] {
                found[index] = None;
                continue;
            }
            seen[index] = true;
            let Some(types) = types(right, optional, rust) else {
                continue;
            };
            found[index] = Some(ContractFact {
                field: field.into(),
                path: f.path.clone(),
                line,
                types,
                previous: vec![],
                changed: raw.starts_with('+'),
            });
        }
    }
    found
        .into_iter()
        .zip(old)
        .filter_map(|(fact, prior)| {
            let mut fact = fact?;
            if let Some((_, values)) = prior.filter(|(path, _)| *path == fact.path) {
                fact.previous = values;
            }
            Some(fact)
        })
        .collect()
}

fn accepts(output: &[String], input: &[String]) -> bool {
    !output.is_empty()
        && output.iter().all(|ty| {
            input.contains(ty) || (ty.starts_with('\'') && input.iter().any(|t| t == "string"))
        })
}

fn rollout(out: &ContractFact, input: &ContractFact) -> &'static str {
    if out.previous.is_empty() || input.previous.is_empty() {
        return "unverified";
    }
    match (
        accepts(&out.types, &input.previous),
        accepts(&out.previous, &input.types),
    ) {
        (true, true) => "either",
        (true, false) => "producer_first",
        (false, true) => "consumer_first",
        (false, false) => "bridge",
    }
}

pub(super) fn compare(plan: &LinkedPlan, facts: &[Vec<ContractFact>]) -> Vec<ContractEdge> {
    let mut edges = Vec::new();
    for field in &plan.fields {
        let get = |i: usize| facts.get(i)?.iter().find(|f| &f.field == field);
        for (i, member) in plan.members.iter().enumerate().skip(1) {
            let (result, order) = match (get(0), get(i)) {
                (Some(out), Some(input)) if out.changed || input.changed => {
                    if accepts(&out.types, &input.types) {
                        ("compatible", rollout(out, input))
                    } else {
                        ("incompatible", "")
                    }
                }
                _ => ("unknown", ""),
            };
            edges.push(ContractEdge {
                field: field.clone(),
                consumer: member.key.clone(),
                result: result.into(),
                order: order.into(),
            });
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::linked::LinkedMember;

    fn check(producer: &str, consumer: &str) -> ContractEdge {
        let plan = LinkedPlan {
            members: vec![
                LinkedMember::default(),
                LinkedMember {
                    key: "sdk".into(),
                    ..Default::default()
                },
            ],
            fields: vec!["amount".into()],
            ..Default::default()
        };
        let get = |text: &str| {
            let f = FileDiff {
                path: if text.contains("pub ") {
                    "service.rs"
                } else {
                    "dto.ts"
                }
                .into(),
                text: format!("@@ -1 +1 @@\n{text}\n"),
            };
            extract(&plan.fields, &[f])
        };
        compare(&plan, &[get(producer), get(consumer)])[0].clone()
    }
    #[test]
    fn rollout_checks_both_mixed_versions_and_does_not_guess_an_old_type() {
        let switches = "-amount: number;\n+amount: string;";
        let widens = "-amount: number;\n+amount: string | number;";
        let narrows = "-amount: string | number;\n+amount: string;";
        assert_eq!(check(switches, widens).order, "consumer_first");
        assert_eq!(check(narrows, narrows).order, "producer_first");
        assert_eq!(check(switches, switches).order, "bridge");
        assert!(check(switches, switches).conflict());
        assert_eq!(check(switches, "+amount: string;").order, "unverified");
        assert_eq!(check(switches, " amount: string | number;").order, "either");
    }
    #[test]
    fn require_unique_right_side_evidence_and_compare_directional_types() {
        for (a, b, expected) in [
            (
                "+pub amount: Option<String>,",
                "+readonly amount: string | null;",
                "compatible",
            ),
            (
                "+pub amount: Option<String>,",
                "+amount?: string;",
                "incompatible",
            ),
            ("+amount?: number;", "+amount: number;", "incompatible"),
            ("+amount: 'new' | 'paid'", "+amount: 'new';", "incompatible"),
            ("+amount: 'new' | 'paid'", "+amount: string;", "compatible"),
            (
                "-amount: number;\n+amount: string;",
                " amount: number;",
                "incompatible",
            ),
            (
                "+amount: string;\n+amount: number;",
                "+amount: string;",
                "unknown",
            ),
            ("-amount: string;", "+amount: string;", "unknown"),
            (" amount: string;", " amount: string;", "unknown"),
            ("+amount: string;", "+amount: unknown;", "unknown"),
        ] {
            assert_eq!(check(a, b).result, expected, "{a} {b}");
        }
    }
}
