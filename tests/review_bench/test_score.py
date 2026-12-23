import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from score import CASES, HERE, SUITES, score


class BenchmarkTests(unittest.TestCase):
    def setUp(self):
        self.run_data = json.loads((HERE / "baseline.json").read_text(encoding="utf-8"))
        self.rows = self.run_data["results"]

    def test_baseline(self):
        self.assertEqual(set(CASES), set(self.rows))
        for key, case in CASES.items():
            self.assertEqual(self.rows[key]["head"], case["head"])
            self.assertTrue(set(case["blockers"]) <= set(case["expected"]))
            self.assertFalse(set(case["negative"]) & set(case["expected"]))
        result = score(self.run_data)
        self.assertEqual(result["precision"], "6/8 (75.0%)")
        self.assertEqual(result["known_recall"], "6/10 (60.0%)")
        self.assertEqual(result["end_to_end_recall"], "6/10 (60.0%)")
        self.assertEqual(result["blocker_recall"], "1/2 (50.0%)")
        self.assertEqual(result["wrong_approvals"], ["pr2_0"])
        self.assertEqual(result["serial_samples"], 3)
        self.assertEqual(result["max_peak_mib"], 20.48)

    def test_partial_and_unreviewed(self):
        self.rows["pr2_0"]["status"] = "retry"
        del self.rows["pr2_1"]
        self.rows["pr7_0"]["findings"][0]["labels"] = []
        result = score(self.run_data)
        self.assertEqual(result["failed_or_missing"], ["pr2_0", "pr2_1"])
        self.assertEqual(result["pending"], ["pr7_0[0]"])
        self.assertEqual(result["known_recall"], "2/2 (100.0%)")
        self.assertEqual(result["end_to_end_recall"], "2/10 (20.0%)")
        self.assertFalse(result["wrong_approvals"])

    def test_partial_usage_and_missing_cost_are_not_zero(self):
        for row in self.rows.values():
            row.update(input_tokens=100, cached_tokens=0, output_tokens=12)
        totals = score(self.run_data)["usage"]
        self.assertEqual(totals["input_tokens"], {"total": 700, "missing": 0})
        self.assertEqual(totals["cached_tokens"], {"total": 0, "missing": 0})
        self.assertEqual(totals["cost_usd"], {"total": None, "missing": 7})
        self.rows["pr7_0"]["partial_usage"] = True
        self.assertEqual(score(self.run_data)["usage"]["input_tokens"], {"total": None, "missing": 1})

    def test_missing_blocking_case_cannot_raise_end_to_end_recall(self):
        del self.rows["pr2_0"]
        result = score(self.run_data)
        self.assertEqual(result["known_recall"], "5/6 (83.3%)")
        self.assertEqual(result["end_to_end_recall"], "5/10 (50.0%)")
        self.assertEqual(result["blocker_recall"], "1/2 (50.0%)")
        self.assertEqual(result["incomplete_blockers"], ["pr2_0"])
        self.assertEqual(result["wrong_approval_among_blockers"], "n/a")
        self.assertFalse(result["ready_for_comparison"])

    def test_comparison_command_fails_on_missing_blocker(self):
        baseline = HERE / "baseline.json"
        with tempfile.TemporaryDirectory() as folder:
            candidate = Path(folder) / "run.json"
            command = [sys.executable, "-B", HERE / "score.py", "--check", baseline, candidate]
            candidate.write_text(json.dumps(self.run_data), encoding="utf-8")
            subprocess.run(command, check=True, capture_output=True)
            del self.rows["pr2_0"]
            candidate.write_text(json.dumps(self.run_data), encoding="utf-8")
            result = subprocess.run(command, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"Comparison requires", result.stderr)

    def test_unable_comment_has_no_coverage(self):
        self.rows["pr10_0"].update(complete=False, event="COMMENT")
        result = score(self.run_data)
        self.assertEqual(result["coverage"], "6/7 (85.7%)")
        self.assertEqual(result["blocker_recall"], "0/2 (0.0%)")
        self.assertEqual(result["incomplete_blockers"], ["pr10_0"])
        self.assertFalse(result["ready_for_comparison"])

    def test_pending_does_not_hide_confirmed_hits(self):
        self.rows["pr7_0"]["findings"].append({"labels": []})
        result = score(self.run_data)
        self.assertEqual(result["end_to_end_recall"], "6/10 (60.0%)")
        self.assertFalse(result["ready_for_comparison"])

    def test_duplicate_claims_and_fixed_defects(self):
        self.rows["pr7_0"]["findings"] *= 2
        self.rows["pr7_1"]["findings"] = [{"severity": "medium", "labels": ["escape"]}]
        result = score(self.run_data)
        self.assertEqual(result["known_recall"], "6/10 (60.0%)")
        self.assertEqual(result["medium_high_precision"], "1/2 (50.0%)")
        self.assertEqual(result["precision"], "6/9 (66.7%)")

    def test_adjudicated_duplicate_uses_strongest_severity(self):
        self.rows["pr19_0"]["findings"] = [
            dict(severity=severity, labels=["other_false"], claim_id="noise")
            for severity in ("low", "high", "low")
        ]
        result = score(self.run_data)
        self.assertEqual(result["precision"], "6/9 (66.7%)")
        self.assertEqual(result["medium_high_precision"], "1/2 (50.0%)")
        self.assertEqual(result["duplicate_claims"], 2)

    def test_holdout_is_separate_and_partial_selection_is_not_comparable(self):
        self.run_data["suite"] = "holdout"
        with self.assertRaises(ValueError):
            score(self.run_data)
        del self.run_data["suite"]
        self.run_data["selected"].remove("pr19_0")
        del self.rows["pr19_0"]
        self.assertFalse(score(self.run_data)["ready_for_comparison"])

    def test_suites_do_not_share_prs_commits_or_defects(self):
        seen = set()
        for cases in SUITES.values():
            group = set()
            for key, case in cases.items():
                group.update([key, case["number"], case["head"], *case["expected"], *case["negative"]])
                self.assertTrue(set(case["blockers"]) <= set(case["expected"]))
                self.assertFalse(set(case["negative"]) & set(case["expected"]))
                if prior := case.get("previous"):
                    self.assertIn(prior, group)
                    self.assertEqual(cases[prior]["number"], case["number"])
                    self.assertEqual(cases[prior]["base"], case["base"])
            self.assertFalse(group & seen)
            seen.update(group)

    def test_holdout_requires_explicit_completion_and_handles_no_blockers(self):
        cases = SUITES["holdout"]
        rows = {k: dict(status="dry-run", event="COMMENT", head=c["head"], merge_base=c["base"],
                        findings=[], seconds=1)
                for k, c in cases.items()}
        run = dict(suite="holdout", selected=list(cases), results=rows, memory="private")
        self.assertFalse(score(run)["ready_for_comparison"])
        for row in rows.values():
            row["complete"] = True
        with self.assertRaises(ValueError):
            score(dict(run, results={**rows, "pr9_0": dict(rows["pr9_0"], merge_base=None)}))
        result = score(run)
        self.assertTrue(result["ready_for_comparison"])
        self.assertEqual(result["blocker_recall"], "0/1 (0.0%)")
        run.update(selected=["pr17_0"], results={"pr17_0": rows["pr17_0"]})
        self.assertEqual(score(run)["blocker_recall"], "n/a")

    def test_wrong_evidence(self):
        self.rows["pr7_1"]["merge_base"] = CASES["pr7_1"]["base"]
        for field, value in (("head", "bad"), ("merge_base", "bad"), ("since", "bad"),
                             ("findings", [{"severity": "high", "labels": ["typo"]}])):
            with self.subTest(field=field):
                original = self.rows["pr7_1"][field]
                self.rows["pr7_1"][field] = value
                with self.assertRaises(ValueError):
                    score(self.run_data)
                self.rows["pr7_1"][field] = original
