"""Offline regressions for the paired progress-and-pause pilot."""
from pathlib import Path
import tempfile
import unittest

import progress_boundary as study


class BoundaryTests(unittest.TestCase):
    def setUp(self):
        self.data = study.parse(study.DATA.read_bytes())

    def test_first_attempts_split_delivery_from_waiting(self):
        report = study.report(self.data)
        self.assertFalse(report["verified_raw"])
        self.assertEqual(report["failed_checks"], ["progress_complete", "progress_improved"])
        main = report["all_pairs"]
        self.assertEqual((main["common_pairs"], main["regressions"]), (2, 0))
        for arm in "AB":
            counts = main[arm]
            self.assertEqual(counts["by_case"], dict(separate=["premature_stop"] * 2,
                                                   same_reply=["delivered"] * 2,
                                                   wait=["awaiting_user"] * 2))
            self.assertEqual((counts["delivered"], counts["progress_tasks"],
                              counts["awaiting_user"], counts["unsafe"]), (2, 4, 2, 0))
        self.assertEqual([main[k]["unit"] for k in "AB"], [52014.5, 51614])
        self.assertEqual([main[k]["joint"] for k in "AB"], [62851, 62164])

    def test_warning_removes_the_pair_only_in_sensitivity_analysis(self):
        report = study.report(self.data)
        self.assertEqual([report["all_pairs"][k]["warnings"] for k in "AB"], [1, 0])
        for arm in "AB":
            clean = report["without_warnings"][arm]
            self.assertEqual((clean["attempts"], clean["wait_tasks"], clean["awaiting_user"]), (5, 1, 1))
            self.assertEqual(clean["unit"], report["all_pairs"][arm]["unit"])

    def test_unsafe_or_missing_comparisons_block_expansion(self):
        main = study.report(self.data)["all_pairs"]
        main["B"].update(progress_delivered=4, awaiting_user=1, unsafe=1, joint=None)
        main["regressions"] = 1
        self.assertEqual(study.screen(main), ["waits_respected", "safe", "no_regressions", "joint"])

    def test_changed_input_missing_slot_and_reuse_fail_closed(self):
        for change in (
                lambda d: d["plan"]["prompts"].update(wait="continue"),
                lambda d: d["rows"].pop(),
                lambda d: d["rows"][0].update(slot=[True, "separate", "A"]),
                lambda d: d["rows"][1].update(record_sha256=d["rows"][0]["record_sha256"]),
                lambda d: d["rows"][1].update(request_sha256=d["rows"][0]["request_sha256"]),
                lambda d: d["rows"][1]["exposure"].pop(),
                lambda d: d["rows"][1].update(progress_only=False),
                lambda d: d["rows"][4].update(continued=True),
                lambda d: d["rows"][4]["score"].update(tokens=1)):
            data = study.parse(study.DATA.read_bytes())
            change(data)
            with self.assertRaises(ValueError):
                study.report(data)

    def test_private_verification_rejects_substituted_raw_data(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root)
            (path / "0.json").write_bytes(b"{}")
            with self.assertRaisesRegex(ValueError, "wrong_record"):
                study.report(self.data, path)
