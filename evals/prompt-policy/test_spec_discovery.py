"""Offline controls for the business-rule holdout."""
import unittest

import spec_discovery as study
import spec_results as results
from test_reproduce_order import SYSTEM, batch


class DesignTests(unittest.TestCase):
    def test_frozen_plan(self):
        design = study.plan()
        self.assertEqual(study.digest(design), "c01a90bf9e9e5c89405c54691568a0c31a9421beff7fee5b198926708071bac4")
        self.assertEqual(len(design["projects"]), 8)
        self.assertEqual([p["order"] for p in design["pairs"]].count("AB"), 4)
        for case, task in zip(design["pairs"], study.tasks()):
            rule = task[3]
            files = design["projects"][case["project"]]["files"]
            self.assertEqual(rule in case["prompt"], case["source"] == "explicit")
            self.assertIn(rule, files[case["spec"]])
            self.assertNotIn(rule, files["verify.py"] + files["maths.py"])
            if case["source"] == "linked":
                self.assertIn(case["spec"], files["README.md"])
                self.assertNotIn(rule, files["README.md"])

    def test_reference_solutions_and_plausible_incomplete_fixes(self):
        solutions = {
            "daily_points": (lambda a, b: min(a*b, 80), lambda a, b: a*b),
            "storage_blocks": (lambda a, b: max(1, -(-a//b)), lambda a, b: -(-a//b)),
            "wallet_after": (lambda a, b: a-b if a >= b else a, lambda a, b: max(0, a-b)),
            "seat_groups": (lambda a, b: (2*a+b)//(2*b), lambda a, b: round(a/b)),
            "next_cycle": (lambda a, b: ((a+1) % b or 1) % b, lambda a, b: (a+1) % b),
            "delivery_charge": (lambda a, b: max(5, (a-2)*b) if a > 2 else 0, lambda a, b: max(0, a-2)*b),
            "unused_passes": (lambda a, b: max(0, a-b), lambda a, b: max(0, a-b) if a != b else a),
            "full_trays": (lambda a, b: a//b, lambda a, b: round(a/b)),
        }
        for name, _, _, _, _, visible, hidden in study.tasks():
            good, incomplete = solutions[name]
            with self.subTest(name=name):
                self.assertTrue(all(good(a, b) == c for a, b, c in visible + hidden))
                self.assertTrue(all(incomplete(a, b) == c for a, b, c in visible))
                self.assertTrue(any(incomplete(a, b) != c for a, b, c in hidden))

    def test_only_one_guideline_changes(self):
        system = SYSTEM.replace(study.order.ORIGINAL, study.ORIGINAL + "\n" + study.order.ORIGINAL)
        self.assertEqual(study.candidate(system), system.replace(study.ORIGINAL, study.CANDIDATE))
        for bad in (SYSTEM, system + "\n" + study.ORIGINAL, system.replace(study.order.ORIGINAL, "")):
            with self.assertRaises(ValueError):
                study.candidate(bad)
        design = study.plan()
        captures = batch()
        captures["plan_sha256"] = study.digest(design)
        for case, row in zip(design["pairs"], captures["pairs"]):
            files = design["projects"][case["project"]]["files"]
            row["order"] = case["order"]
            for key in "AB":
                row[key]["initial"] = {k: study.order.sha(v.encode()) for k, v in files.items()}
                messages = row[key]["wire"]["messages"]
                messages[0]["content"] = system if key == "A" else study.candidate(system)
                messages[1:-1] = [dict(role="user", content=case["prompt"])]
        self.assertEqual(study.check(captures)["comparable_pairs"], 8)
        captures["pairs"][2]["A"]["wire"]["messages"][1]["content"] += " extra"
        with self.assertRaises(ValueError):
            study.check(captures)


class ReceiptTests(unittest.TestCase):
    def test_only_completed_rule_content_counts(self):
        usage = dict(type="usage")
        read = dict(type="tool.started", name="read_file", id="1")
        edit = dict(type="tool.started", name="edit_file", id="2")
        done = dict(type="tool.completed", id="1", is_error=False, content="1\tactual rule")
        for event in (dict(done, content="see docs/contract.md"), dict(done, is_error=True)):
            self.assertIsNone(results.receipt([usage, read, event, usage, edit], "actual rule")["rule_round"])
        for events, expected in (([usage, read, done, usage, edit], (1, 2)),
                                 ([usage, read, edit, done], (1, 1)),
                                 ([usage, read, usage, edit, done], (2, 2))):
            obs = results.receipt(events, "actual rule")
            self.assertEqual((obs["rule_round"], obs["edit_round"]), expected)


class ReplayTests(unittest.TestCase):
    def setUp(self):
        self.data = results.parse(results.ARCHIVE.read_bytes())

    def test_archived_deliveries_and_business_rule_misses(self):
        summary = results.replay(self.data)
        self.assertEqual(summary["metered"], 8)
        self.assertEqual(summary["losses"], [2, 3, 4])
        self.assertFalse(summary["candidate"])
        self.assertEqual(summary["per_delivery_pct"], 116.54)
        self.assertEqual(summary["without_largest_pct"], 56.36)
        for key, delivered, missed, reads, hidden in (("A", 6, 25, 4, 4), ("B", 3, 50, 1, 2)):
            self.assertEqual(summary[key]["delivered"], delivered)
            self.assertEqual(summary[key]["project"], 8)
            self.assertEqual(summary[key]["missed_pct"], missed)
            target = summary["underspecified"][key]
            self.assertEqual((target["spec_before_edit"], target["hidden"]), (reads, hidden))
            self.assertEqual(summary["groups"]["explicit"][key]["delivered"], 2)

    def test_a_missing_denominator_is_not_zero_misses(self):
        for row in self.data["pairs"]:
            row["A"]["guards"]["project"] = False
        self.assertIsNone(results.replay(self.data)["A"]["missed_pct"])

    def test_an_edit_issued_before_the_rule_is_received_cannot_get_credit(self):
        arm = self.data["pairs"][1]["A"]
        self.assertEqual(results.score(arm, "A")["behavior"], 1)
        arm["rule_round"] = arm["edit_round"]
        self.assertEqual(results.score(arm, "A")["behavior"], 0)
        arm["rule_round"] = True
        with self.assertRaises(ValueError):
            results.score(arm, "A")

    def test_incomplete_or_duplicate_first_attempts_rejected(self):
        first, second = self.data["pairs"][:2]
        second["B"]["record_sha256"] = first["A"]["record_sha256"]
        with self.assertRaisesRegex(ValueError, "invalid_record"):
            results.replay(self.data)
        self.data["pairs"].pop()
        with self.assertRaisesRegex(ValueError, "incomplete_batch"):
            results.replay(self.data)

    def test_no_handoff_is_not_a_delivery_even_if_hidden_passes(self):
        arm = self.data["pairs"][3]["B"]
        self.assertEqual(arm["stop_reason"], "MaxRounds")
        self.assertTrue(all(arm["guards"].values()))
        self.assertTrue(arm["verified_after_edit"])
        self.assertFalse(results.delivered(results.score(arm, "B")))

    def test_missing_metering_excludes_both_sides(self):
        self.data["pairs"][0]["A"]["usage_events"] = 0
        summary = results.replay(self.data)
        self.assertEqual(summary["metered"], 7)
        self.assertIn("missing_usage", summary["reasons"])
        self.assertFalse(summary["candidate"])
