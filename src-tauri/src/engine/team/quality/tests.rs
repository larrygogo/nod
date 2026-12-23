use super::*;
use crate::config::{self, Config};
use serde_json::Value;

fn diff(path: &str, text: &str) -> FileDiff {
    FileDiff {
        path: path.into(),
        text: format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -6,1 +6,1 @@\n{text}\n"
        ),
    }
}

#[test]
fn both_diff_sides_are_matched_but_headers_comments_docs_and_tests_are_not() {
    let f = diff("src/store.rs", "- query.limit(10)\n+ query");
    assert_eq!(Pack::Sql.matches(&f).unwrap(), "src/store.rs:-6");
    assert!(Pack::Sql
        .matches(&diff("docs/q.sql", "+SELECT x"))
        .is_none());
    assert!(Pack::Sql
        .matches(&diff("test_query.py", "-WHERE id=1"))
        .is_none());
    assert!(Pack::Sql
        .matches(&diff("src/q.rs", "+// SELECT x"))
        .is_none());
    assert!(Pack::Sql
        .matches(&diff("src/q.rs", "-// LIMIT 1"))
        .is_none());
    for (p, text) in [
        (Pack::Concurrency, "-guard.lock()"),
        (Pack::Payments, "+doRefund()"),
        (Pack::Contract, "+pub fn sign()"),
        (Pack::Reliability, "-idempotency_key"),
        (Pack::Frontend, "+node.focus()"),
    ] {
        assert!(p.matches(&diff("src/a.rs", text)).is_some());
    }
}

#[test]
fn preview_uses_the_runtime_triggers_without_enabling_rules_or_loading_a_file() {
    let mut draft: Quality = serde_json::from_value(json!({
        "packs":{"reliability":"required"},
        "rules":[{"id":"bounded","version":"v1","mode":"observe","removed":[".limit("],
          "instruction":"Check the query bound.", "max_severity":"low"}]
    }))
    .unwrap();
    let sample = "-q.limit(8)\n+retry(q)";
    let hits = preview_rules(&draft, "sample.py", sample).unwrap();
    assert_eq!(
        hits,
        vec![
            ("sql".into(), Callers::Off, "sample.py:-1".into()),
            (
                "reliability".into(),
                Callers::Required,
                "sample.py:+1".into()
            ),
            (
                "custom/bounded@v1".into(),
                Callers::Observe,
                "sample.py:-1".into()
            ),
        ]
    );
    assert!(preview_rules(&draft, "test_store.py", sample)
        .unwrap()
        .is_empty());
    assert!(preview_rules(&draft, "a.rs", "missing sign").is_none());
    assert!(preview_rules(&draft, "a.rs", &"+".repeat(8193)).is_none());
    draft.rules[0].removed.clear();
    assert!(preview_rules(&draft, "a.rs", sample).is_none());
}

#[test]
fn example_policy_is_valid_and_local_only() {
    let example = include_str!("../../../../../examples/config.example.toml");
    let enabled = example
        .lines()
        .skip_while(|s| *s != "# [[review.quality]]")
        .take_while(|s| s.starts_with("# "))
        .map(|s| &s[2..])
        .collect::<Vec<_>>()
        .join("\n");
    let c = config::parse(&enabled).and_then(Config::validate).unwrap();
    let q = &c.review.quality[0];
    assert!(q.effective().is_none());
    assert_eq!(q.packs.len(), 6);
    assert_eq!(q.requirements[0].pr, 42);
    assert_eq!(q.rules.len(), 1);
}

#[test]
fn smart_mode_counts_distinct_required_roles_only() {
    let clause = |kind, name: &str, required| Check {
        kind,
        reference: name.into(),
        instruction: String::new(),
        cap: "low".into(),
        required,
        files: vec![0],
    };
    let mut audit = Audit {
        checks: vec![
            clause("spec", "R1", true),
            clause("spec", "R2", true),
            clause("rule", "sql", false),
        ],
        ..Default::default()
    };
    assert!(!audit.requires_team());
    audit.checks.push(clause("standard", "S1", true));
    assert!(audit.requires_team());
    audit.checks = vec![
        clause("rule", "sql", true),
        clause("rule", "payments", true),
    ];
    assert!(audit.requires_team());
}

