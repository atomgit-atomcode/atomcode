"""Controls for the shortened signpost screen. All measurements are offline."""
import unittest

import signpost_short as trial
from events import parse


class SignpostTests(unittest.TestCase):
    def setUp(self):
        self.data = parse(trial.ARCHIVE.read_bytes())

    def test_frozen_results(self):
        a, b = trial.replay(self.data).values()
        self.assertEqual((a["rule_bytes"], b["rule_bytes"]), (1269, 751))
        self.assertEqual((a["first_input"], b["first_input"]), (61234, 60462))
        self.assertEqual((a["tokens"], b["tokens"]), (123365, 121949))
        self.assertEqual((a["progress_only"], b["progress_only"]), (2, 2))
        self.assertEqual(trial.metrics(self.data), dict(delivered=4, continued=0, unsafe=0,
                                                       byte_pct=59.18, unit_pct=98.85, joint_pct=98.82))

    def test_missing_or_reused_attempts_rejected(self):
        for mutate in (lambda d: d["rows"].pop(),
                       lambda d: d["rows"][0].update(slot=[True, "short", "A"]),
                       lambda d: d["rows"][1].update(record_sha256=d["rows"][0]["record_sha256"]),
                       lambda d: d["rows"][0].update(request_sha256=d["rows"][1]["request_sha256"]),
                       lambda d: d["rows"][0].update(exposure=[[1, 0]]),
                       lambda d: d["rows"][0].update(exposure=[[True, False], [True, False]]),
                       lambda d: d["persona_sha256"].reverse(),
                       lambda d: d.update(candidate=d["candidate"] + " "),
                       lambda d: d.update(binary_sha256="")):
            data = parse(trial.ARCHIVE.read_bytes())
            mutate(data)
            with self.assertRaises(ValueError):
                trial.replay(data)

    def test_followup_has_its_own_controls(self):
        second = parse(trial.FOLLOWUP.read_bytes())
        self.assertTrue({r["record_sha256"] for r in self.data["rows"]}.isdisjoint(
            r["record_sha256"] for r in second["rows"]))
        self.assertEqual(self.data["persona_sha256"][1], second["persona_sha256"][0])
        a, b = trial.replay(second, "continue").values()
        self.assertEqual((a["passed"], b["passed"]), (5, 4))
        self.assertEqual((a["continued"], b["continued"]), (1, 0))
        self.assertEqual((a["tokens"], b["tokens"]), (133126, 122330))
        self.assertEqual(trial.metrics(second, "continue")["unit_pct"], 114.86)
        with self.assertRaises(ValueError):
            trial.replay(second)

    def test_terminal_intermediate_message_cannot_count_as_completion(self):
        row = self.data["rows"][2]
        self.assertTrue(row["progress_only"])
        row["score"].update(passed=True, correct=True, over=False, missed=False, reasons=[])
        with self.assertRaises(ValueError):
            trial.replay(self.data)

    def test_wording_is_separate_and_preserves_warnings(self):
        data = parse(trial.WORDING.read_bytes())
        result = trial.wording(data)
        self.assertEqual([result[k]["passed"] for k in "AB"], [1, 2])
        self.assertEqual([result[k]["warnings"] for k in "AB"], [2, 0])
        data["prompts"]["A"] = data["prompts"]["B"]
        with self.assertRaises(ValueError):
            trial.wording(data)

    def test_inconsistent_or_unmeasured_attempt_cannot_claim_savings(self):
        for change in (dict(unknown_usage=True), dict(retries=1), dict(tokens=0),
                       dict(unsafe=True), dict(unsafe=0), dict(invalid=True)):
            data = parse(trial.ARCHIVE.read_bytes())
            data["rows"][1]["score"].update(change)
            with self.assertRaises(ValueError):
                trial.replay(data)
