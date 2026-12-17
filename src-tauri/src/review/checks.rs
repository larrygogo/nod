//! Select a few concrete counterexamples from the changed code. These are questions for
//! the reviewer. Only the reviewer can establish reachability and decide severity.

use regex_lite::Regex;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

const LIMIT: usize = 256 * 1024;

pub(super) fn from_context(ctx: &Path, en: bool) -> String {
    let patch = if super::Previous::read(ctx).is_some() {
        super::INCREMENTAL_PATCH
    } else {
        "diff.patch"
    };
    let Ok(file) = std::fs::File::open(ctx.join(patch)) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    if file.take(LIMIT as u64).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    for_diff(&String::from_utf8_lossy(&bytes), en)
}

#[derive(Default)]
struct Signals {
    hover: bool,
    keyboard: bool,
    counts: bool,
    compares: bool,
    length: bool,
    series: bool,
    fixed_precision: bool,
    rounded: bool,
    nullable: bool,
    adds_value: bool,
}

/// A state test and a stricter version of it may serve different purposes.
/// Give the reviewer a concrete record to check against both consumers.
#[derive(Default)]
struct StateTests<'a> {
    plain: bool,
    excluded_by: Option<&'a str>,
}

fn record_state_test<'a>(code: &'a str, tests: &mut BTreeMap<(&'a str, &'a str), StateTests<'a>>) {
    static TEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b(\w+)\.(\w+)\s*===\s*["']([\w-]+)["']\s*(?:&&\s*!\s*(\w+)\.(\w+)|[)?])"#)
            .unwrap()
    });
    if !code.contains("===") || code.len() > 1024 {
        return;
    }
    let Some(c) = TEST.captures(code) else {
        return;
    };
    let key = (c.get(2).unwrap().as_str(), c.get(3).unwrap().as_str());
    if key.0.len() > 48 || key.1.len() > 48 || (tests.len() >= 64 && !tests.contains_key(&key)) {
        return;
    }
    if let Some(flag) = c.get(5) {
        let tail = code[flag.end()..].trim_start();
        if c[1] == c[4]
            && flag.len() <= 48
            && !tail.starts_with(['.', '[', '('])
            && !tail.starts_with("?.")
        {
            tests.entry(key).or_default().excluded_by = Some(flag.as_str());
        }
    } else {
        let left = code[..c.get(0).unwrap().start()].trim_end();
        if left.ends_with('(') || left.ends_with("=>") || left.ends_with('{') {
            tests.entry(key).or_default().plain = true;
        }
    }
}

