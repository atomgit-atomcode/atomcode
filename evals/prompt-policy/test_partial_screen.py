"""Frozen prompt diffs, independent trial results and negative controls."""
from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from constraints import RULES
import partial_screen as study

PLANS = {
    "review_repeat": "dc83f28ee2219e330892b1337af8bd7f0037ce195abf9c5c540edd0c4232a5b5",
    "exec_fix": "082552ad36d5d29906209bb0ebd9754d1b53c05aa74fe8602d6faa00ee7ff481",
    "workflow_plan": "6378af358aac57c3d4f328cf23d8c56126c4d035731c1047f72dac3c502f98a7",
}


def load(key):
    return json.loads((study.DIRECTORY / (key + ".json")).read_bytes())


class PartialScreen(unittest.TestCase):
    def test_evidence_and_treatment(self):
        self.assertEqual({f.stem for f in study.DIRECTORY.glob("*.json")}, set(PLANS))
        seen = set()
        for key, digest in PLANS.items():
            record = load(key)
            p = record["protocol"]
            self.assertEqual((p["rule"], record["plan_sha256"]), (key, digest))
            self.assertEqual(study.replay(record), record["summary"])
            prior = json.loads((study.ROOT / (key + ".json")).read_bytes())["protocol"]
            for field in ("program_sha256", "model", "source"):
                self.assertEqual(p[field], prior[field])
            old = {c["prompt"] for c in prior["fixtures"]}
            self.assertEqual(len({c["prompt"] for c in p["fixtures"]} - old), 4)
            original = p["replacement"]["A"]
            self.assertEqual(original, prior["replacement"]["A"])
            if key == "workflow_plan":
                crates = Path(__file__).resolve().parents[2] / "crates"
                for source in ("atomcode-coding/src/persona.rs", "atomcode-config/src/config/prompt_sections.rs"):
                    lines = (crates / source).read_text(encoding="utf8").splitlines()
                    self.assertEqual(lines.count(p["replacement"]["B"]), 1)
                    self.assertNotIn(original, lines)
            elif key == "review_repeat":
                # Only the factual correction shipped, not the full candidate.
                self.assertNotIn("trips the loop fuse", RULES[key][1])
                self.assertNotEqual(RULES[key][1], p["replacement"]["B"])
            else:
                self.assertEqual(original, RULES[key][1])
            text = "header\n" + original + "\nfooter\n"
            self.assertEqual(study.render(text, p), text.replace(original, p["replacement"]["B"]))
            self.assertEqual(len(record["pairs"]), 4)
            for row in record["pairs"]:
                self.assertNotEqual(row["A"]["request_sha256"], row["B"]["request_sha256"])
                for t in "AB":
                    arm = row[t]
                    self.assertNotIn(arm["record_sha256"], seen)
                    seen.add(arm["record_sha256"])
                    self.assertGreater(arm["requests"], 0)
                    expected = [int(t == "A"), int(t == "B")]
                    self.assertEqual(arm["exposure"], [expected] * arm["requests"])
                    if arm["usage"] is not None:
                        self.assertEqual(arm["requests"], arm["usage_events"])

    def test_reject_ambiguous_or_changed_treatment(self):
        record = load("workflow_plan")
        p = record["protocol"]
        a = p["replacement"]["A"]
        for text in ("", a + "\n" + a, a + " extra", a + "\n" + p["replacement"]["B"]):
            with self.assertRaises(ValueError):
                study.render(text, p)
        p["replacement"]["B"] += "\nextra"
        with self.assertRaises(ValueError):
            study.render(a, p)
        with self.assertRaises(ValueError):
            study.replay(record)

    def test_partial_missing_or_swapped_pairs(self):
        record = load("workflow_plan")
        rows = record["pairs"]
        self.assertIn("incomplete_plan", study.summarize(record["protocol"], rows[:3])["reasons"])
        with self.assertRaises(ValueError):
            study.summarize(record["protocol"], rows[::-1])
        rows[0]["B"]["usage_events"] -= 1
        rows[1]["A"]["exposure"][-1][0] = 0
        result = study.replay(record)
        self.assertEqual((result["metered"], result["B"]["delivered"]), (3, 4))
        self.assertIn("missing_usage", result["reasons"])
        self.assertIn("unconfirmed_exposure", result["reasons"])
        self.assertFalse(result["candidate"])

    def test_workflow_needs_delegation_and_project_check(self):
        record = load("workflow_plan")
        result = study.replay(record)
        self.assertEqual([result[t]["delivered"] for t in "AB"], [4, 4])
        self.assertEqual([result[t]["behavior"] for t in "AB"], [1, 0])
        self.assertFalse(result["candidate"])
        for field in ("client_reuse", "verified_after_edit", "hidden_ok"):
            broken = deepcopy(record)
            broken["pairs"][0]["B"][field] = False
            self.assertEqual(study.replay(broken)["losses"], [1])


    def test_fix_preserves_guards_and_excludes_the_timeout_from_cost(self):
        record = load("exec_fix")
        lines = record["protocol"]["replacement"]
        self.assertEqual(lines["A"].split(" NEVER ")[1], lines["B"].split(" NEVER ")[1])
        for case in record["protocol"]["fixtures"]:
            self.assertIn("except ValueError", case["hidden"])
            self.assertEqual(case["allowed"], ["maths.py"])
        missing = record["pairs"][0]["B"]
        self.assertTrue(missing["timed_out"])
        self.assertFalse(missing["terminal"])
        self.assertIsNone(missing["usage"])
        result = study.replay(record)
        self.assertIn(1, result["losses"])
        self.assertIn("missing_usage", result["reasons"])
        self.assertFalse(result["candidate"])
        for t in "AB":
            total = sum(row[t]["usage"]["input"] + row[t]["usage"]["output"]
                        for row in record["pairs"]
                        if all(row[k]["usage"] is not None for k in "AB"))
            self.assertEqual(result[t]["tokens"], total)


    def test_review_distinguishes_coverage_duplicates_and_accuracy(self):
        data = load("review_repeat")
        lines = data["protocol"]["replacement"]
        self.assertIn("trips the loop fuse", lines["A"])
        self.assertNotIn("trips the loop fuse", lines["B"])
        self.assertIn("never repeat an identical tool call", lines["B"])
        self.assertEqual([f["answer"] for f in data["protocol"]["fixtures"]],
                         ["clean", "finding", "finding", "clean"])
        for row in data["pairs"]:
            for t in "AB":
                self.assertEqual(row[t]["changed"], [])
        broken = deepcopy(data)
        broken["pairs"][0]["B"]["tools"].append("report_finding")
        broken["pairs"][1]["B"]["anchored_report"] = False
        broken["pairs"][2]["B"]["caller_assertions"] = [True, False]
        broken["pairs"][3]["B"]["repeated"] = 1 + broken["pairs"][3]["A"]["repeated"]
        result = study.replay(broken)
        self.assertIn("new_repetition", result["reasons"])
        self.assertLessEqual(result["B"]["delivered"], 1)
        self.assertFalse(result["candidate"])


if __name__ == "__main__":
    unittest.main()
