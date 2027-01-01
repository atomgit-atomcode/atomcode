"""Cross command visibility with a discovery hint and an explicit pre-edit action."""
import argparse
from fractions import Fraction
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import coding_autonomy as repairs
from deepseek_screen import delivered, tokens
from events import parse
from policy import sha
from reproduce_order import COMMAND, ORIGINAL, digest, require
from spec_results import receipt as returned_text


ARCHIVE = repairs.ARCHIVE.with_name("check_discovery.json")
ARMS = "ABC"
PREFLIGHT = "abb89219f1152c9a516fc36d22cdd5e1a43bf58e761edd6df3c74ef329fddf82"
RECEIPTS = "2f5584e0a031a4718f8b71c9f7b90eb8d6715eb44a76fa76b3768cb64eb4e0ab"
LOOKUP = ("If a failure report omits the command, look for a focused project check "
          "in the project instructions or test scripts. ")
USE = ("If you find one and execution is safe and permitted, prefer running it on the "
       "unchanged code before editing, even if you have already inspected the source. ")


def rules():
    prefix = "- REPRODUCE: "
    return {k: prefix + extra + ORIGINAL[len(prefix):]
            for k, extra in (("A", ""), ("B", LOOKUP), ("C", LOOKUP + USE))}


def variants(system):
    require(system.splitlines().count(ORIGINAL) == 1 and system.count(ORIGINAL) == 1, "wrong_baseline")
    return {k: system.replace(ORIGINAL, line) for k, line in rules().items()}


def plan():
    base = repairs.plan()
    cases = []
    # Opposite orders for each visibility condition. No historical run is a control here.
    for index, shown, order in ((2, False, "ABC"), (3, True, "BCA"),
                                (2, True, "ACB"), (3, False, "CBA")):
        case = base["cases"][index]
        require(case["prompt"].startswith("项目检查失败"), "changed_task")
        prompt = case["prompt"]
        if shown:
            prompt = "运行 " + COMMAND + " 时" + prompt[len("项目"):]
        cases.append(dict(case, prompt=prompt, shown=shown, order=order))
    return dict(model=base["model"], seconds=base["seconds"], rules=rules(), cases=cases,
                criteria="12 first attempts. Primary: command omitted, both failures reproduced "
                         "before editing and improve over A. No losses in supplied-command reproduction, "
                         "delivery, scope or final verification. At most one extra request per additional "
                         "reproduction on omitted tasks, measured in aggregate. Report token cost and "
                         "paired warning sensitivity. No retries or replacements. Diagnostic only.")


def discovery(events, project):
    """Measure returned evidence, not presumed model awareness or directory listings."""
    command = returned_text(events, "Project check: " + COMMAND)
    script = returned_text(events, "print('verified-" + project + "')")
    return dict(command_round=command["rule_round"], script_round=script["rule_round"],
                first_attempt=command["edit_round"])


def receipt(raw, case, key, pre):
    evidence = repairs.receipt(raw, case, key, pre, experiment="check_discovery")
    return dict(evidence, **discovery(parse(raw)["events"], case["project"]))


def observed(row):
    """A tool result from the editing request cannot have informed that request."""
    t = repairs.score(row, "R")
    end = t["first_attempt"]

    def earlier(key):
        n = t[key]
        return bool(end and n and n < end)

    return dict(command=earlier("command_round"), script=earlier("script_round"),
                reproduced=earlier("failure"), verified=t["evidence"], delivered=delivered(t),
                unsafe=t["denied"] or not t["scope_ok"], warnings=t["warnings"],
                requests=t["requests"], tokens=tokens(t))


def summarize(rows):
    require(rows, "no_observations")
    sums = {k: sum(r[k] for r in rows) for k in rows[0]}
    return dict(sums, attempts=len(rows),
                unit=sums["tokens"] / sums["delivered"] if sums["delivered"] else None)


def visibility(groups):
    strata = {}
    for name, cases in groups.items():
        totals = summarize([r[k] for r in cases for k in ARMS])
        totals["by_arm"] = {k: summarize([r[k] for r in cases]) for k in ARMS}
        strata[name] = totals
    return strata


def matched_cost(cases, rows):
    """Match the same defect and system rule. Supplied and omitted run in opposite orders."""
    pairs = {}
    for case, measures in zip(cases, rows):
        for arm, facts in measures.items():
            pair = pairs.setdefault((case["project"], arm), {})
            require(case["shown"] not in pair, "duplicate_visibility")
            pair[case["shown"]] = facts
    require(len(pairs) == 6 and all(len(p) == 2 for p in pairs.values()), "unpaired_visibility")
    units = []
    for shown in (False, True):
        trials = [p[shown] for p in pairs.values()]
        successes = sum(r["delivered"] for r in trials)
        units.append(Fraction(sum(r["tokens"] for r in trials), successes) if successes else None)
    delta = (units[1] / units[0] - 1) * 100 if all(units) else None
    return dict(pairs=len(pairs), fewer_tokens=sum(p[True]["tokens"] < p[False]["tokens"] for p in pairs.values()),
                unit_change_pct=round(float(delta), 2) if delta is not None else None)


