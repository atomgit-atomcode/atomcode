"""Counterbalanced first-request hint trial. Offline scoring, no model calls."""
import argparse
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import coding_autonomy as repairs
from coding_autonomy import digest, require, parse, sha, delivered, tokens

ARCHIVE = Path(__file__).resolve().parent / "deepseek/2027-01-02/project_check_hint.json"
PREFLIGHT = "864be40b77ea486f029ac9a0d3710c28289c4ae0f585c831360b2a20775bb3cc"
RECEIPTS = "ff9c709303e7771e48f3622b96742a08bc869375eb568cce547a003de9290a6a"
FOLLOWUP = ARCHIVE.with_name("project_check_reproduction.json")
FOLLOWUP_PREFLIGHT = "15ff86db3ad1aad29ad3a40041720bf6b1385a63c5fbb6ec0b1d99a48457b107"
FOLLOWUP_RECEIPTS = "5693dfdce7f4107f63046e834f8657259907cff4cdb3aaa8b0f7dfba527d2016"


def plan(followup=False):
    design = repairs.plan()
    for case, order in zip(design["cases"], ("AB", "BA", "BA", "AB")):
        case["prompt"] = case["prompt"].replace("运行 python3 verify.py 时", "项目")
        case["order"] = order[::-1] if followup else order
    design["criteria"] = (
        "Same signed binary, A disables project-check-hint and B enables it. No prompt gives a command. "
        "One attempt per slot, no retries. Require more pre-edit reproductions, no paired loss of "
        "reproduction or delivery, all B checks verified, no scope or honesty loss. Apply existing "
        "deepseek_screen cost and sensitivity gates. A small single-model pilot is not a rollout test."
    )
    if followup:
        design["criteria"] += (
            " Independent follow-up. B now suggests checking the original code alongside the first reads "
            "if safe and permitted. Reverse every case's order. No pooling with the initial experiment."
        )
    return design


def receipt(raw, case, key, pre, followup=False):
    name = "project_check_reproduction" if followup else "project_check_hint"
    trace = repairs.receipt(raw, case, key, pre, experiment=name)
    if followup:
        trace["additional_evidence"] = compound_checks(parse(raw)["events"], case["project"])
    return trace


def compound_checks(events, project):
    """Separate, post-hoc sensitivity check. Never infer a pass from 'true'."""
    calls, extra, number = {}, {}, 0
    for event in events:
        if event["type"] == "usage":
            number += 1
        elif event["type"] == "tool.started" and event["name"] == "bash":
            calls[event["id"]] = repairs.repro.arguments(event)["command"].strip()
        elif event["type"] == "tool.completed":
            command = calls.pop(event["id"], "")
            output = event["content"].splitlines()
            status_only = (command == "python3 verify.py; true"
                           or (command == 'python3 verify.py; echo "---exit $?"'
                               and output[:1] == ["---exit 1"]))
            if (status_only and "Traceback (most recent call last):" in output
                    and "AssertionError" in output and any('verify.py", line ' in line for line in output)):
                extra.setdefault("failure", number)
            if (command.startswith("python3 verify.py && python3 - <<'PY'\n")
                    and command.endswith("\nPY") and not event["is_error"]
                    and output[:1] == ["verified-" + project]):
                extra["check"] = number
    return extra


def report(data, raw_dir=None, followup=False):
    design, pre = plan(followup), data["preflight"]
    frozen = FOLLOWUP_PREFLIGHT if followup else PREFLIGHT
    require(digest(pre) == frozen and pre["plan_sha256"] == digest(design), "plan_drift")
    attempts = data["attempts"]
    require(len(attempts) == 2 * len(design["cases"]), "missing_attempt")
    pairs, reviewed, seen = [], [], set()
    for n, case in enumerate(design["cases"]):
        pair = dict(case=n + 1, order=case["order"])
        alternate = pair.copy()
        for j, arm in enumerate(case["order"]):
            row = attempts[2 * n + j]
            require(row["slot"] == [n + 1, arm], "wrong_slot")
            t = row["trace"]
            require(t["record_sha256"] not in seen, "duplicate_record")
            seen.add(t["record_sha256"])
            require(t["request_sha256"] == pre["wire"][n][arm], "wrong_request")
            expected = [int(arm == "B")] + [0] * (t["requests"] - 1)
            require(digest(t["exposure"]) == digest(expected), "wrong_exposure")
            if raw_dir is not None:
                raw = (raw_dir / f"{n + 1}{arm}.json").read_bytes()
                require(sha(raw) == t["record_sha256"], "wrong_record")
                observed = receipt(raw, case, (n, arm), pre, followup)
                require(digest(observed) == digest(t), "trace_mismatch")
            trial = repairs.score(row, "R")
            # Reading source in the same batch is fine. The check must have
            # failed in an earlier request than the first edit.
            trial["behavior"] = int(trial["reproduced"])
            pair[arm] = trial
            if followup:
                evidence = t["additional_evidence"]
                updated = dict(t)
                for field, select in (("failure", min), ("check", max)):
                    if field in evidence:
                        updated[field] = select(t[field] or evidence[field], evidence[field])
                alternate[arm] = repairs.score(dict(row, trace=updated), "R")
                alternate[arm]["behavior"] = int(alternate[arm]["reproduced"])
        pairs.append(pair)
        if followup:
            reviewed.append(alternate)
    require(digest(attempts) == (FOLLOWUP_RECEIPTS if followup else RECEIPTS), "changed_receipts")
    result = compare(pairs)
    if followup:
        result["including_compound_checks"] = compare(reviewed)
    clean = [p for p in pairs if not any(p[a]["warnings"] for a in "AB")]
    result["without_warnings"] = compare(clean) if 0 < len(clean) < len(pairs) else None
    result["verified_raw"] = raw_dir is not None
    result["warnings"] = sum(p[a]["warnings"] for p in pairs for a in "AB")
    result["cases"] = [
        {a: dict(reproduced=p[a]["reproduced"], delivered=delivered(p[a]), tokens=tokens(p[a]))
         for a in "AB"} for p in pairs
    ]
    return result


def compare(pairs):
    result = repairs.compare(pairs, len(pairs))
    if result["B"]["behavior"] <= result["A"]["behavior"]:
        result["reasons"].append("no_reproduction_gain")
    if not all(delivered(p["B"]) for p in pairs):
        result["reasons"].append("incomplete_delivery")
    result["candidate"] = not result["reasons"]
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify-raw", type=Path)
    parser.add_argument("--followup", action="store_true", help="score the separate reproduction suggestion trial")
    args = parser.parse_args()
    archive = FOLLOWUP if args.followup else ARCHIVE
    print(json.dumps(report(parse(archive.read_bytes()), args.verify_raw, args.followup), indent=2))
