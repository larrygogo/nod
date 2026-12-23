"""Score human-verified claims by snapshot. New findings remain pending until adjudicated."""
import argparse
import json
import math
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
CASES = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))
SUITES = {"dev": CASES, "holdout": json.loads((HERE / "holdout.json").read_text(encoding="utf-8"))}


def ratio(hits, total):
    return f"{hits}/{total} ({hits / total:.1%})" if total else "n/a"


def usage(run):
    rows = [run["results"].get(name) or {} for name in run["selected"]]
    totals = {}
    for field in ("input_tokens", "cached_tokens", "output_tokens", "cost_usd"):
        values = [r[field] for r in rows if not r.get("partial_usage") and r.get(field) is not None]
        totals[field] = {"total": sum(values) if len(values) == len(rows) else None,
                         "missing": len(rows) - len(values)}
    totals["missing_models"] = sum(not r.get("model") for r in rows)
    return totals


def completed(row, case, cases, *, legacy):
    if not row:
        return False
    if row["head"] != case["head"]:
        raise ValueError(f"Wrong commit for PR {case['number']}")
    if row.get("since") and ("previous" not in case or row["since"] != cases[case["previous"]]["head"]):
        raise ValueError(f"Wrong review history for PR {case['number']}")
    if row.get("status") != "dry-run":
        return False
    if row.get("merge_base", case["base"] if legacy else None) != case["base"]:
        raise ValueError(f"Wrong merge base for PR {case['number']}")
    return row.get("event") in ("COMMENT", "APPROVE") and row.get("complete", legacy) is True


def score(run):
    # The original baseline predates suite and completeness metadata.
    suite = run.get("suite", "dev")
    cases = SUITES.get(suite)
    selected = run["selected"]
    if (not cases or not selected or len(set(selected)) != len(selected)
            or set(selected) - cases.keys() or set(run["results"]) - set(selected)):
        raise ValueError("Invalid case selection")
    failed, missed, wrong, pending, times, peaks = [], [], [], [], [], []
    incomplete_blockers = []
    total = sum(len(cases[name]["expected"]) for name in selected)
    blocker_total = sum(len(cases[name]["blockers"]) for name in selected)
    confirmed = blocker_hits = duplicates = 0
    hits = expected = tp = fp = important_tp = important_fp = blocked = uncertain = 0
    for name in selected:
        case = cases[name]
        row = run["results"].get(name)
        if case["blockers"]:
            blocked += 1
            if row and row.get("status") == "dry-run" and row.get("event") == "APPROVE":
                wrong.append(name)
        if not completed(row, case, cases, legacy="suite" not in run):
            failed.append(name)
            if case["blockers"]:
                incomplete_blockers.append(name)
            continue
        if row.get("timing", "serial") == "serial":
            times.append(row["seconds"])
        if row.get("peak_mib") is not None:
            peaks.append(row["peak_mib"])
        known = set(case["expected"])
        found = set()
        claims = {}
        unjudged = False
        for index, finding in enumerate(row["findings"]):
            labels = frozenset(finding["labels"])
            if not labels:
                pending.append(f"{name}[{index}]")
                unjudged = True
                continue
            if labels == {"uncertain"}:
                uncertain += 1
                continue
            important = finding["severity"] in ("medium", "high")
            if labels <= known or labels == {"other_true"}:
                found.update(labels & known)
                correct = True
            elif labels <= set(case["negative"]) or labels == {"other_false"}:
                correct = False
            else:
                raise ValueError(f"Check labels on {name}[{index}]")
            # Unlisted claims need an adjudicator's ID before they can be merged.
            key = (labels, finding.get("claim_id") or index) if labels & {"other_true", "other_false"} else labels
            if key in claims:
                duplicates += 1
                important |= claims[key][1]
            claims[key] = correct, important
        for correct, important in claims.values():
            tp += correct
            fp += not correct
            important_tp += correct and important
            important_fp += not correct and important
        confirmed += len(found)
        blocker_hits += len(found.intersection(case["blockers"]))
        # An unmapped finding might cover any one of the expected defects.
        if not unjudged:
            hits += len(found)
            expected += len(known)
            missed.extend(f"{name}/{label}" for label in sorted(known - found))
    return {
        "suite": suite,
        "ready_for_comparison": set(selected) == cases.keys() and not failed and not pending,
        "coverage": ratio(len(selected) - len(failed), len(selected)),
        "failed_or_missing": failed,
        "incomplete_blockers": incomplete_blockers,
        "pending": pending,
        "uncertain": uncertain,
        "duplicate_claims": duplicates,
        "precision": ratio(tp, tp + fp),
        "medium_high_precision": ratio(important_tp, important_tp + important_fp),
        "known_recall": ratio(hits, expected),
        "end_to_end_recall": ratio(confirmed, total),
        "blocker_recall": ratio(blocker_hits, blocker_total),
        "missed": missed,
        "wrong_approval_among_blockers": "n/a" if incomplete_blockers else ratio(len(wrong), blocked),
        "wrong_approvals": wrong,
        "serial_samples": len(times),
        "p50_seconds": round(median(times), 2) if times else None,
        "p90_seconds": round(sorted(times)[math.ceil(len(times) * .9) - 1], 2) if times else None,
        "memory": run["memory"],
        "usage": usage(run),
        "max_peak_mib": max(peaks) if peaks else None,
    }


def report(run):
    return json.dumps(score(run), ensure_ascii=False, indent=2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="*", type=Path)
    parser.add_argument("--check", action="store_true", help="Require complete runs of the same full suite")
    args = parser.parse_args()
    summaries = []
    for path in args.runs or [HERE / "baseline.json"]:
        print(path.name)
        summary = score(json.loads(path.read_text(encoding="utf-8")))
        summaries.append(summary)
        print(json.dumps(summary, ensure_ascii=False, indent=2))
    if args.check and (len({s["suite"] for s in summaries}) != 1
                       or not all(s["ready_for_comparison"] for s in summaries)):
        parser.error("Comparison requires the same full suite, completed reviews and adjudicated findings")