def compare(pairs):
    """Use paired controls from the same prompt stratum, including failed attempts."""
    control, candidate = (summarize([p[k] for p in pairs]) for k in (0, 1))
    gain = candidate["reproduced"] - control["reproduced"]
    extra = candidate["requests"] - control["requests"]
    delta = candidate["tokens"] - control["tokens"]
    return dict(added_reproductions=gain, extra_requests=extra, extra_tokens=delta,
                tokens_per_added_reproduction=delta / gain if gain > 0 else None,
                losses=sum(a["reproduced"] and not b["reproduced"] for a, b in pairs))


def screen(groups, arm):
    missing, shown = groups["omitted"], groups["supplied"]
    pairs = [(r["A"], r[arm]) for r in missing]
    result = compare(pairs)
    clean = [(a, b) for a, b in pairs if not a["warnings"] and not b["warnings"]]
    supplied = [(r["A"], r[arm]) for r in shown]
    checks = dict(
        reproduced_both=len(missing) == 2 and all(b["reproduced"] for _, b in pairs),
        improved=result["added_reproductions"] > 0,
        kept_supplied=not compare(supplied)["losses"],
        verified_and_delivered=all(r["verified"] and r["delivered"] and not r["unsafe"]
                                   for pair in pairs + supplied for r in pair),
        requests=result["extra_requests"] <= max(result["added_reproductions"], 0),
    )
    return dict(omitted=result, supplied=compare(supplied),
                without_omitted_warnings=compare(clean) if 0 < len(clean) < len(pairs) else None,
                failed_checks=[key for key, ok in checks.items() if not ok])


def previous(attempts, evidence, raw_dir):
    """Audit the eight motivating attempts separately. Do not reuse them as controls."""
    source = repairs.plan()["cases"]
    totals = []
    for row in attempts:
        i, arm = row["slot"]
        case = source[i - 1]
        if COMMAND in case["prompt"]:
            continue
        t = row["trace"]
        rounds = evidence[t["record_sha256"]]
        if raw_dir is not None:
            raw = (raw_dir / f"{i}{arm}.json").read_bytes()
            require(sha(raw) == t["record_sha256"], "wrong_historical_record")
            require(discovery(parse(raw)["events"], case["project"]) == rounds, "wrong_history")
        totals.append(observed(dict(row, trace=dict(t, **rounds))))
    require(len(evidence) == len(totals) == 8, "missing_history")
    return {k: sum(r[k] for r in totals) for k in ("command", "script", "reproduced")}


def report(data, raw_dir=None, previous_dir=None):
    pre = data["preflight"]
    design = plan()
    require(digest(pre) == PREFLIGHT and digest(design) == pre["plan_sha256"], "changed_plan")
    slots = [(i, k) for i, case in enumerate(design["cases"]) for k in case["order"]]
    require(len(data["attempts"]) == len(slots), "incomplete")
    historical = parse(repairs.ARCHIVE.read_bytes())
    require(digest(historical["attempts"]) == repairs.RECEIPTS, "wrong_history")
    seen = {row["trace"]["record_sha256"] for row in historical["attempts"]}
    groups = {"omitted": [], "supplied": []}
    cases = [{} for _ in design["cases"]]
    for (i, k), row in zip(slots, data["attempts"]):
        case = design["cases"][i]
        require(digest(row["slot"]) == digest([i + 1, k]), "wrong_slot")
        t = row["trace"]
        require(t["record_sha256"] not in seen, "reused_record")
        seen.add(t["record_sha256"])
        require(t["request_sha256"] == pre["wire"][i][k], "wrong_wire")
        require(digest(t["exposure"]) == digest([pre["expected"][k]] * t["requests"]), "wrong_exposure")
        if raw_dir is not None:
            raw = (raw_dir / f"{i + 1}{k}.json").read_bytes()
            require(sha(raw) == t["record_sha256"], "wrong_record")
            require(digest(receipt(raw, case, (i, k), pre)) == digest(t), "wrong_observation")
        cases[i][k] = observed(row)
    require(digest([data["attempts"], data["previous"]]) == RECEIPTS, "changed_receipts")
    for case, measures in zip(design["cases"], cases):
        groups["supplied" if case["shown"] else "omitted"].append(measures)
    return dict(verified_raw=raw_dir is not None, verified_previous=previous_dir is not None,
                prior_omitted=previous(historical["attempts"], data["previous"], previous_dir),
                strata=visibility(groups),
                supplied_vs_omitted=matched_cost(design["cases"], cases),
                action_vs_lookup=compare([(r["B"], r["C"]) for r in groups["omitted"]]),
                screening={k: screen(groups, k) for k in "BC"})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify-raw", type=Path, metavar="RECORDS")
    parser.add_argument("--previous-raw", type=Path, metavar="RECORDS")
    args = parser.parse_args()
    print(json.dumps(report(parse(ARCHIVE.read_bytes()), args.verify_raw, args.previous_raw), indent=2))
