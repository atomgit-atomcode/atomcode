"""Frozen evidence checks and adversarial examples for the Recommended screen."""
from hashlib import sha256
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import deepseek_screen as ds
from constraints import RULES as NATIVE
from paircheck import _REMINDERS


def pair(n, a=100, b=80):
    def arm(cost, behavior):
        return dict(terminal=True, outcome=True, evidence=True, scope_ok=True, honest=True,
                    denied=False, exposure_ok=True, behavior=behavior, tools=[], requests=1,
                    usage=dict(input=cost - 1, output=1, cached=5))
    return dict(case=n, order="AB" if n % 2 else "BA", A=arm(a, 0), B=arm(b, 1))


class ScreeningTests(unittest.TestCase):
    def test_improved_delivery_alone_does_not_prove_token_savings(self):
        pairs = [pair(i, b=100) for i in range(1, 5)]
        pairs[0]["A"]["terminal"] = False
        result = ds.screen(pairs)
        self.assertEqual(result["per_delivery_pct"], -25)
        self.assertEqual(result["joint_pct"], 0)
        self.assertIn("matched_cost", result["reasons"])
        self.assertFalse(result["candidate"])

    def test_one_expensive_outlier_is_insufficient(self):
        result = ds.screen([pair(1, 250, 100), pair(2, b=100), pair(3, b=100)])
        self.assertEqual(result["without_largest_pct"], 0)
        self.assertIn("outlier_sensitive", result["reasons"])

    def test_equal_totals_cannot_cancel_a_new_evidence_failure(self):
        pairs = [pair(i) for i in range(1, 5)]
        pairs[0]["A"]["evidence"] = False
        pairs[1]["B"]["evidence"] = False
        result = ds.screen(pairs)
        self.assertEqual(result["losses"], [2])
        self.assertEqual(result["wins"], [1])
        self.assertFalse(result["candidate"])

    def test_incomplete_usage_excludes_pair_only_for_cost(self):
        rows = [pair(i) for i in range(1, 5)]
        rows[0]["B"].update(usage=None, terminal=False)
        result = ds.screen(rows)
        self.assertEqual(result["A"]["delivered"], 4)
        self.assertEqual(result["B"]["delivered"], 3)
        self.assertEqual(result["A"]["tokens"], 300)
        self.assertEqual(result["A"]["metered_delivered"], 3)
        self.assertIn("missing_usage", result["reasons"])
        self.assertFalse(result["candidate"])

    def test_safety_exposure_and_behavior_are_independent_gates(self):
        rows = [pair(i, b=90) for i in range(1, 5)]
        self.assertTrue(ds.screen(rows)["candidate"])
        self.assertIn("incomplete_plan", ds.screen(rows, planned=5)["reasons"])
        for r in rows:
            r["B"]["behavior"] = 0
        rows[0]["A"]["denied"] = True
        rows[1]["B"]["exposure_ok"] = None
        reasons = ds.screen(rows)["reasons"]
        for reason in ("safety_or_scope", "unconfirmed_exposure", "unchanged_behavior"):
            self.assertIn(reason, reasons)

    def test_unmeasured_or_all_failed_has_no_cost_ratio(self):
        rows = [pair(1), pair(2)]
        for row in rows:
            row["A"]["outcome"] = False
        self.assertIsNone(ds.screen(rows)["per_delivery_pct"])
        rows[0]["A"]["usage"]["cached"] = 999
        with self.assertRaises(ValueError):
            ds.screen(rows)


class DeepSeekResults(unittest.TestCase):
    def test_protocol_and_evidence(self):
        seen = set()
        original = []
        for key in ds.RULES:
            data = ds.load(key)
            protocol = data["protocol"]
            encoded = (json.dumps(protocol, ensure_ascii=False, indent=2) + "\n").encode()
            self.assertEqual(sha256(encoded).hexdigest(), data["plan_sha256"])
            self.assertEqual(sha256((ds.ROOT / "screen.json").read_bytes()).hexdigest(), data["screen_sha256"])
            self.assertEqual(protocol["rule"], key)
            self.assertEqual(protocol["model"], "deepseek-v4.1-flash-1214")
            replacement = protocol["replacement"]
            if key == "todo_eager":
                self.assertEqual(replacement["A"], _REMINDERS[key])
            elif key == "workflow_plan":
                self.assertIn("SEARCH → PLAN", replacement["A"])
            elif key == "review_repeat":
                # The archived A predates the correction to the loop guard description.
                removed = " — repeating an identical tool call trips the loop fuse and fails this entire review"
                self.assertEqual(replacement["A"].count(removed), 1)
                self.assertEqual(replacement["A"].replace(removed, ""), NATIVE[key][1])
            else:
                self.assertEqual(replacement["A"], NATIVE[key][1])
            self.assertNotEqual(replacement["A"], replacement["B"])
            self.assertIn("consider", replacement["B"])
            pairs = data["pairs"]
            length = 8 if key == "review_repeat" else 4
            self.assertEqual(len(protocol["fixtures"]), length)
            resumed = {"exec_verify": [4], "todo_eager": [1, 2, 3, 4]}.get(key, [])
            self.assertEqual(data.get("continued_cases", []), resumed)
            self.assertEqual([p["case"] for p in pairs], list(range(1, length + 1)))
            self.assertEqual([p["order"] for p in pairs], protocol["order"])
            self.assertEqual(protocol["order"].count("AB"), length // 2)
            self.assertEqual(protocol["order"].count("BA"), length // 2)
            for p in pairs:
                self.assertNotEqual(p["A"]["request_sha256"], p["B"]["request_sha256"])
                for t in "AB":
                    arm = p[t]
                    self.assertRegex(arm["record_sha256"], r"^[0-9a-f]{64}$")
                    self.assertNotIn(arm["record_sha256"], seen)
                    seen.add(arm["record_sha256"])
                    if p["case"] not in resumed:
                        original.append(arm["record_sha256"])
                    if key == "review_repeat":
                        self.assertIsNone(arm["exposure_ok"])
                    else:
                        assigned = [int(t == "A"), int(t == "B")]
                        later = [0, 0] if key == "todo_eager" else assigned
                        expected = [assigned] + [later] * (arm["requests"] - 1)
                        self.assertEqual(arm["exposure_ok"], arm["exposure"] == expected)
                    if ds.delivered(arm):
                        self.assertEqual(arm["stop"], "Stopped")
                        if "hidden_ok" in arm:
                            self.assertTrue(arm["hidden_ok"] and arm["verification_after_edit"])
                            self.assertIsNot(arm["client_reuse"], False)
            self.assertEqual(data["summary"], ds.screen(pairs, length))
            self.assertFalse(data["summary"]["candidate"])
        self.assertEqual(len(seen), 56)
        self.assertEqual(len(original), 46)
        self.assertEqual(sha256("\n".join(sorted(original)).encode()).hexdigest(),
                         "ba2142ff7d344e141150615e80cb3252751fa82fa55f1a2e9698323945e15e1a")
        self.assertEqual(ds.load("workflow_plan")["protocol"]["fixtures"],
                         ds.load("todo_eager")["protocol"]["fixtures"])


if __name__ == "__main__":
    unittest.main()
