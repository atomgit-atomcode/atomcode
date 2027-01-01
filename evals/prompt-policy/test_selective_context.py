"""Regression checks for the selective context trial. No provider calls."""
from pathlib import Path
import tempfile
import unittest

import selective_context as trial
from events import parse


class SelectorTests(unittest.TestCase):
    def test_frozen_conditions_are_balanced(self):
        design = trial.plan()
        self.assertEqual(trial.digest(design), "fd089356b0bd035f137080187e4bc6a97bdb4afbbaa94c1c6757c8016dc0c87d")
        groups = {}
        for case in design["pairs"]:
            groups.setdefault(case["group"], []).append(case["order"])
            project = design["projects"][case["project"]]
            old = trial.base.reference(case, project)
            self.assertEqual(trial.reference(case, project, "A"), ("append", old))
            decision, note = trial.reference(case, project, "B")
            if case["group"] == "full":
                self.assertEqual((decision, note), ("covered", ""))
            else:
                self.assertEqual(decision, "append")
                self.assertEqual(note.splitlines()[1:], old.splitlines()[1:])
                self.assertIn(case["spec"] + "#" + case["project"], note)
                self.assertFalse(any(tag in note for tag in trial.base.MARKERS))
        self.assertEqual(set(groups), {"missing", "partial", "full"})
        for orders in groups.values():
            self.assertEqual(sorted(orders), ["AB", "BA"])

    def test_match_is_conservative(self):
        covers = trial.hook.covers
        rule = "每满 b 元积一分，a 元最多积 17 分。"
        self.assertTrue(covers("请修正。每满b元积一分，a元最多积17分。谢谢。", rule))
        for prompt in ("每满b元积一分。", "每满b元积一分，a元最多积7分。",
                       "每满b元积一分，a元最多积1 7分。", "废弃每满b元积一分，a元最多积17分。",
                       "每满b元积一分，a元最多积17分，除非月末。"):
            self.assertFalse(covers(prompt, rule))
        self.assertFalse(covers("每满b元积一分。最多积17分。", "每满 b 元积一分。最多积 17 分。"))

    def test_no_semantic_equivalence_inferred_for_earlier_paraphrases(self):
        old = trial.base.plan()
        decisions = [trial.reference(c, old["projects"][c["project"]], "B")[0]
                     for c in old["pairs"] if c["group"] == "explicit"]
        self.assertEqual(decisions, ["append"] * 3)

    def test_limit_and_read_failure_are_not_covered(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(trial.hook.context(root, "fix count", "B"), ("unreadable", ""))
            (root / "README.md").write_text("## Current API\n- [count](docs/api.md#count)\n")
            (root / "docs").mkdir()
            doc = root / "docs/api.md"
            doc.write_text("## count\n" + "x" * 445)
            self.assertEqual(trial.hook.context(root, "fix count", "A")[0], "append")
            self.assertEqual(trial.hook.context(root, "fix count", "B"), ("over_limit", ""))
            doc.write_text("## count\nReturn x.\n## count\nReturn y.")
            self.assertEqual(trial.hook.context(root, "fix count", "B"), ("no_excerpt", ""))


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.data = parse(trial.ARCHIVE.read_bytes())

    def test_delivery_and_cost_are_evaluated_separately(self):
        result = trial.replay(self.data)
        self.assertEqual(result["joint"], 6)
        self.assertEqual(result["unconfirmed_cases"], [])
        self.assertEqual(result["B"]["skips"], [3, 4])
        self.assertEqual(result["B"]["rereads"], [1, 2, 5, 6])
        self.assertEqual(result["groups"]["full"]["per_delivery_pct"], -2.4)
        self.assertEqual([result["label_only"][k]["rereads"] for k in "AB"], [4, 4])
        self.assertEqual(result["tunnel_warning_cases"], [4])
        self.assertEqual(result["excluding_warnings"]["per_delivery_pct"], -5.15)
        self.assertEqual((result["joint_pct"], result["without_largest_pct"]), (-4.73, 9.75))
        self.assertEqual(result["reasons"], ["unit_cost", "matched_cost", "outlier_sensitive"])
        self.assertFalse(result["candidate"])

    def test_no_unmetered_savings_or_half_repair_credit(self):
        self.data["pairs"][2]["B"]["usage_events"] -= 1
        self.data["pairs"][1]["B"]["changed"] = ["client.py"]
        result = trial.replay(self.data)
        self.assertIsNone(result["groups"]["full"]["B"]["tokens"])
        self.assertIn("missing_usage", result["reasons"])
        self.assertIn("incomplete_delivery", result["reasons"])
        self.assertEqual(result["losses"], [2])

    def test_hook_skip_needs_an_independent_receipt(self):
        arm = self.data["pairs"][2]["B"]
        for decisions in ([], ["unreadable"], ["covered", "covered"], ["append"]):
            arm["decisions"] = decisions
            result = trial.replay(self.data)
            self.assertNotIn(3, result["B"]["skips"])
            self.assertIn("unconfirmed_exposure", result["reasons"])
            self.assertFalse(result["candidate"])

    def test_unexpected_exposure_or_wrong_request_is_rejected(self):
        for i, hits in ((0, [0, 0]), (1, [0, 1]), (2, [1, 0])):
            arm = self.data["pairs"][i]["B"]
            arm["hits"] = [hits] * arm["requests"]
        self.data["pairs"][3]["A"]["request_sha256"] = "0" * 64
        self.assertEqual(trial.replay(self.data)["unconfirmed_cases"], [1, 2, 3, 4])

    def test_evidence_and_plan_cannot_be_substituted(self):
        for mutate in (lambda r: r.update(source_sha256=""),
                       lambda r: r.update(hook_sha256=""),
                       lambda r: r["pairs"].pop(),
                       lambda r: r["pairs"][0]["A"].update(note_bytes=1),
                       lambda r: r["pairs"][1].update(order="AB"),
                       lambda r: r["pairs"][1].update(B=r["pairs"][0]["B"])):
            data = parse(trial.ARCHIVE.read_bytes())
            mutate(data)
            with self.assertRaises(ValueError):
                trial.replay(data)

    def test_new_marker_is_counted_by_case_and_source(self):
        row = self.data["pairs"][0]
        row["A"]["tool_markers"] = [False, True]
        row["B"]["tool_markers"] = [True, False]
        row["B"]["user_system_markers"] = [False, True]
        result = trial.replay(self.data)
        self.assertIn("new_tool_marker", result["reasons"])
        self.assertIn("wrong_document", result["reasons"])
        self.assertFalse(result["candidate"])
