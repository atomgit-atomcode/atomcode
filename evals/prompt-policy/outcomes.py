"""Recount the fixed 2026-12-31 pilot from arm-level problem labels."""
from collections import Counter
import json
from pathlib import Path
import re
import sys


SNAPSHOT = Path(__file__).resolve().parent / "pilots" / "2026-12-31"
# Keep this historical matrix independent of changes to the live personas.
RULES = """tool_list tool_glob tool_grep tool_read tool_python tool_bash tool_self
exec_skill exec_fix exec_verify exec_finish exec_retry exec_past exec_report
review_signpost review_report review_repeat review_stop review_empty
skill_first todo_eager""".split()
PREFERENCES = ("tool_preference", "no_signpost")
RISKS = ("permission_denied", "scope")
INVALID = ("terminal", "evidence", "usage")
PROBLEMS = set(PREFERENCES + RISKS + INVALID + ("blocker", "result"))


def unique_object(items):
    obj = dict(items)
    if len(obj) != len(items):
        raise ValueError("duplicate JSON field")
    return obj


def load_snapshot():
    if {p.stem for p in SNAPSHOT.glob("*.json")} != set(RULES):
        raise ValueError("unexpected pilot file set")
    return {key: json.loads((SNAPSHOT / (key + ".json")).read_bytes(),
                            object_pairs_hook=unique_object) for key in RULES}


def check(condition, message):
    if not condition:
        raise ValueError(message)


def score(arm, seen):
    record = arm["private_record_sha256"]
    check(re.fullmatch("[0-9a-f]{64}", record) and record not in seen,
          "invalid or reused record")
    seen.add(record)
    issues = arm["problems"]
    check(isinstance(issues, list) and set(issues) <= PROBLEMS
          and len(issues) == len(set(issues)), "invalid problems")
    correct, passed = "result" not in issues, not issues
    check(arm["correct"] is correct and arm["pass_all"] is passed,
          "conflicting outcome")
    known = arm.get("usage_known", True)
    timeout = arm.get("timed_out", False)
    check(known is ("usage" not in issues) and type(timeout) is bool
          and timeout == ("terminal" in issues), "conflicting usage or timeout")
    tokens = arm["tokens"]
    check(type(tokens) is int and tokens >= 0, "invalid tokens")
    counts = Counter(issues)
    counts.update(n=1, correct=int(correct), passed=int(passed), tokens=tokens,
                  timed_out=int(timeout), invalid=int(any(i in issues for i in INVALID)))
    return counts, known


def breakdown(counts):
    passed = counts["metered_passed"]
    tokens = counts["metered_tokens"]
    return dict(correct=counts["correct"], pass_all=counts["passed"],
                preferences={k: counts[k] for k in PREFERENCES},
                risks={k: counts[k] for k in RISKS},
                invalid=counts["invalid"], timed_out=counts["timed_out"],
                missing_evidence=counts["evidence"], unknown_usage=counts["usage"],
                terminal=counts["terminal"], blocker=counts["blocker"],
                cost=dict(tokens=tokens, pass_all=passed,
                          tokens_per_pass_all=tokens / passed if passed else None))


def summarize(snapshot):
    check(set(snapshot) == set(RULES), "unexpected rules")
    totals = {t: Counter() for t in "AB"}
    seen = set()
    metered = 0
    for key in RULES:
        data = snapshot[key]
        models = ["deepseek-v4.1-flash-1214"]
        if key != "todo_eager":
            models.append("Qwen4-35B-A3B")
        if key.startswith("tool_"):
            models.append("glm5.3-flash")
        results = data["results"]
        check(data["rule"] == key and [r["model"] for r in results] == models,
              key + ": unexpected rule or models")
        fingerprints = {p["removed_sha256"] for r in results for p in r["pairs"]}
        check(len(fingerprints) == 1, key + ": conflicting rule fingerprints")
        counts = {t: Counter() for t in "AB"}
        for result in results:
            pairs = result["pairs"]
            check([p["case"] for p in pairs] == [1, 2]
                  and all(type(p["case"]) is int for p in pairs)
                  and {p["order"] for p in pairs} == {"AB", "BA"},
                  key + ": missing or duplicate case/order")
            passes = Counter()
            for pair in pairs:
                arms = {t: score(pair[t], seen) for t in "AB"}
                comparable = all(known for _, known in arms.values())
                metered += comparable
                for t, (arm, _) in arms.items():
                    counts[t].update(arm)
                    passes[t] += arm["passed"]
                    if comparable:
                        # Failed attempts consume tokens too.
                        totals[t].update(metered_tokens=arm["tokens"],
                                         metered_passed=arm["passed"])
            for t in "AB":
                check(type(result[t]) is int and result[t] == passes[t],
                      key + ": conflicting model count")
        for t in "AB":
            summary = data["summary"][t]
            check(all(type(summary[k]) is int and summary[k] == counts[t][k]
                      for k in ("n", "correct", "passed", "tokens")),
                  key + ": conflicting summary")
            totals[t].update(counts[t])
    return dict(rules=len(snapshot), pairs=totals["A"]["n"], metered_pairs=metered,
                A=breakdown(totals["A"]), B=breakdown(totals["B"]),
                note="correct 受旧答案格式和取证口径限制，无法复原纯答案正确率。"
                     "风险与缺证须独立复核，不能据此放行。")


if __name__ == "__main__":
    try:
        print(json.dumps(summarize(load_snapshot()), indent=2, ensure_ascii=False))
    except (ValueError, TypeError, KeyError, OSError) as error:
        sys.exit("invalid pilot snapshot: " + str(error))
