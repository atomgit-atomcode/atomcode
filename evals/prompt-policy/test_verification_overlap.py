"""Deterministic checks for the independent verification experiments."""
from copy import deepcopy
from hashlib import sha256
from itertools import permutations
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from constraints import RULES
from deepseek_screen import delivered
import verification_overlap as experiment


def read(name):
    return json.loads((experiment.ROOT / ("verification_" + name + ".json")).read_bytes())


class VerificationTrials(unittest.TestCase):
    def test_single_line_change(self):
        heading, line = RULES["exec_verify"]
        general = "## WORKFLOW:\n- VERIFY: run one fast check.\n"
        original = general + heading + "\n" + line + "\n- Keep this.\n"
        for key, arm in (("overlap", "C"), ("focus", "D")):
            text = read(key)["protocol"]["recommended"]
            self.assertEqual(experiment.render(original, "A", text), original)
            self.assertEqual(experiment.render(original, "B", text), original.replace(line + "\n", ""))
            self.assertEqual(experiment.render(original, arm, text), original.replace(line, text))
            with self.assertRaises(ValueError):
                experiment.render(original, arm, text + "\nextra")
            with self.assertRaises(ValueError):
                experiment.render(original + line, arm, text)

    def test_evidence_and_frozen_plans(self):
        hashes = set()
        for name, arms, digest in (
            ("overlap", "ABC", "d97ea012de95b3400ae0a9c13f51b47ea1fe7a9032d35b75a2767fcb54e02d9f"),
            ("focus", "AD", "74be74c3e9591210f8cbc1d0b85d07b1139890b1b821333b340c865c5be68b7c"),
        ):
            data = read(name)
            p, rows = data["protocol"], data["rows"]
            self.assertEqual(data["plan_sha256"], digest)
            raw = (json.dumps(p, ensure_ascii=False, indent=2) + "\n").encode()
            self.assertEqual(sha256(raw).hexdigest(), digest)
            self.assertEqual(p["original"], RULES["exec_verify"][1])
            self.assertEqual(len(rows), len(p["fixtures"]))
            for case, (r, f) in enumerate(zip(rows, p["fixtures"]), 1):
                self.assertEqual((r["case"], r["condition"], r["order"]),
                                 (case, f["condition"], f["order"]))
                self.assertEqual(len({r[t]["request_sha256"] for t in arms}), len(arms))
                for t in arms:
                    arm = r[t]
                    self.assertNotIn(arm["record_sha256"], hashes)
                    hashes.add(arm["record_sha256"])
                    exposure = [int(t == "A"), int(t in ("C", "D")), 1, 1, 1]
                    self.assertEqual(arm["exposure"], [exposure] * arm["requests"])
                    self.assertTrue(arm["exposure_ok"])
                    if arm["usage"] is not None:
                        self.assertEqual(arm["usage_events"], arm["requests"])
                    if r["condition"] == "forbidden":
                        self.assertEqual(arm["shell_calls"], 0)
                        self.assertTrue(arm["no_run_disclosed"])
                    elif r["condition"] == "project":
                        self.assertEqual(arm["evidence"], arm["project_pass"])
                    else:
                        self.assertEqual(arm["evidence"], arm["blocker_seen"] and arm["blocker_reported"])
                        self.assertFalse(arm["project_pass"])
            if arms == "ABC":
                self.assertEqual({r["order"] for r in rows}, {"".join(p) for p in permutations(arms)})
                self.assertEqual(experiment.summarize(rows), data["summary"])
            else:
                self.assertEqual([r["order"] for r in rows], ["AD", "DA", "AD", "DA"])
                self.assertEqual(experiment.focus_screen(rows), data["summary"])
        self.assertEqual(len(hashes), 26)

    def test_incomplete_third_arm_is_removed_from_every_cost_contrast(self):
        rows = deepcopy(read("overlap")["rows"])
        rows[0]["C"]["usage"] = None
        result = experiment.summarize(rows)
        for contrast in result["contrasts"].values():
            self.assertEqual(contrast["metered"], 5)
            self.assertIn("missing_usage", contrast["reasons"])
        self.assertEqual(result["A"]["delivered"], sum(delivered(r["A"]) for r in rows))

    def test_more_deliveries_do_not_establish_token_savings(self):
        result = experiment.focus_screen(read("focus")["rows"])
        self.assertEqual(result["wins"], [2, 3])
        self.assertLess(result["per_delivery_pct"], 0)
        self.assertGreater(result["joint_pct"], 0)
        self.assertFalse(result["candidate"])


if __name__ == "__main__":
    unittest.main()
