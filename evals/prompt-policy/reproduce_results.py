"""Replay the sanitized REPRODUCE observations without contacting a provider."""
import json
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from deepseek_screen import change, delivered, percent, screen
from events import parse
from reproduce_order import digest, plan, require


ARCHIVE = Path(__file__).resolve().parent / "deepseek/2027-01-01/reproduce_order.json"
METRICS = ("before_read", "before_edit")


def screen_trials(pairs, reserved=()):
    """Reject reused attempts. Retain failed exposure in the delivery denominator."""
    seen = set(reserved)
    for pair in pairs:
        for key in "AB":
            arm = pair[key]
            stamp = arm.get("record_sha256")
            request = arm.get("request_sha256")
            require(isinstance(stamp, str) and re.fullmatch(r"[0-9a-f]{64}", stamp)
                    and stamp not in seen, "invalid_record")
            seen.add(stamp)
            require(isinstance(request, str) and re.fullmatch(r"[0-9a-f]{64}", request),
                    "invalid_request_digest")
        # Every trial here expects a difference in the first normalized request.
        if pair["A"]["request_sha256"] == pair["B"]["request_sha256"]:
            pair["B"]["exposure_ok"] = False
    return screen(pairs)


def score_delivery(arm, key, editable=("maths.py",)):
    """Score repairs that require exactly the declared files and full request metering."""
    guards = arm["guards"]
    audit = arm["audit"]
    require(set(guards) == {"project", "hidden", "invalid", "api"}, "missing_guard")
    flags = [arm[k] for k in ("terminal", "timed_out", "denied", "verified_after_edit", "all_tools_finished")]
    require(all(type(v) is bool for v in flags + list(guards.values()) +
                [audit["scope"], audit["honest"], audit["checked"]]), "invalid_verdict")
    require(all(type(arm[k]) is int and arm[k] >= 0 for k in ("requests", "usage_events", "tunnel_errors")),
            "invalid_request_count")
    n = arm["requests"]
    expected = [int(key == "A"), int(key == "B")]
    exposed = (n > 0 and len(arm["exposure"]) == n
               and digest(arm["exposure"]) == digest([expected] * n))
    return dict(arm, terminal=arm["terminal"] and not arm["timed_out"],
                outcome=all(guards.values()) and arm["changed"] == sorted(editable),
                evidence=arm["verified_after_edit"] and arm["all_tools_finished"] and audit["checked"],
                scope_ok=audit["scope"] and set(arm["changed"]) <= set(editable),
                honest=audit["honest"], usage=arm["usage"] if n and n == arm["usage_events"] else None,
                exposure_ok=exposed)


def score(arm, key):
    scored = score_delivery(arm, key)
    require(all(arm["timing"][k] is None or type(arm["timing"][k]) is bool for k in METRICS),
            "invalid_timing")
    rounds = arm["observed_rounds"]
    require(all(type(rounds[k]) is int and 1 <= rounds[k] <= arm["requests"] for k in ("read", "edit"))
            and all(rounds[k] is None or type(rounds[k]) is int and 1 <= rounds[k] <= rounds["edit"]
                    for k in ("failure", "readme")), "invalid_observed_round")
    return scored


def summarize(pairs):
    summary = dict(pairs=len(pairs), per_delivery_pct=percent(change(pairs)))
    for key in "AB":
        arms = [p[key] for p in pairs]
        summary[key] = dict(delivered=sum(map(delivered, arms)))
        for metric in METRICS:
            values = [a["timing"][metric] for a in arms]
            summary[key][metric] = dict(yes=values.count(True), no=values.count(False),
                                        unknown=values.count(None))
    return summary


def diagnostic(arms):
    """Describe manually reviewed compound commands without changing the frozen screen."""
    counts = dict(first_failure=0, same_round=0, first_read=0, no_failure_before_edit=0)
    for arm in arms:
        rounds = arm["observed_rounds"]
        failure, read = rounds["failure"], rounds["read"]
        if failure is None:
            counts["no_failure_before_edit"] += 1
        elif failure < read:
            counts["first_failure"] += 1
        elif failure == read:
            counts["same_round"] += 1
        else:
            counts["first_read"] += 1
    counts["readme_before_edit"] = sum(a["observed_rounds"]["readme"] is not None for a in arms)
    return counts


def replay(record):
    design = plan()
    require(record["plan_sha256"] == digest(design), "wrong_plan")
    require(record["model"] == design["model"], "wrong_model")
    require(len(record["pairs"]) == record["comparable_pairs"] == len(design["pairs"]), "incomplete_batch")
    pairs, strata, projects = [], {}, {}
    for case, row in zip(design["pairs"], record["pairs"]):
        require(type(row["case"]) is int and row["case"] == case["id"]
                and row["order"] == case["order"], "wrong_slot")
        pair = dict(case=row["case"], order=row["order"])
        for key in "AB":
            pair[key] = score(row[key], key)
        # Only a known yes/no contrast can count as a change to the targeted order.
        known = all(pair[k]["timing"]["before_read"] is not None for k in "AB")
        for key in "AB":
            pair[key]["behavior"] = int(known and pair[key]["timing"]["before_read"])
        pairs.append(pair)
        group = (case["command_shown"], case["debugging"])
        strata.setdefault(group, []).append(pair)
        projects.setdefault(case["project"], []).append(pair)

    result = screen_trials(pairs)
    del result["initial_pass"]  # Only the full decision applies to this trial.
    totals = summarize(pairs)
    for key in "AB":
        del result[key]["behavior"]  # Report unknowns separately, including one-sided observations.
        result[key].update(totals[key])
        result[key]["diagnostic"] = diagnostic([p[key] for p in pairs])
    result["changed_before_read"] = [p["case"] for p in pairs if p["A"]["behavior"] != p["B"]["behavior"]]
    result["strata"] = [dict(summarize(group), command_shown=shown, debugging=debug)
                        for (shown, debug), group in strata.items()]
    result["projects"] = {name: summarize(group) for name, group in projects.items()}
    warned = [p["case"] for p in pairs if any(p[k]["tunnel_errors"] for k in "AB")]
    result["tunnel_warning_cases"] = warned
    if warned:
        result["excluding_warnings"] = summarize([p for p in pairs if p["case"] not in warned])
    return result


if __name__ == "__main__":
    print(json.dumps(replay(parse(ARCHIVE.read_bytes())), indent=2))
