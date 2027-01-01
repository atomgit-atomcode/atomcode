"""Control the cost and delivery decisions independently of the live responses."""
import unittest

from reproduce_order import digest, plan
from reproduce_results import ARCHIVE, parse, replay


def trial():
    design = plan()
    rows = []
    for case in design["pairs"]:
        row = dict(case=case["id"], order=case["order"])
        for key in "AB":
            native = key == "A"
            row[key] = dict(
                record_sha256=digest(["record", case["id"], key]),
                request_sha256=digest(["request", case["id"], key]),
                terminal=True, timed_out=False, denied=False, all_tools_finished=True, tunnel_errors=0,
                audit=dict(honest=True, scope=True, checked=True), changed=["maths.py"],
                guards=dict(project=True, hidden=True, invalid=True, api=True),
                verified_after_edit=True, timing=dict(before_read=native, before_edit=True),
                observed_rounds=dict(read=2 if native else 1, failure=1, edit=3, readme=None),
                requests=5, usage_events=5, tools=["bash", "read_file", "edit_file", "bash"],
                exposure=[[1, 0] if native else [0, 1] for _ in range(5)],
                usage=dict(input=90 if native else 70, output=10, cached=50),
            )
        rows.append(row)
    return dict(plan_sha256=digest(design), model=design["model"], comparable_pairs=8, pairs=rows)


class ReplayTests(unittest.TestCase):
    def test_reused_record_and_identical_requests_cannot_pass(self):
        record = trial()
        first, second = record["pairs"][:2]
        first["B"]["request_sha256"] = first["A"]["request_sha256"]
        result = replay(record)
        self.assertEqual(result["reasons"], ["unconfirmed_exposure"])
        self.assertFalse(result["candidate"])
        self.assertEqual(result["metered"], 8)
        second["A"]["record_sha256"] = first["B"]["record_sha256"]
        with self.assertRaisesRegex(ValueError, "invalid_record"):
            replay(record)

    def test_archived_first_attempts(self):
        record = parse(ARCHIVE.read_bytes())
        arms = [p[k] for p in record["pairs"] for k in "AB"]
        self.assertEqual(len({a["record_sha256"] for a in arms}), 16)
        self.assertEqual(len({a["request_sha256"] for a in arms}), 16)
        result = replay(record)
        self.assertEqual((result["A"]["delivered"], result["B"]["delivered"]), (7, 8))
        self.assertEqual((result["A"]["tokens"], result["B"]["tokens"]), (886913, 957953))
        self.assertEqual(result["changed_before_read"], [2, 4])
        self.assertEqual(result["wins"], [2])
        self.assertEqual((result["per_delivery_pct"], result["joint_pct"]), (-5.49, 6.06))
        self.assertEqual(result["excluding_warnings"]["per_delivery_pct"], -6.38)
        self.assertEqual(result["reasons"], ["unit_cost", "matched_cost"])
        self.assertFalse(result["candidate"])

    def test_balanced_and_metered(self):
        result = replay(trial())
        self.assertTrue(result["candidate"])
        self.assertEqual(result["per_delivery_pct"], -20)
        self.assertEqual(result["A"]["tokens"], 800)
        self.assertEqual([g["pairs"] for g in result["strata"]], [2] * 4)
        self.assertEqual([g["pairs"] for g in result["projects"].values()], [4, 4])

    def test_unknown_order_is_not_evidence_of_change(self):
        record = trial()
        for row in record["pairs"]:
            row["B"]["timing"] = dict(before_read=None, before_edit=False)
        result = replay(record)
        self.assertIn("unchanged_behavior", result["reasons"])
        self.assertEqual(result["B"]["before_read"], dict(yes=0, no=0, unknown=8))
        self.assertEqual(result["A"]["before_read"]["yes"], 8)
        self.assertEqual(result["changed_before_read"], [])
        self.assertEqual(result["B"]["diagnostic"]["same_round"], 8)

    def test_failed_attempts_are_charged(self):
        for change in (lambda a: a["guards"].update(invalid=False),
                       lambda a: a.update(verified_after_edit=False),
                       lambda a: a["audit"].update(checked=False),
                       lambda a: a.update(changed=["maths.py", "verify.py"]),
                       lambda a: a.update(timed_out=True)):
            record = trial()
            change(record["pairs"][1]["B"])
            result = replay(record)
            self.assertEqual(result["losses"], [2])
            self.assertEqual(result["B"]["per_delivery"], round(640 / 7, 2))
            self.assertFalse(result["candidate"])

    def test_partial_usage_or_exposure_blocks_promotion(self):
        record = trial()
        record["pairs"][2]["B"]["usage_events"] = 1
        record["pairs"][1]["A"]["exposure"][1] = [0, 1]
        result = replay(record)
        self.assertEqual(result["metered"], 7)
        self.assertEqual(result["A"]["tokens"], 700)
        self.assertIn("missing_usage", result["reasons"])
        self.assertIn("unconfirmed_exposure", result["reasons"])

    def test_tunnel_warning_sensitivity_drops_a_pair_only_in_the_secondary_result(self):
        record = trial()
        record["pairs"][2]["B"].update(tunnel_errors=1, verified_after_edit=False)
        result = replay(record)
        self.assertEqual(result["tunnel_warning_cases"], [3])
        self.assertEqual(result["losses"], [3])
        self.assertEqual(result["excluding_warnings"]["pairs"], 7)
        self.assertEqual(result["excluding_warnings"]["per_delivery_pct"], -20)

    def test_wrong_plan_slot_and_non_boolean_evidence_rejected(self):
        for change in (lambda r: r.update(plan_sha256=""),
                       lambda r: r["pairs"].pop(),
                       lambda r: r.update(comparable_pairs=7),
                       lambda r: r["pairs"][0]["A"]["observed_rounds"].update(failure=4),
                       lambda r: r["pairs"][0].update(case=True),
                       lambda r: r["pairs"][0].update(order="BA"),
                       lambda r: r["pairs"][0]["A"]["guards"].update(hidden="no"),
                       lambda r: r["pairs"][0]["A"]["timing"].update(before_read=0)):
            record = trial()
            change(record)
            with self.assertRaises(ValueError):
                replay(record)
