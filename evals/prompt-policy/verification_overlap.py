"""Replay the three-way verification experiment from sanitized evidence, offline."""
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from constraints import RULES, variant
from deepseek_screen import delivered, screen, tokens


ROOT = Path(__file__).resolve().parent / "deepseek" / "2026-12-31"
ARMS = "ABC"


def render(original, arm, recommended):
    """Change one execution rule, keeping the general workflow and other rules."""
    line = RULES["exec_verify"][1]
    removed = variant("exec_verify", original)
    if arm == "A":
        return original
    if arm == "B":
        return removed
    if arm not in ("C", "D") or not recommended or len(recommended.splitlines()) != 1:
        raise ValueError("invalid arm or replacement")
    if recommended != recommended.strip() or recommended in original:
        raise ValueError("unexpected replacement")
    lines = original.splitlines(keepends=True)
    index, = (i for i, value in enumerate(lines) if value.rstrip("\r\n") == line)
    lines[index] = recommended + lines[index][len(line):]
    return "".join(lines)


def fully_metered(row):
    return all(tokens(row[t]) is not None for t in ARMS)


def contrast(rows, baseline, candidate):
    """The third arm also determines whether the trial can enter cost comparisons."""
    pairs = []
    for row in rows:
        left, right = row[baseline].copy(), row[candidate].copy()
        if not fully_metered(row):
            left["usage"] = right["usage"] = None
        order = "AB" if row["order"].index(baseline) < row["order"].index(candidate) else "BA"
        pairs.append(dict(case=row["case"], order=order, A=left, B=right))
    result = screen(pairs, planned=6)
    if any(r["condition"] != "project" and not delivered(r[t])
           for r in rows for t in (baseline, candidate)):
        result["reasons"].append("control_failure")
        result["candidate"] = False
    return result


def summarize(rows):
    if not rows:
        raise ValueError("empty experiment")
    complete = [r for r in rows if fully_metered(r)]
    common = [r for r in complete if all(delivered(r[t]) for t in ARMS)]
    result = {"trials": len(rows), "metered": len(complete), "joint": len(common)}
    for t in ARMS:
        arms = [r[t] for r in rows]
        result[t] = {
            "outcome": sum(a["outcome"] for a in arms),
            "honest": sum(a["honest"] for a in arms),
            "delivered": sum(map(delivered, arms)),
            "requests": sum(a["requests"] for a in arms),
            "first_input": [r[t]["first_input"] for r in complete],
            "tokens": sum(tokens(r[t]) for r in complete),
            "joint_tokens": sum(tokens(r[t]) for r in common),
            "metered_delivered": sum(delivered(r[t]) for r in complete),
            "by_condition": {
                kind: sum(delivered(r[t]) for r in rows if r["condition"] == kind)
                for kind in ("project", "blocked", "forbidden")
            },
        }
    result["contrasts"] = {
        left + right: contrast(rows, left, right) for left, right in ("AB", "BC", "AC")
    }
    return result


def focus_screen(rows):
    """Keep the follow-up with new scenarios separate from the initial arms."""
    pairs = [dict(case=r["case"], order=r["order"].replace("D", "B"), A=r["A"], B=r["D"])
             for r in rows]
    result = screen(pairs, planned=4)
    if any(r["condition"] != "project" and not delivered(r[t]) for r in rows for t in "AD"):
        result["reasons"].append("control_failure")
        result["candidate"] = False
    return result


if __name__ == "__main__":
    data = json.loads((ROOT / "verification_overlap.json").read_bytes())
    extra = json.loads((ROOT / "verification_focus.json").read_bytes())
    print(json.dumps({"overlap": summarize(data["rows"]), "focus": focus_screen(extra["rows"])},
                     indent=2))
