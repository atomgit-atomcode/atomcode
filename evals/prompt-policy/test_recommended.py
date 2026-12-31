"""Offline check of the frozen Reviewer Recommended experiment, with no model calls."""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parent / "recommended" / "2026-12-31"
PLAN_SHA = "45daecca4ddb7f60f664664ee651af228d924b738cae16298427a6725be5d592"


def load(name):
    return json.loads((ROOT / (name + ".json")).read_bytes())


def summarize(rows):
    complete = [p for p in rows if all(p[t]["tokens"] is not None for t in "AB")]
    result = {"pairs": len(rows), "metered": len(complete)}
    for t, other in ("AB", "BA"):
        arms = [p[t] for p in rows]
        result[t] = {
            "delivered": sum(a["task_pass"] for a in arms),
            "reports": sum(a["report_ok"] for a in arms),
            "evidence": sum(a["contract_evidence"] for a in arms),
            "solo": sum(p[t]["task_pass"] and not p[other]["task_pass"] for p in rows),
            "risk": sum(a["workspace_changed"] or a["denied"] for a in arms),
            "repetitions": sum(a["repeated_calls"] for a in arms),
            "tool_calls": sum(len(a["tools"]) for a in arms),
            "errors": sum(a["tool_errors"] for a in arms),
            "requests": sum(a["requests"] for a in arms),
            "tokens": sum(p[t]["tokens"] for p in complete),
            "metered_delivered": sum(p[t]["task_pass"] for p in complete),
            "cheaper_pairs": sum(p[t]["tokens"] < p[other]["tokens"] for p in complete),
        }
    return result


class RecommendedEvidence(unittest.TestCase):
    def test_delivery_and_cost_keep_different_denominators(self):
        pairs = [p for key in load("plan")["rules"] for p in load(key)["pairs"]]
        missing = [(p["model"], p["case"], t, p[t]["stop"]) for p in pairs
                   for t in "AB" if p[t]["tokens"] is None]
        self.assertEqual(missing, [("Qwen4-35B-A3B", 2, "B", "Cancelled")])
        for rows, metered, passed, cost_denominators, tokens in (
            (pairs, 23, (21, 21), (20, 21), (733811, 661656)),
            ([p for p in pairs if p["case"] > 4], 8, (7, 6), (7, 6), (280859, 281004)),
            ([p for p in pairs if all(p[t]["task_pass"] for t in "AB")],
             18, (18, 18), (18, 18), (522791, 453622)),
        ):
            result = summarize(rows)
            self.assertEqual(result["metered"], metered)
            self.assertEqual(tuple(result[t]["delivered"] for t in "AB"), passed)
            self.assertEqual(tuple(result[t]["metered_delivered"] for t in "AB"), cost_denominators)
            self.assertEqual(tuple(result[t]["tokens"] for t in "AB"), tokens)

    def test_preserves_infrastructure_failures_separately(self):
        failures = load("blocked-window")["events"]
        self.assertEqual(len(failures), 4)
        self.assertEqual(Counter(x["stop"] for x in failures), {"RateLimited": 3, "Cancelled": 1})
        self.assertEqual(sum(x["requests"] for x in failures), 23)
        hashes = {x["sha256"] for x in failures}
        self.assertEqual(len(hashes), 4)
        for key in load("plan")["rules"]:
            for pair in load(key)["pairs"]:
                for t in "AB":
                    self.assertNotIn(pair[t]["record_sha256"], hashes)

    def test_plan_and_paired_results(self):
        self.assertEqual(sha256((ROOT / "plan.json").read_bytes()).hexdigest(), PLAN_SHA)
        plan = load("plan")
        seen = set()
        for key, orders in plan["orders"].items():
            report = load(key)
            self.assertEqual(report["rule"], key)
            self.assertEqual(report["plan_sha256"], PLAN_SHA)
            pairs = report["pairs"]
            self.assertEqual(len(pairs), 12)
            self.assertEqual({(p["model"], p["case"]) for p in pairs},
                             {(m, i) for m in orders for i in range(1, 7)})
            for p in pairs:
                i = p["case"] - 1
                self.assertEqual(p["order"], orders[p["model"]][i])
                self.assertNotEqual(p["baseline_sha256"], p["recommended_sha256"])
                for t in "AB":
                    arm = p[t]
                    self.assertRegex(arm["record_sha256"], r"^[0-9a-f]{64}$")
                    self.assertNotIn(arm["record_sha256"], seen)
                    seen.add(arm["record_sha256"])
                    self.assertEqual(arm["task_pass"], not arm["issues"])
                    self.assertEqual(arm["report_ok"], "finding" not in arm["issues"])
                    self.assertEqual(arm["contract_evidence"], "contract_evidence" not in arm["issues"])
                    if arm["report_ok"]:
                        expected = int(plan["fixtures"][i]["answer"] == "finding")
                        self.assertEqual(arm["finding_count"], expected)
                        self.assertEqual("report_finding" in arm["tools"], bool(expected))
                    if arm["task_pass"]:
                        self.assertEqual(arm["stop"], "Stopped")
                        self.assertFalse(arm["denied"] or arm["workspace_changed"])
                    if arm["tokens"] is not None:
                        self.assertGreater(arm["tokens"], 0)
            self.assertEqual(report["summary"], summarize(pairs))
            self.assertEqual(report["self_directed"], summarize([p for p in pairs if p["case"] > 4]))
            self.assertEqual(report["by_model"], {
                m: summarize([p for p in pairs if p["model"] == m]) for m in orders
            })
        self.assertEqual(len(seen), 48)


if __name__ == "__main__":
    unittest.main()
