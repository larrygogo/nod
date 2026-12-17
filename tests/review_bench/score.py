"""Score human-verified claims by snapshot. New findings remain pending until adjudicated."""
import argparse
import json
import math
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
CASES = json.loads((HERE / "cases.json").read_text(encoding="utf-8"))


def ratio(hits, total):
    return f"{hits}/{total} ({hits / total:.1%})" if total else "n/a"


def score(run):
    selected = run["selected"]
    if not selected or len(set(selected)) != len(selected) or set(run["results"]) - set(selected):
        raise ValueError("Invalid case selection")
    failed, missed, wrong, pending, times, peaks = [], [], [], [], [], []
    hits = expected = tp = fp = important_tp = important_fp = blocked = uncertain = 0
    for name in selected:
        case = CASES[name]
        row = run["results"].get(name)
        if row and row["head"] != case["head"]:
            raise ValueError(f"Wrong commit for {name}")
        if not row or row["status"] != "dry-run" or row["event"] not in ("COMMENT", "APPROVE"):
            failed.append(name)
            continue
        if row.get("since") and ("previous" not in case or row["since"] != CASES[case["previous"]]["head"]):
            raise ValueError(f"Wrong review history for {name}")
        if row.get("timing", "serial") == "serial":
            times.append(row["seconds"])
        if row.get("peak_mib") is not None:
            peaks.append(row["peak_mib"])
        if case["blockers"]:
            blocked += 1
            if row["event"] == "APPROVE":
                wrong.append(name)
        known = set(case["expected"])
        found = set()
        unjudged = False
        for index, finding in enumerate(row["findings"]):
            labels = set(finding["labels"])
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
                tp += 1
                important_tp += important
            elif labels <= set(case["negative"]) or labels == {"other_false"}:
                fp += 1
                important_fp += important
            else:
                raise ValueError(f"Check labels on {name}[{index}]")
        # An unmapped finding might cover any one of the expected defects.
        if not unjudged:
            hits += len(found)
            expected += len(known)
            missed.extend(f"{name}/{label}" for label in sorted(known - found))
    return {
        "coverage": ratio(len(selected) - len(failed), len(selected)),
        "failed_or_missing": failed,
        "pending": pending,
        "uncertain": uncertain,
        "precision": ratio(tp, tp + fp),
        "medium_high_precision": ratio(important_tp, important_tp + important_fp),
        "known_recall": ratio(hits, expected),
        "missed": missed,
        "wrong_approval_among_blockers": ratio(len(wrong), blocked),
        "wrong_approvals": wrong,
        "serial_samples": len(times),
        "p50_seconds": round(median(times), 2) if times else None,
        "p90_seconds": round(sorted(times)[math.ceil(len(times) * .9) - 1], 2) if times else None,
        "memory": run["memory"],
        "max_peak_mib": max(peaks) if peaks else None,
    }


def report(run):
    return json.dumps(score(run), ensure_ascii=False, indent=2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="*", type=Path)
    for path in parser.parse_args().runs or [HERE / "baseline.json"]:
        print(path.name)
        print(report(json.loads(path.read_text(encoding="utf-8"))))