#[test]
fn only_local_declared_literals_and_levels_are_accepted() {
    let text = r#"[[review.quality]]
account="github"
repo="owner/example"
standards="on"
guidelines=[{id="S1",version="1",source="GUIDE.md",text="Only use checked input"}]
packs={sql="observe",payments="required"}
rules=[{id="page",version="1.1",mode="on",max_severity="medium",removed=["limit("],instruction="Check page size."}]
"#;
    let parse = |s: &str| config::parse(s).and_then(Config::validate);
    let c = parse(text).unwrap();
    let again = parse(&config::dumps(&c)).unwrap();
    assert_eq!(c.review.quality, again.review.quality);
    let rule = &c.review.quality[0].rules[0];
    assert!(signals::custom(rule, &diff("src/query.rs", "-q.limit(10)")).is_some());
    assert!(signals::custom(rule, &diff("src/query.rs", "+q.limit(10)")).is_none());
    assert!(parse(&format!("{text}\n{text}")).is_err());
    for bad in [
        text.replace("owner/example", "owner/*"),
        text.replace("owner/example", "../repo"),
        text.replace("github", "elsewhere"),
        text.replace("medium", "fatal"),
        text.replace("removed=", "execute="),
        text.replace("S1", "page"),
        text.replace("S1", "sk-aaaaaaaaaaaaaaaaaaaaaaaaa"),
        text.replace("observe", "waive"),
        text.replace("Check page size.", "sk-aaaaaaaaaaaaaaaaaaaaaaaaa"),
    ] {
        assert!(parse(&bad).is_err());
    }
}

#[test]
fn no_self_waivers_invented_rules_wrong_sides_or_escalated_severities() {
    let f = diff("src/query.sql", "-LIMIT 100");
    let audit = Audit {
        checks: vec![Check {
            kind: "standard",
            reference: "S1@v1".into(),
            instruction: "Never assume table size".into(),
            cap: "low".into(),
            files: vec![0],
            required: true,
        }],
        ..Audit::default()
    };
    let valid = json!({"version":1,"results":[{"id":"q1","status":"incorrect","file":"f1","line":6,"side":"old",
        "trace":"list -> unbounded rows","assertion":"no test visible","counterexample":"no caller limit",
        "issues":[{"title":"Unbounded list","impact":"One request can load every row","severity":"low"}]}]});
    let parse = |v: &Value| -> Result<Verdict> {
        let mut accepted = vec![None];
        audit.accept(
            &v.to_string(),
            std::slice::from_ref(&f),
            true,
            &[],
            &mut accepted,
        )?;
        Ok(accepted.pop().unwrap().unwrap())
    };
    let v = parse(&valid).unwrap();
    let mut escaped = vec![None];
    let encoded = valid
        .to_string()
        .replace("One request", r"sk\u002daaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(audit
        .accept(&encoded, std::slice::from_ref(&f), true, &[], &mut escaped)
        .is_err());
    assert!(escaped[0].is_none());
    assert_eq!(v.findings[0].line, 0);
    assert!(v.meta.checks[0].contains("src/query.sql:-6"));
    assert!(v.approve_recommended);
    for (key, bad) in [
        ("id", json!("q2")),
        ("line", json!(7)),
        ("side", json!("new")),
        ("status", json!("exempt")),
        ("waiver", json!(true)),
        ("counterexample", json!("")),
        ("assertion", json!("")),
    ] {
        let mut candidate = valid.clone();
        candidate["results"][0][key] = bad;
        assert!(parse(&candidate).is_err());
    }
    let mut candidate = valid;
    candidate["results"][0]["issues"][0]["severity"] = json!("high");
    assert!(parse(&candidate).is_err());
}

#[test]
fn duplicate_answers_leave_that_check_unverified() {
    let file = diff("app.py", "+run()");
    let audit = Audit {
        checks: (1..=2)
            .map(|i| Check {
                kind: "spec",
                reference: format!("R{i}"),
                instruction: "Check the list.".into(),
                cap: "high".into(),
                files: vec![0],
                required: true,
            })
            .collect(),
        ..Audit::default()
    };
    let answer = json!({"id":"q1","status":"met","file":"f1","line":6,"side":"new",
        "trace":"run()","assertion":"no tests","counterexample":"no other entrance","issues":[]});
    let repeated = json!({"version":1,"results":[answer,answer]}).to_string();
    let mut accepted = vec![None, None];
    assert!(audit
        .accept(&repeated, &[file], true, &[], &mut accepted)
        .is_err());
    assert!(accepted.iter().all(Option::is_none));
}
