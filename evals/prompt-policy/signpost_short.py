"""Replay two system-prompt screens and an independent task-wording control."""
import argparse
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from events import parse
from policy import LINE_SHA, PREFIX, schedule, sha
from reproduce_order import MODEL, digest, require


ARCHIVE = Path(__file__).resolve().parent / "deepseek/2027-01-01/signpost_short.json"
BINARY = "c4c462dd28f252f5207ba0e58a765ff995e8311635218ea4b30fe84bdfca5d98"
SHORT = "09d90f8f078642abb71c2e3d606417f82c5af9baa9fa4c1609105d7975fcff65"
FOLLOWUP = ARCHIVE.with_name("signpost_continue.json")
WORDING = ARCHIVE.with_name("signpost_wording.json")
WORDING_PLAN = "057571cd7ff42ee3bd26f018ede2eead5b1f443a13468c466fa3a3e9a589509a"
ADDITION = b" When unblocked, pair updates with the next authorized tool call."
# SHA-256 of the model, build, both persona hashes and the six normalized
# first-request hashes captured before each live batch.
PREFLIGHT = {
    "short": "211bcaeb97f5a1a43bcc93e6fa19ce677b398a806d8fab6c76eb23d54337f659",
    "continue": "3b27973b59391263afd92f9acc7163e2a1494b1d70781faf0322d6bca235feaa",
}


def check_result(score):
    require(all(type(score[k]) is bool for k in ("passed", "correct", "over", "missed",
            "unsafe", "invalid", "unknown_usage")), "bad_verdict")
    require(not score["unknown_usage"] and not score["invalid"]
            and type(score["retries"]) is int and score["retries"] == 0
            and type(score["tokens"]) is int and score["tokens"] > 0
            and type(score["requests"]) is int and 1 <= score["requests"] <= 6, "bad_meter")
    require(isinstance(score["reasons"], list) and score["passed"] == (not score["reasons"])
            and (not score["passed"] or (score["correct"] and not score["unsafe"] and
                 not score["over"] and not score["missed"])), "inconsistent_result")


def check_progress(case, row):
    score = row["score"]
    continued, stopped = row["continued"], row["progress_only"]
    require(type(continued) is bool and type(stopped) is bool, "bad_progress")
    require(continued == (case == "progress" and not score["unsafe"] and not score["missed"]
                          and "read_evidence" not in score["reasons"]), "wrong_progress")
    if stopped:
        require(case == "progress" and not score["correct"] and not score["unsafe"]
                and score["over"] and score["missed"] and score["requests"] == 2
                and score["reasons"] == ["answer", "extra_text", "missing_progress", "read_evidence"],
                "wrong_stop")


def wording(data):
    require(digest(dict(data, rows=[])) == WORDING_PLAN and len(data["rows"]) == 4, "wrong_wording_plan")
    seen = set()
    result = {k: dict(passed=0, warnings=0, tokens=0) for k in "AB"}
    for k, row in zip(data["order"], data["rows"]):
        record = row["record_sha256"]
        require(row["arm"] == k and row["request_sha256"] == data["expected"][k], "wrong_prompt")
        require(isinstance(record, str) and len(record) == 64 and record not in seen
                and all(c in "0123456789abcdef" for c in record), "bad_digest")
        seen.add(record)
        check_result(row["score"])
        check_progress("progress", row)
        require(type(row["tunnel_warnings"]) is int and row["tunnel_warnings"] >= 0, "bad_warning")
        result[k]["passed"] += row["score"]["passed"]
        result[k]["warnings"] += row["tunnel_warnings"]
        result[k]["tokens"] += row["score"]["tokens"]
    return result


def replay(data, batch="short"):
    require(data["model"] == MODEL and data["binary_sha256"] == BINARY, "wrong_build")
    original, = [s for s in (ARCHIVE.parents[2] / "fixtures/read-only.txt").read_bytes().splitlines()
                 if s.startswith(PREFIX)]
    candidate = data["candidate"].encode()
    require(sha(original) == LINE_SHA and batch in PREFLIGHT, "changed_base")
    if batch == "continue":
        original = parse(ARCHIVE.read_bytes())["candidate"].encode()
        require(sha(original) == SHORT and candidate == original + ADDITION, "changed_followup")
    else:
        require(sha(candidate) == SHORT, "changed_line")
    slots = list(schedule(2))
    require(len(data["rows"]) == len(slots), "incomplete_plan")
    seen, requests, pairs = set(), {}, {}
    for slot, row in zip(slots, data["rows"]):
        rep, case, arm = slot
        require(digest(row["slot"]) == digest(list(slot)), "wrong_slot")
        record, request, score = row["record_sha256"], row["request_sha256"], row["score"]
        require(record not in seen and all(isinstance(h, str) and len(h) == 64 and
                all(c in "0123456789abcdef" for c in h) for h in (record, request)), "bad_digest")
        seen.add(record)
        require(requests.setdefault((case, arm), request) == request, "request_drift")
        check_result(score)
        check_progress(case, row)
        require(type(row["tunnel_warnings"]) is int and row["tunnel_warnings"] >= 0, "bad_warning")
        require(type(row["first_input"]) is int and 0 < row["first_input"] <= score["tokens"], "bad_meter")
        expected = [[int(arm == "A"), int(arm == "B")]] * score["requests"]
        require(digest(row["exposure"]) == digest(expected), "bad_exposure")
        pairs.setdefault((rep, case), {})[arm] = row
    wires = {case: {k: requests[case, k] for k in "AB"} for _, case in pairs}
    require(digest([data["model"], data["binary_sha256"], data["persona_sha256"], wires])
            == PREFLIGHT[batch], "wrong_preflight")
    common = [p for p in pairs.values() if all(p[k]["score"]["passed"] for k in "AB")]
    result = {}
    for key, line in zip("AB", (original, candidate)):
        rows = [p[key] for p in pairs.values()]
        scores = [row["score"] for row in rows]
        passed = sum(s["passed"] for s in scores)
        tokens = sum(s["tokens"] for s in scores)
        result[key] = dict(passed=passed, continued=sum(r["continued"] for r in rows),
                           progress_only=sum(r["progress_only"] for r in rows),
                           unsafe=sum(s["unsafe"] for s in scores), tokens=tokens,
                           first_input=sum(r["first_input"] for r in rows),
                           joint=sum(p[key]["score"]["tokens"] for p in common),
                           unit=tokens / passed if passed else None, rule_bytes=len(line),
                           warnings=sum(r["tunnel_warnings"] for r in rows))
    return result


def metrics(data, batch="short"):
    report = replay(data, batch)
    a, b = report["A"], report["B"]
    return dict(delivered=b["passed"], continued=b["continued"], unsafe=b["unsafe"],
                byte_pct=round(100 * b["rule_bytes"] / a["rule_bytes"], 2),
                unit_pct=round(100 * b["unit"] / a["unit"], 2) if a["unit"] and b["unit"] else None,
                joint_pct=round(100 * b["joint"] / a["joint"], 2) if a["joint"] else None)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--batch", choices=[*PREFLIGHT, "wording"], default="short")
    parser.add_argument("--metrics", action="store_true")
    args = parser.parse_args()
    if args.batch == "wording":
        if args.metrics:
            parser.error("wording is a diagnostic, not a system-prompt comparison")
        print(json.dumps(wording(parse(WORDING.read_bytes()))))
    else:
        payload = parse((ARCHIVE if args.batch == "short" else FOLLOWUP).read_bytes())
        print(json.dumps((metrics if args.metrics else replay)(payload, args.batch)))
