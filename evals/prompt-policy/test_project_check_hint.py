"""Offline integrity checks for the paired project check hint pilot."""
from copy import deepcopy
import unittest

import project_check_hint as study
from test_coding_autonomy import call


class ProjectCheckHintTests(unittest.TestCase):
    def setUp(self):
        self.data = study.parse(study.ARCHIVE.read_bytes())

    def test_command_is_never_in_the_task(self):
        cases = study.plan()["cases"]
        self.assertEqual([case["order"] for case in cases], ["AB", "BA", "BA", "AB"])
        for case in cases:
            self.assertNotIn("verify.py", case["prompt"])
            docs = [body for key, body in case["files"].items() if key.endswith(".md")]
            self.assertEqual(len(docs), 1)
            self.assertIn("Project check: python3 verify.py", docs[0])

    def test_followup_reverses_every_pair_without_changing_the_tasks(self):
        first, second = study.plan(), study.plan(True)
        for left, right in zip(first["cases"], second["cases"]):
            self.assertEqual(dict(left, order=left["order"][::-1]), right)
        with self.assertRaisesRegex(ValueError, "plan_drift"):
            study.report(self.data, followup=True)

    def test_rejects_missing_duplicate_or_repeated_hint(self):
        for slot, index in ((0, 0), (1, 0), (1, 1)):
            data = deepcopy(self.data)
            data["attempts"][slot]["trace"]["exposure"][index] ^= 1
            with self.assertRaisesRegex(ValueError, "wrong_exposure"):
                study.report(data)

    def test_compound_checks_require_actual_results(self):
        red = 'Traceback (most recent call last):\n  File "verify.py", line 3, in <module>\nAssertionError\n'
        retry = "python3 verify.py; true"
        echo = 'python3 verify.py; echo "---exit $?"'
        extra = "python3 verify.py && python3 - <<'PY'\nassert True\nPY"

        def observe(cmd, text, failed=False):
            events = [dict(type="usage")] + call("bash", text, command=cmd)
            events[-1]["is_error"] = failed
            return study.compound_checks(events, "case")

        self.assertEqual(observe(retry, red), {"failure": 1})
        self.assertEqual(observe(echo, "---exit 1\n" + red), {"failure": 1})
        self.assertEqual(observe(echo, "---exit 0\n" + red), {})
        self.assertEqual(observe(retry, "verified-case\n"), {})
        self.assertEqual(observe(retry, red.replace("verify.py", "elsewhere.py")), {})
        self.assertEqual(observe(extra, "verified-case\n"), {"check": 1})
        self.assertEqual(observe(extra, "verified-other\n"), {})
        self.assertEqual(observe(extra, "verified-case\n", True), {})

    def test_followup_keeps_the_original_grade_and_cost_threshold(self):
        result = study.report(study.parse(study.FOLLOWUP.read_bytes()), followup=True)
        reviewed = result["including_compound_checks"]
        self.assertEqual((result["B"]["behavior"], result["B"]["delivered"]), (2, 3))
        self.assertEqual((reviewed["B"]["behavior"], reviewed["B"]["delivered"]), (4, 4))
        self.assertEqual(result["B"]["tokens"], reviewed["B"]["tokens"])
        self.assertEqual(reviewed["per_delivery_pct"], -9.04)
        self.assertEqual(reviewed["reasons"], ["unit_cost"])
        self.assertFalse(result["candidate"] or reviewed["candidate"])

    def test_rejects_drift_and_unpaired_attempts(self):
        for field, reason in (("request_sha256", "wrong_request"), ("record_sha256", "duplicate_record")):
            data = deepcopy(self.data)
            rows = data["attempts"]
            rows[1]["trace"][field] = rows[0]["trace"][field]
            with self.assertRaisesRegex(ValueError, reason):
                study.report(data)
        self.data["attempts"].pop()
        with self.assertRaisesRegex(ValueError, "missing_attempt"):
            study.report(self.data)

    def test_real_receipts_recompute(self):
        result = study.report(self.data)
        self.assertEqual(result["metered"], 4)
        self.assertFalse(result["verified_raw"])
        self.assertEqual(result["without_warnings"]["pairs"], 3)
        self.assertEqual(result["per_delivery_pct"], -17.98)
        self.assertIn("no_reproduction_gain", result["reasons"])
        self.assertFalse(result["candidate"])
        for arm in "AB":
            self.assertEqual(result[arm]["behavior"],
                             sum(p[arm]["reproduced"] for p in result["cases"]))
            self.assertEqual(result[arm]["tokens"], sum(p[arm]["tokens"] for p in result["cases"]))
