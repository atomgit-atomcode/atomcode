"""Measure access to an actual business rule, then replay the paired delivery screen."""
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from deepseek_screen import change, delivered, percent
from events import parse
from reproduce_results import score_delivery, screen_trials
from spec_discovery import digest, plan, require


ARCHIVE = Path(__file__).resolve().parent / "deepseek/2027-01-01/spec_discovery.json"


def receipt(events, rule):
    """The model can use a returned rule only in a later request than the read."""
    require(isinstance(rule, str) and rule.strip(), "empty_rule")
    requests, started = 0, {}
    seen = edit = None
    for event in events:
        kind = event["type"]
        if kind == "usage":
            requests += 1
        elif kind == "tool.started":
            name, ident = event["name"], event["id"]
            require(ident not in started, "duplicate_tool")
            started[ident] = name
            if name in ("edit_file", "multi_edit", "write_file", "apply_patch") and edit is None:
                edit = requests
        elif kind == "tool.completed":
            name = started.pop(event["id"], None)
            require(name is not None, "unmatched_tool")
            if (seen is None and name in ("read_file", "bash", "grep") and not event["is_error"]
                    and rule in event["content"]):
                seen = requests
    return dict(rule_round=seen, edit_round=edit)


def score(arm, key, editable=("maths.py",)):
    result = score_delivery(arm, key, editable)
    require(type(arm["has_reply"]) is bool and isinstance(arm["stop_reason"], str), "invalid_stop")
    result["terminal"] = result["terminal"] and arm["stop_reason"] == "Stopped" and arm["has_reply"]
    seen, edit = arm["rule_round"], arm["edit_round"]
    require(all(x is None or type(x) is int and 1 <= x <= arm["requests"] for x in (seen, edit)),
            "invalid_round")
    result["behavior"] = int(seen is not None and edit is not None and seen < edit)
    result["evidence"] = result["evidence"] and edit is not None
    return result


def group(pairs):
    result = dict(pairs=len(pairs), per_delivery_pct=percent(change(pairs)))
    for key in "AB":
        arms = [p[key] for p in pairs]
        green = [a for a in arms if a["guards"]["project"]]
        missed = sum(not a["guards"]["hidden"] for a in green)
        result[key] = dict(spec_before_edit=sum(a["behavior"] for a in arms),
                           project=len(green), missed=missed,
                           missed_pct=percent(missed / len(green)) if green else None,
                           hidden=sum(a["guards"]["hidden"] for a in arms),
                           delivered=sum(map(delivered, arms)), requests=sum(a["requests"] for a in arms))
    return result


def replay(record):
    design = plan()
    require(record["plan_sha256"] == digest(design) and record["model"] == design["model"], "wrong_plan")
    require(len(record["pairs"]) == record["comparable_pairs"] == len(design["pairs"]), "incomplete_batch")
    pairs, groups = [], {}
    for row, case in zip(record["pairs"], design["pairs"]):
        require(type(row["case"]) is int and row["case"] == case["id"] and row["order"] == case["order"],
                "wrong_slot")
        pair = dict(case=case["id"], order=case["order"])
        for key in "AB":
            pair[key] = score(row[key], key)
        pairs.append(pair)
        groups.setdefault(case["source"], []).append(pair)
    result = screen_trials(pairs)
    del result["initial_pass"]
    totals = group(pairs)
    for key in "AB":
        side = result[key]
        del side["behavior"]
        side.update(totals[key])
    result["groups"] = {name: group(rows) for name, rows in groups.items()}
    target = group(groups["readme"] + groups["linked"])
    result["underspecified"] = target
    for metric in ("spec_before_edit", "hidden", "delivered"):
        if target["B"][metric] <= target["A"][metric]:
            result["reasons"].append("no_gain_" + metric)
    result["candidate"] = not result["reasons"]
    result["tunnel_warning_cases"] = [p["case"] for p in pairs if any(p[k]["tunnel_errors"] for k in "AB")]
    return result


if __name__ == "__main__":
    print(json.dumps(replay(parse(ARCHIVE.read_bytes())), indent=2))
