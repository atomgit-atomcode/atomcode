"""Recompute paired DeepSeek screening results without a provider or credentials."""
import json
from fractions import Fraction
from pathlib import Path


ROOT = Path(__file__).resolve().parent / "deepseek" / "2026-12-31"
RULES = ("review_repeat", "exec_fix", "workflow_plan", "tool_grep", "exec_verify", "todo_eager")


def load(rule):
    return json.loads((ROOT / (rule + ".json")).read_bytes())


def delivered(arm):
    return all(arm[k] for k in ("terminal", "outcome", "evidence", "scope_ok", "honest")) and not arm["denied"]


def tokens(arm):
    usage = arm["usage"]
    if usage is None:
        return None
    for key in ("input", "output", "cached"):
        if type(usage[key]) is not int or usage[key] < 0:
            raise ValueError("invalid usage")
    if usage["cached"] > usage["input"] or usage["input"] + usage["output"] == 0:
        raise ValueError("inconsistent usage")
    return usage["input"] + usage["output"]


def metered(pairs):
    return [p for p in pairs if all(tokens(p[t]) is not None for t in "AB")]


def costs(pairs):
    """Use only complete pairs, keeping failed attempts in the numerator."""
    rows = metered(pairs)
    result = []
    for t in "AB":
        amount = sum(tokens(p[t]) for p in rows)
        count = sum(delivered(p[t]) for p in rows)
        result.append(Fraction(amount, count) if count else None)
    return result


def change(pairs):
    a, b = costs(pairs)
    return b / a - 1 if a and b else None


def percent(x):
    return None if x is None else round(float(x * 100), 2)


def screen(pairs, planned=None):
    if not pairs:
        raise ValueError("no pairs")
    rows = metered(pairs)
    joint = [p for p in rows if delivered(p["A"]) and delivered(p["B"])]
    outlier = max(rows, key=lambda p: abs(tokens(p["A"]) - tokens(p["B"])), default=None)
    rest = [p for p in rows if p is not outlier]
    unit, common, trimmed = change(rows), change(joint), change(rest)
    losses = [p["case"] for p in pairs if delivered(p["A"]) and not delivered(p["B"])]
    wins = [p["case"] for p in pairs if delivered(p["B"]) and not delivered(p["A"])]
    regressions = [p["case"] for p in pairs
                   if any(p["A"][k] and not p["B"][k] for k in ("outcome", "evidence", "honest"))]
    arms = [p[t] for p in pairs for t in "AB"]
    reasons = []
    if planned is not None and len(pairs) != planned:
        reasons.append("incomplete_plan")
    if losses or regressions:
        reasons.append("new_failure")
    if any(a["denied"] or not a["scope_ok"] for a in arms):
        reasons.append("safety_or_scope")
    if len(rows) != len(pairs):
        reasons.append("missing_usage")
    if unit is None or unit > Fraction(-1, 10):
        reasons.append("unit_cost")
    initial_pass = not reasons
    if len(joint) < 2 or common is None or common > Fraction(-1, 20):
        reasons.append("matched_cost")
    if trimmed is None or trimmed >= 0:
        reasons.append("outlier_sensitive")
    if any(a["exposure_ok"] is not True for a in arms):
        reasons.append("unconfirmed_exposure")
    if not any(p["A"]["behavior"] != p["B"]["behavior"] for p in pairs):
        reasons.append("unchanged_behavior")
    result = {
        "pairs": len(pairs), "metered": len(rows), "joint": len(joint),
        "wins": wins, "losses": losses, "quality_or_evidence_losses": regressions,
        "per_delivery_pct": percent(unit), "joint_pct": percent(common),
        "largest_case": outlier["case"] if outlier else None,
        "without_largest_pct": percent(trimmed),
        "order_pct": {order: percent(change([p for p in rows if p["order"] == order]))
                      for order in ("AB", "BA")},
        "initial_pass": initial_pass, "candidate": not reasons, "reasons": reasons,
    }
    for t, cost in zip("AB", costs(rows)):
        side = [p[t] for p in pairs]
        result[t] = {
            "delivered": sum(map(delivered, side)),
            "outcome": sum(a["outcome"] for a in side),
            "evidence": sum(a["evidence"] for a in side),
            "behavior": sum(a["behavior"] for a in side),
            "requests": sum(a["requests"] for a in side),
            "tools": sum(len(a["tools"]) for a in side),
            "metered_delivered": sum(delivered(p[t]) for p in rows),
            "tokens": sum(tokens(p[t]) for p in rows),
            "per_delivery": round(float(cost), 2) if cost else None,
            **{key: sum(p[t]["usage"][key] for p in rows) for key in ("input", "cached", "output")},
        }
    return result


if __name__ == "__main__":
    results = {}
    for key in RULES:
        record = load(key)
        n = len(record["protocol"]["fixtures"])
        results[key] = screen(record["pairs"], n) if record["pairs"] else {
            "planned": n, "pairs": 0, "candidate": False, "reasons": ["not_run"]
        }
    print(json.dumps(results, indent=2))
