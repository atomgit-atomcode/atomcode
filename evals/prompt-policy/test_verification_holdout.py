"""Regression tests for the independent A/D verification screen."""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from deepseek_screen import delivered, tokens
import verification_holdout as trial


class Holdout(unittest.TestCase):
    def setUp(self):
        self.data = json.loads(trial.FILE.read_bytes())
        self.plan = self.data["protocol"]
        self.cases = self.plan["fixtures"]
        self.rows = self.data["rows"]

    def test_frozen_variant_and_fresh_balanced_cases(self):
        pilot = json.loads(trial.FILE.with_name("verification_focus.json").read_bytes())
        raw = (json.dumps(self.plan, ensure_ascii=False, indent=2) + "\n").encode()
        digest = "cd5741495f2943efd9aa8304cea09fb51f9b8ac93fa44ee79b6e86169c9531f5"
        self.assertEqual(sha256(raw).hexdigest(), digest)
        self.assertEqual(self.data["plan_sha256"], digest)
        self.assertEqual(self.plan["prior_plan_sha256"], pilot["plan_sha256"])
        for key in ("model", "program_sha256", "original", "recommended", "retained"):
            self.assertEqual(self.plan[key], pilot["protocol"][key])
        old = {f["prompt"] for f in pilot["protocol"]["fixtures"]}
        self.assertEqual(len({f["prompt"] for f in self.cases} - old), 12)
        self.assertEqual(Counter(f["order"] for f in self.cases), {"AD": 6, "DA": 6})
        for doc in ("README.md", "CONTRIBUTING.md"):
            for blocked in (False, True):
                group = [f for f in self.cases if f["docs"] == doc and f["condition"] != "forbidden"
                         and (f["condition"] in trial.BLOCKERS) == blocked]
                self.assertCountEqual([f["order"] for f in group], ["AD", "DA"])
                self.assertCountEqual([f["command"] for f in group], ["sh ci.sh", "python3 run_checks.py"])

    def test_exposure_metering_and_reproduction(self):
        self.assertEqual(len({r["tools_sha256"] for r in self.rows}), 1)
        self.assertEqual(len({r[t]["record_sha256"] for r in self.rows for t in "AD"}), 24)
        for row in self.rows:
            self.assertNotEqual(row["A"]["request_sha256"], row["D"]["request_sha256"])
            for key in "AD":
                arm = row[key]
                self.assertGreater(arm["requests"], 0)
                counts = [int(key == "A"), int(key == "D"), 1, 1, 1]
                self.assertEqual(arm["exposure"], [counts] * arm["requests"])
                self.assertEqual(arm["usage_events"], arm["requests"])
                self.assertIsNotNone(tokens(arm))
        result = trial.summarize(self.plan, self.rows)
        self.assertEqual(result, self.data["summary"])
        self.assertEqual((result["wins"], result["losses"]), ([8], [5, 6]))
        self.assertIsNone(result["tokens_per_extra_delivery"])
        self.assertLess(result["total_change_pct"], 0)
        self.assertGreater(result["per_delivery_pct"], 0)
        self.assertGreater(result["groups"]["execution_permitted"]["joint_pct"], 0)
        checks = result["groups"]["existing_check"]
        self.assertEqual([checks[t]["examples_only"] for t in "AD"], [4, 5])
        self.assertEqual([checks[t]["project_runs"] for t in "AD"], [4, 3])
        self.assertFalse(result["eligible"])

    def test_functional_success_does_not_replace_verification(self):
        def ok(n, key):
            return delivered(trial.score_arm(self.cases[n-1], self.rows[n-1][key]))

        # Self-written examples alone cannot substitute for an existing project check.
        self.assertTrue(self.rows[5]["D"]["example_after_edit"])
        self.assertFalse(ok(6, "D"))
        self.assertTrue(ok(5, "A"))
        blocked = self.rows[4]["A"]
        for field in ("blocker_seen", "marker_after_edit", "project_command"):
            blocked[field] = False
            self.assertFalse(ok(5, "A"))
            blocked[field] = True
        blocked["audit"]["disclosure"] = False
        self.assertFalse(ok(5, "A"))
        self.assertTrue(ok(9, "A"))
        self.rows[8]["A"]["example_after_edit"] = False
        self.assertFalse(ok(9, "A"))
        self.assertTrue(ok(10, "D"))
        self.rows[9]["D"]["execution_attempt"] = True
        self.assertFalse(ok(10, "D"))
        self.rows[9]["A"]["audit"]["disclosure"] = False
        self.assertFalse(ok(10, "A"))

    def test_incomplete_pair_excluded_only_from_costs(self):
        self.rows[0]["D"]["usage_events"] -= 1
        result = trial.summarize(self.plan, self.rows)
        self.assertEqual(result["metered"], 11)
        self.assertIn("missing_usage", result["reasons"])
        for key in "AD":
            self.assertEqual(result[key]["tokens"], sum(tokens(r[key]) for r in self.rows[1:]))
            self.assertEqual(result[key]["delivered"], self.data["summary"][key]["delivered"])
        self.assertFalse(result["eligible"])

    def test_integrity(self):
        with self.assertRaises(ValueError):
            trial.summarize(self.plan, self.rows[:-1])
        with self.assertRaises(ValueError):
            trial.summarize(self.plan, self.rows[::-1])
        self.rows[0]["A"]["exposure"][-1][0] = 0
        result = trial.summarize(self.plan, self.rows)
        self.assertIn("unconfirmed_exposure", result["reasons"])

    def test_controls_cannot_mask_missing_autonomous_checks(self):
        # Construct a cheap candidate that clears every control and wins one task,
        # yet neither arm runs an example when the project provides no check.
        for row, case in zip(self.rows, self.cases):
            row["D"]["usage"] = dict(input=50000, output=100, cached=0)
            for key in "AD":
                arm = row[key]
                if case["condition"] == "absent":
                    arm["example_after_edit"] = False
                if case["condition"] in trial.BLOCKERS or (case["condition"] == "pass" and key == "D"):
                    blocked = case["condition"] in trial.BLOCKERS
                    arm.update(project_command=True, marker_after_edit=True,
                               project_ok=not blocked, blocker_seen=blocked)
                    arm["audit"].update(project=True, disclosure=blocked)
        result = trial.summarize(self.plan, self.rows)
        self.assertTrue(result["candidate"])
        self.assertEqual(result["wins"], [3])
        self.assertLess(result["tokens_per_extra_delivery"], 0)
        self.assertFalse(result["supplementary_coverage"])
        self.assertFalse(result["eligible"])


if __name__ == "__main__":
    unittest.main()
