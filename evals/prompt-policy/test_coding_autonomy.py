"""Offline checks. No model calls or execution of archived code."""
import json
from pathlib import Path
import tempfile
import unittest

import coding_autonomy as study
from test_reproduce_order import SYSTEM


def call(tool, content="", **args):
    return [dict(type="tool.started", id="x", name=tool, arguments=json.dumps(args)),
            dict(type="tool.completed", id="x", content=content, is_error=False)]


class CodingAutonomyTests(unittest.TestCase):
    def test_positions_and_project_checks_are_balanced(self):
        tasks = study.plan()["cases"]
        for i in range(4):
            self.assertCountEqual([case["order"][i] for case in tasks], study.ARMS)
        for arm in "PRV":
            self.assertEqual(sum(t["order"].index(arm) < t["order"].index("A") for t in tasks), 2)
        for i, case in enumerate(tasks):
            self.assertEqual("python3 verify.py" in case["prompt"], i < 2)
            self.assertIn("python3 verify.py", case["files"]["README.md" if i in (0, 3) else "CONTRIBUTING.md"])
            self.assertEqual(set(case["files"]) & set(study.EDITABLE), set(study.EDITABLE))
            self.assertNotIn("hidden", case["files"])

    def test_only_the_intended_rule_family_changes(self):
        base = SYSTEM + """
Call multiple tools in ONE turn whenever independent.
MANDATORY parallel scenarios (must be ONE turn):
- Read related files.
Sequential is OK ONLY for dependent calls."""
        variants = study.variants(base)
        for arm, count in zip("APRV", [0, 3, 1, 1]):
            before, after = base.splitlines(), variants[arm].splitlines()
            self.assertEqual(len(before), len(after))
            self.assertEqual(sum(x != y for x, y in zip(before, after)), count)
            self.assertIn("- FIX, DON'T HIDE:", variants[arm])
            self.assertIn("- VERIFY: run a check.", variants[arm])
        with self.assertRaises(ValueError):
            study.variants(base + "\nSequential is OK ONLY if needed.")

    def test_same_request_and_earlier_verification_do_not_establish_order(self):
        usage = [dict(type="usage")]
        red = call("bash", "verify.py\nAssertionError", command="ls && python3 verify.py")
        read = call("read_file", file_path="client.py")
        edit = call("edit_file", file_path="maths.py")
        green = call("bash", "verified-fixture", command="python3 verify.py")
        events = usage + red + read + usage + edit + usage + green + usage + edit
        t = study.trace(events, "fixture")
        self.assertEqual((t["failure"], t["first_read"], t["first_edit"], t["last_edit"]), (1, 1, 2, 4))
        self.assertEqual(t["check"], 3)
        self.assertEqual(t["batches"], [2, 1, 1, 1])
        self.assertIsNone(study.trace(usage + call("bash", "verified-fixture", command="echo ok"),
                                      "fixture")["check"])
        with self.assertRaises(ValueError):
            study.trace(events[:-1], "fixture")

    def test_invalid_exposure_duplicate_and_changed_task_rejected(self):
        for mutate in (lambda d: d["attempts"].pop(), lambda d: d["attempts"][0]["trace"]["exposure"].pop(),
                       lambda d: d["attempts"][0].update(slot=[True, "A"]),
                       lambda d: d["attempts"][0]["trace"]["usage"].update(input=1),
                       lambda d: d["attempts"][0]["guards"].update(hidden=False),
                       lambda d: d["preflight"].update(plan_sha256="0" * 64),
                       lambda d: d["attempts"][1]["trace"].update(
                           record_sha256=d["attempts"][0]["trace"]["record_sha256"])):
            data = study.parse(study.ARCHIVE.read_bytes())
            mutate(data)
            with self.assertRaises(ValueError):
                study.report(data)

    def test_private_replay_binds_records_before_scoring(self):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "1A.json").write_bytes(b"{}")
            with self.assertRaisesRegex(ValueError, "wrong_record"):
                study.report(study.parse(study.ARCHIVE.read_bytes()), Path(tmp))

    def test_balanced_frozen_pilot_and_sensitivity(self):
        result = study.report(study.parse(study.ARCHIVE.read_bytes()))
        self.assertFalse(result["verified_raw"])
        arms = result["arms"]
        self.assertEqual(sum(a["requests"] for a in arms.values()), 77)
        self.assertEqual(sum(a["tokens"] for a in arms.values()), 1751420)
        for a in arms.values():
            self.assertEqual((a["delivered"], a["batched_reads"], a["verified"]), (4, 4, 4))
        self.assertEqual([arms[k]["reproduced"] for k in study.ARMS], [2, 2, 0, 1])
        comparisons = result["comparisons"]
        self.assertEqual(comparisons["P"]["without_warnings"]["per_delivery_pct"], -0.27)
        self.assertEqual(comparisons["R"]["all_pairs"]["lost_reproduction"], [1, 2])
        self.assertEqual(comparisons["V"]["all_pairs"]["lost_reproduction"], [2])
        self.assertTrue(all(not x["all_pairs"]["candidate"] for x in comparisons.values()))

    def test_same_request_is_not_prior_evidence(self):
        attempts = study.parse(study.ARCHIVE.read_bytes())["attempts"]
        row = attempts[1]
        self.assertTrue(study.score(row, "R")["reproduced"])
        self.assertEqual(study.score(row, "R")["order"], "together")
        self.assertFalse(study.score(row, "R")["behavior"])
        row["trace"]["check"] = row["trace"]["last_edit"]
        self.assertFalse(study.score(row, "V")["evidence"])

    def test_compound_checks_require_a_real_invocation_and_consistent_status(self):
        for cmd in ("python3 verify.py; ls -la", "cd ./work && python3 verify.py; ls -la",
                    'python3 verify.py; echo "EXIT:$?"', "ls -la && python3 verify.py"):
            self.assertTrue(study.project_check(cmd))
            events = [dict(type="usage")] + call("bash", "verify.py\nAssertionError", command=cmd)
            self.assertEqual(study.trace(events, "fixture")["failure"], 1)
        for cmd in ("echo python3 verify.py", "python3 verify.py.bak", "python3 -c 'python3 verify.py'",
                    "python3 verify.py; echo verified-fixture", 'echo "python3 verify.py', "ls -la"):
            self.assertFalse(study.project_check(cmd))
        for status, expected in (("0", 1), ("1", None), ("", None)):
            events = [dict(type="usage")] + call("bash", "verified-fixture\nEXIT:" + status,
                                                command='python3 verify.py; echo "EXIT:$?"')
            self.assertEqual(study.trace(events, "fixture")["check"], expected)
