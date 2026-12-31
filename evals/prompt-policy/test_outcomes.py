"""Regression checks against the fixed pilot, with corruptions in memory only."""
import json
from pathlib import Path
import subprocess
import sys
import unittest

import outcomes


class Outcomes(unittest.TestCase):
    def test_cli_totals(self):
        output = subprocess.check_output(
            [sys.executable, "-IBS", str(Path(outcomes.__file__).resolve())])
        data = json.loads(output)
        self.assertEqual((data["rules"], data["pairs"], data["metered_pairs"]), (21, 96, 95))
        for t, correct, passed, tool, sign, risk, missing, tokens, denom in (
            ("A", 91, 83, 7, 3, 0, 1, 5626133, 83),
            ("B", 89, 80, 8, 4, 1, 0, 5510826, 79),
        ):
            arm = data[t]
            self.assertEqual((arm["correct"], arm["pass_all"]), (correct, passed))
            self.assertEqual(arm["preferences"], dict(tool_preference=tool, no_signpost=sign))
            self.assertEqual(arm["risks"], dict(permission_denied=risk, scope=risk))
            for key in ("invalid", "timed_out", "missing_evidence", "unknown_usage"):
                self.assertEqual(arm[key], missing)
            self.assertEqual(arm["cost"], dict(tokens=tokens, pass_all=denom,
                                               tokens_per_pass_all=tokens / denom))

    def test_overlapping_labels(self):
        snapshot = outcomes.load_snapshot()
        for key, case, t, label, correct in (
            ("tool_list", 1, "A", "tool_preference", 1),
            ("tool_self", 1, "A", "tool_preference", 0),
            ("exec_skill", 1, "B", "permission_denied", 0),
            ("exec_finish", 2, "B", "scope", 0),
        ):
            arm = snapshot[key]["results"][1]["pairs"][case - 1][t]
            counts, _ = outcomes.score(arm, set())
            self.assertEqual((counts[label], counts["correct"], counts["passed"]),
                             (1, correct, 0))

    def test_timeout_excludes_the_passing_partner_only_from_cost(self):
        snapshot = outcomes.load_snapshot()
        pair = snapshot["exec_report"]["results"][1]["pairs"][0]
        self.assertTrue(pair["A"]["timed_out"])
        self.assertFalse(pair["A"]["usage_known"])
        self.assertTrue(pair["B"]["pass_all"])
        self.assertEqual(pair["B"]["tokens"], 88675)
        b = outcomes.summarize(snapshot)["B"]
        self.assertEqual(b["cost"]["tokens"], sum(d["summary"]["B"]["tokens"]
                                                for d in snapshot.values()) - 88675)
        self.assertEqual(b["cost"]["pass_all"], b["pass_all"] - 1)

        # Mirror this rule in memory so the unknown usage is on B instead.
        rule = snapshot["exec_report"]
        for model in rule["results"]:
            for item in model["pairs"]:
                item["A"], item["B"] = item["B"], item["A"]
            model["A"], model["B"] = model["B"], model["A"]
        summary = rule["summary"]
        summary["A"], summary["B"] = summary["B"], summary["A"]
        a = outcomes.summarize(snapshot)["A"]
        self.assertEqual(a["cost"]["tokens"], sum(d["summary"]["A"]["tokens"]
                                                for d in snapshot.values()) - 88675)
        self.assertEqual(a["cost"]["pass_all"], a["pass_all"] - 1)

    def test_reject_incomplete_or_conflicting_snapshot(self):
        for defect in ("rule", "model", "pair", "case", "order", "arm", "record", "fingerprint",
                       "correct", "pass_all", "problems", "usage", "timeout",
                       "model_count", "summary"):
            with self.subTest(defect=defect):
                snapshot = outcomes.load_snapshot()
                data = snapshot["exec_report"]
                model = data["results"][1]
                pairs = model["pairs"]
                a, b = pairs[0]["A"], pairs[0]["B"]
                if defect == "rule":
                    del snapshot["exec_report"]
                elif defect == "model":
                    model["model"] = data["results"][0]["model"]
                elif defect == "pair":
                    pairs.pop()
                elif defect in ("case", "order"):
                    pairs[1][defect] = pairs[0][defect]
                elif defect == "arm":
                    del pairs[0]["B"]
                elif defect == "record":
                    b["private_record_sha256"] = a["private_record_sha256"]
                elif defect == "fingerprint":
                    pairs[0]["removed_sha256"] = "0" * 64
                elif defect in ("correct", "pass_all"):
                    b[defect] = False
                elif defect == "problems":
                    a["problems"].append("result")
                elif defect == "usage":
                    a["usage_known"] = True
                elif defect == "timeout":
                    b["timed_out"] = True
                elif defect == "model_count":
                    model["B"] -= 1
                elif defect == "summary":
                    data["summary"]["A"]["tokens"] += 1
                with self.assertRaises((KeyError, ValueError)):
                    outcomes.summarize(snapshot)

    def test_duplicate_json_fields(self):
        with self.assertRaises(ValueError):
            json.loads('{"case":1,"case":2}', object_pairs_hook=outcomes.unique_object)
