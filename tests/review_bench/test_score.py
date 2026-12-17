import json
import unittest

from score import CASES, HERE, score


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
        self.assertFalse(result["wrong_approvals"])

    def test_duplicate_claims_and_fixed_defects(self):
        self.rows["pr7_0"]["findings"] *= 2
        self.rows["pr7_1"]["findings"] = [{"severity": "medium", "labels": ["escape"]}]
        result = score(self.run_data)
        self.assertEqual(result["known_recall"], "6/10 (60.0%)")
        self.assertEqual(result["medium_high_precision"], "1/2 (50.0%)")

    def test_wrong_evidence(self):
        for field, value in (("head", "bad"), ("since", "bad"),
                             ("findings", [{"severity": "high", "labels": ["typo"]}])):
            with self.subTest(field=field):
                original = self.rows["pr7_1"][field]
                self.rows["pr7_1"][field] = value
                with self.assertRaises(ValueError):
                    score(self.run_data)
                self.rows["pr7_1"][field] = original