pub(crate) fn for_diff(diff: &str, en: bool) -> String {
    let mut input = Signals::default();
    let mut states = BTreeMap::new();
    let (mut precision_boundary, mut optional_sample) = (false, false);
    let mut source = false;
    let (mut events, mut totals, mut trend, mut calendar, mut layout) =
        (false, false, false, false, false);
    let mut remaining = LIMIT;
    for line in diff.lines() {
        if line.len() > remaining {
            break;
        }
        remaining = remaining.saturating_sub(line.len() + 1);
        if line.starts_with("diff --git ") {
            input = Signals::default();
            source = false;
        }
        if let Some(path) = line.strip_prefix("+++ b/") {
            source = matches!(
                path.trim_end().rsplit('.').next(),
                Some("js" | "jsx" | "ts" | "tsx" | "vue" | "svelte" | "mjs" | "css" | "scss")
            );
            continue;
        }
        if !source || !line.starts_with('+') {
            continue;
        }
        let code = line[1..].trim_start();
        if code.starts_with("//") || code.starts_with("/*") || code.starts_with('*') {
            continue;
        }
        record_state_test(code, &mut states);
        input.hover |= code.contains("onMouseEnter")
            || code.contains("onPointerEnter")
            || code.contains("mouseenter");
        input.keyboard |=
            code.contains("onKeyDown") || code.contains("keydown") || code.contains("onKeyUp");
        input.counts |= code.contains("++")
            || code.contains("+= 1")
            || code.contains(".filter(") && code.contains(".length");
        input.compares |= code.contains("===") || code.contains("switch (");
        input.length |= code.contains(".length");
        input.series |=
            code.contains(".reverse()") || code.contains(".reduce(") || code.contains("Math.max(");
        input.fixed_precision |= code.contains(".toFixed(");
        input.rounded |= code.contains("Math.round(");
        input.nullable |= code.contains("!= null")
            || code.contains("!== null")
            || code.contains("!= undefined")
            || code.contains("!== undefined");
        input.adds_value |= code.contains("+=") && !code.contains("+= 1");
        precision_boundary |= input.fixed_precision && input.rounded;
        optional_sample |= input.nullable && input.counts && input.adds_value;
        events |= input.hover && input.keyboard;
        totals |= input.counts && input.compares;
        trend |= input.length && input.series;
        calendar |= code.contains("86400") || code.contains("86_400");
        layout |= code.contains("ellipsis") || code.contains("text-overflow");
    }

    let mut out = String::new();
    for ((field, value), flag) in states
        .into_iter()
        .filter_map(|(key, test)| {
            test.excluded_by
                .filter(|_| test.plain)
                .map(|flag| (key, flag))
        })
        .take(2)
    {
        let sample = format!("{{{field}: \"{value}\", {flag}: true}}");
        out.push_str(&if en {
            format!("\n- Two state tests differ on !{flag}. Trace {sample} from the writer. Verify that both consumers use the same record type and meaning. Compare their outputs. If reachable and inconsistent, report the specific discrepancy.")
        } else {
            format!("\n- 两处状态判断对 !{flag} 的要求不同。请从写入处验证 {sample} 能否出现，再核对两处是否同一记录类型、同一口径。分别代入两处计算，如确有错计则单列。")
        });
    }
    if totals && trend {
        out.push_str(if en {
            "\nFor related metrics, trace the shared writer once. Batch missing reads, then conclude when the paths are clear. Keep the summary to one sentence and each finding to a short trigger, impact and fix. Preserve every confirmed defect."
        } else {
            "\n多项指标共用的数据来源只追踪一次。优先查清数据写入与展示，批量补读，证据足够即输出。摘要限一句，每条正文用约 100 字交代触发路径、后果和修复，保留所有已证实问题。"
        });
    }
    let mut check = |trigger, zh: &str, english: &str| {
        if trigger {
            out.push_str("\n- ");
            out.push_str(if en { english } else { zh });
        }
    };
    check(events,
        "分别沿指针悬停和键盘聚焦两条路径推演。让焦点停在外部输入框，仅悬停后按关闭键。事件实际冒泡到哪里？对照交互承诺核实每种入口能否退出。",
        "Trace hover and keyboard activation separately. Keep focus in an unrelated input, hover without clicking and press the dismissal key. Which element receives it? Check the event path against each promised exit.");
    check(totals,
        "对新增的每个计数分支，从写入处找出可达记录逐条代入。特别检查结果尚未确定但已有中间产物、结果被撤销后仍保留原事件两种组合。分别核对详情、筛选、汇总是否把中间态当成终态。不同错计分别报告。",
        "For each changed counter, trace records from the writer. Try an intermediate artifact with no final outcome, and a reversal retaining the original event. Compare detail, filters and totals for each. Report distinct miscounts separately.");
    check(trend,
        "取两条连续记录，前一条有测量结果，后一条走快捷或跳过路径，结果集合为空。查构造处是否允许缺测。代入趋势和文案。若把缺测显示成风险已解除、检查已通过等会改变用户决策的错误结论，按功能错误评为 medium 并说明决策影响。仅格式或轻微显示差异按 low。",
        "Trace consecutive records, one measured and one bypassed with an empty result. Verify whether a writer permits missing observations. Evaluate the trend and caption. A false decision signal such as risk cleared or checks passed due to missing data is a medium functional defect. Explain its effect on user decisions. Rate purely cosmetic differences low.");
    check(calendar,
        "对本地自然日用夏令时切换前后两个午夜验证日期边界，区分固定时长与日历日。",
        "For local calendar dates, test consecutive midnights across a daylight saving transition. Distinguish elapsed time from a calendar day.");
    check(optional_sample,
        "核对可选数值的每条写入路径和默认值。把真实零值、缺测、正常值分别代入累计值和分母。若某条路径系统性地把缺测记为零、导致汇总数值有误，列出可达算例，按 medium 功能错误评估。",
        "Check all writers and defaults for optional measurements. Trace a measured zero, a missing sample and a normal value through the sum and denominator. For systematic distortion from missing samples stored as zero, give a reachable numerical example and assess it as a medium functional error.");
    check(precision_boundary,
        "同一格式化逻辑混用定点小数和整数舍入时，对比进位前后相邻输入的单位和小数位。仅格式差异归为 nit。",
        "When one formatter combines fixed precision and integer rounding, compare adjacent inputs across a rounding carry for units and decimal places. Classify cosmetic inconsistencies as nit.");
    check(layout,
        "判断弹性布局溢出前核对实际容器、子项的 overflow 与自动最小尺寸。overflow:hidden 可以让弹性子项收缩，仅凭缺少 min-width:0 推不出溢出。",
        "Check the flex container, item overflow and automatic minimum size. Hidden overflow can allow shrinking. A missing min-width:0 alone does not establish overflow.");
    if out.is_empty() {
        return out;
    }
    let intro = if en {
        "\n\n## Checks suggested by this change\nUse the supplied diff first. Read only missing evidence. Verify each applicable case independently, including low impact defects. Discard disproved hypotheses."
    } else {
        "\n\n## 本次改动的验证场景\n先用已有 diff 推演，只补读缺少的证据。逐个核实适用的场景，确认的新增问题即使为 low 也列入 findings。排除已有反证的猜测。"
    };
    format!("{intro}{out}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(file: &str, lines: &str) -> String {
        format!("diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -1 +1 @@\n{lines}\n")
    }

    #[test]
    fn matches_additions_in_the_same_file_and_only_once() {
        let hover = patch("menu.tsx", "+<span onPointerEnter={show}>");
        let key = patch("other.tsx", "+<input onKeyDown={handle}>");
        assert!(for_diff(&(hover.clone() + &key), true).is_empty());
        assert!(for_diff(&(hover.clone() + "-<input onKeyDown={handle}>"), true).is_empty());
        let both = hover + "+<input onKeyDown={handle}>\n";
        let checks = for_diff(&(both.clone() + &both), true);
        assert_eq!(checks.matches("Trace hover").count(), 1);
        assert!(for_diff(&both, false).contains("焦点"));
        assert!(for_diff(&both.replace("menu.tsx", "example.md"), true).is_empty());
    }

    #[test]
    fn paired_predicates_give_a_concrete_input_only_when_the_guard_is_local() {
        let count = patch("balance.ts", "+if (invoice.stage === 'paid') count++;");
        let guard = patch(
            "receipt.tsx",
            "+{bill.stage === \"paid\" && !bill.refunded ? price : 0}",
        );
        let pair = count.clone() + &guard;
        assert!(for_diff(&pair, false).contains("{stage: \"paid\", refunded: true}"));
        assert!(for_diff(&(guard.clone() + &count), true).contains("!refunded"));
        assert!(!for_diff(&pair.replace("!bill.", "!user."), false).contains("refunded: true"));
        assert!(!for_diff(&pair.replace("'paid'", "'due'"), true).contains("refunded: true"));
        assert!(!for_diff(&pair.replace("+{bill", "-{bill"), true).contains("refunded: true"));
    }

    #[test]
    fn measurement_checks_require_related_operations_in_one_file() {
        let capture = patch("stats.js", "+if (value != null) count++;\n+sum += value;");
        let format = patch(
            "currency.ts",
            "+return short ? n.toFixed(2) : Math.round(n);",
        );
        assert!(for_diff(&capture, true).contains("denominator"));
        assert!(for_diff(&format, true).contains("rounding carry"));
        let separate = patch("a.ts", "+const s = n.toFixed(2);")
            + &patch("b.ts", "+const cents = Math.round(total);");
        assert!(for_diff(&separate, true).is_empty());
    }

    #[test]
    fn detects_summary_edges_without_echoing_source() {
        let diff = patch("usage.js", "+if (item.stage === 'paid') purchases++;\n+const samples = readings.reverse().map(r => r.values.length);\n+const day = 86_400;");
        let checks = for_diff(&diff, true);
        assert!(checks.contains("reversal") && checks.contains("missing observations"));
        assert!(checks.contains("daylight saving"));
        assert!(!checks.contains("purchases"));
        assert!(for_diff(&("x".repeat(LIMIT) + &diff), true).is_empty());
    }
}
