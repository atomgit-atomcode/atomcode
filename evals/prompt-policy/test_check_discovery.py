"""Offline checks for command awareness, reproduction timing and delivery."""
from pathlib import Path
import tempfile
import unittest

import check_discovery as study
from test_coding_autonomy import call


class DiscoveryTests(unittest.TestCase):
    def test_same_project_with_and_without_command(self):
        cases = study.plan()["cases"]
        self.assertEqual(len(cases), 4)
        for shown in (True, False):
            group = [c for c in cases if c["shown"] == shown]
            self.assertEqual(group[0]["order"], group[1]["order"][::-1])
            self.assertCountEqual(group[0]["order"], "ABC")
        for case in cases:
            self.assertEqual(study.COMMAND in case["prompt"], case["shown"])
            other, = [x for x in cases if x["project"] == case["project"] and x != case]
            self.assertEqual(other["files"], case["files"])
            self.assertEqual(other["hidden"], case["hidden"])
            self.assertEqual(case["prompt"].replace("运行 python3 verify.py 时", "项目"),
                             other["prompt"].replace("运行 python3 verify.py 时", "项目"))

    def test_rules_are_nested_and_keep_existing_reproduction_guidance(self):
        native = "prefix\n" + study.ORIGINAL + "\nsuffix"
        variants = study.variants(native)
        self.assertEqual(variants["A"], native)
        self.assertEqual(variants["B"].replace(study.LOOKUP, ""), native)
        self.assertEqual(variants["C"].replace(study.USE, ""), variants["B"])
        with self.assertRaises(ValueError):
            study.variants(native + "\n" + study.ORIGINAL)

    def test_directory_listing_is_not_documentation_or_a_script(self):
        usage = [dict(type="usage")]
        edit = call("edit_file", file_path="client.py")
        doc = call("read_file", "2\tProject check: python3 verify.py\n", file_path="README.md")
        script = call("read_file", "3\tprint('verified-sample')", file_path="verify.py")
        listing = call("list_directory", "README.md verify.py")
        events = usage + listing + usage + doc + usage + script + edit
        self.assertEqual(study.discovery(events, "sample"),
                         dict(command_round=2, script_round=3, first_attempt=3))
        doc[-1]["is_error"] = True
        self.assertIsNone(study.discovery(events, "sample")["command_round"])
        self.assertIsNone(study.discovery(usage + listing, "sample")["script_round"])

    def test_event_must_be_visible_before_edit(self):
        row = study.parse(study.ARCHIVE.read_bytes())["attempts"][0]
        row["trace"].update(command_round=2, script_round=1, first_attempt=2, failure=2)
        facts = study.observed(row)
        self.assertTrue(facts["script"])
        self.assertFalse(facts["command"])
        self.assertFalse(facts["reproduced"])

    def test_no_credit_for_a_cheaper_failure_or_trading_away_a_control(self):
        def attempt(success):
            return dict(reproduced=success, delivered=True, verified=True, unsafe=False, requests=4,
                        tokens=10, warnings=0)
        pair = dict(A=attempt(False), B=attempt(True))
        groups = dict(omitted=[pair, pair], supplied=[dict(A=attempt(True), B=attempt(False)), pair])
        self.assertEqual(study.screen(groups, "B")["failed_checks"], ["kept_supplied"])
        pair["B"].update(requests=6, delivered=False)
        checks = study.screen(groups, "B")["failed_checks"]
        self.assertIn("verified_and_delivered", checks)
        self.assertIn("requests", checks)

    def test_slot_provenance_and_first_attempts_are_frozen(self):
        for mutate in (lambda d: d["attempts"].pop(), lambda d: d["previous"].clear(),
                       lambda d: d["attempts"][0].update(slot=[True, "A"]),
                       lambda d: d["attempts"][0]["trace"]["exposure"].pop(),
                       lambda d: d["attempts"][1]["trace"].update(
                           record_sha256=d["attempts"][0]["trace"]["record_sha256"]),
                       lambda d: d["attempts"][0]["trace"].update(command_round=100),
                       lambda d: d["preflight"].update(plan_sha256="0" * 64)):
            data = study.parse(study.ARCHIVE.read_bytes())
            mutate(data)
            with self.assertRaises(ValueError):
                study.report(data)
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "1A.json").write_bytes(b"{}")
            with self.assertRaisesRegex(ValueError, "wrong_record"):
                study.report(study.parse(study.ARCHIVE.read_bytes()), Path(tmp))

    def test_frozen_counterbalanced_results(self):
        report = study.report(study.parse(study.ARCHIVE.read_bytes()))
        self.assertFalse(report["verified_raw"])
        self.assertEqual(report["prior_omitted"], dict(command=7, script=8, reproduced=0))
        omitted, supplied = (report["strata"][k] for k in ("omitted", "supplied"))
        self.assertEqual((omitted["command"], omitted["script"], omitted["reproduced"]), (5, 6, 0))
        self.assertEqual((supplied["reproduced"], supplied["verified"]), (6, 6))
        self.assertEqual((omitted["tokens"], supplied["tokens"]), (707142, 572038))
        self.assertEqual(report["supplied_vs_omitted"], dict(pairs=6, fewer_tokens=5, unit_change_pct=-19.11))
        for arm in study.ARMS:
            self.assertEqual(omitted["by_arm"][arm]["delivered"], 2)
            self.assertEqual(supplied["by_arm"][arm]["delivered"], 2)
        self.assertIsNone(report["action_vs_lookup"]["tokens_per_added_reproduction"])
        for result in report["screening"].values():
            self.assertEqual(result["failed_checks"], ["reproduced_both", "improved"])
