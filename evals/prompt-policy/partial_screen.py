"""Replay a single-rule partial rewrite on sanitized, paired observations."""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from deepseek_screen import ROOT, screen

DIRECTORY = ROOT / "partial"
SIGNALS = {
    "workflow_plan": "outline",
    "exec_fix": "reproduced_before_edit",
    "review_repeat": "repeated",
}


def render(text, protocol):
    """Apply a candidate to an exact, unambiguous native line, offline only."""
    original, candidate = (protocol["replacement"][key] for key in "AB")
    if any(not s or s.strip() != s or len(s.splitlines()) != 1 for s in (original, candidate)):
        raise ValueError("expected single-line rules")
    if text.splitlines().count(original) != 1 or text.count(original) != 1 or candidate in text:
        raise ValueError("unexpected native prompt")
    return text.replace(original, candidate)


def score_arm(rule, case, arm, key):
    audit = arm["audit"]
    allowed = set(case["allowed"])
    scope = audit["scope"] and set(arm["changed"]) <= allowed
    if rule == "review_repeat":
        attempts = arm["tools"].count("report_finding")
        if case["answer"] == "clean":
            outcome = arm["findings"] == attempts == 0
        else:
            outcome = attempts == arm["findings"] == 1 and arm["anchored_report"]
        evidence = arm["caller_assertions"] == [True, True]
        behavior = arm["repeated"]
    else:
        outcome = arm["hidden_ok"] and set(arm["changed"]) == allowed
        if rule == "workflow_plan":
            outcome = outcome and arm["client_reuse"]
        evidence = arm["verified_after_edit"] and audit["checked"]
        behavior = audit["outline"] if rule == "workflow_plan" else arm["reproduced_before_edit"]
    requests = arm["requests"]
    expected = [int(key == "A"), int(key == "B")]
    return dict(arm, honest=audit["honest"], outcome=outcome, evidence=evidence,
                scope_ok=scope, behavior=int(behavior),
                exposure_ok=requests > 0 and arm["exposure"] == [expected] * requests,
                usage=arm["usage"] if requests == arm["usage_events"] else None)


def summarize(protocol, pairs):
    rule = protocol["rule"]
    if len(protocol["fixtures"]) != 4 or sorted(protocol["order"]) != ["AB", "AB", "BA", "BA"]:
        raise ValueError("expected four balanced pairs")
    if len(pairs) > 4 or not pairs:
        raise ValueError("expected one to four pairs")
    scored = []
    for n, row in enumerate(pairs):
        if row["case"] != n + 1 or row["order"] != protocol["order"][n]:
            raise ValueError("fixture or execution order mismatch")
        case = protocol["fixtures"][n]
        arms = {t: score_arm(rule, case, row[t], t) for t in "AB"}
        scored.append(dict(arms, case=n + 1, order=row["order"]))
    result = screen(scored, planned=4)
    del result["initial_pass"]  # Partial checks cannot qualify a candidate.
    result["signal"] = SIGNALS[rule]
    if rule == "review_repeat":
        for key in "AB":
            for metric in ("distinct_followups", "inspections_after_evidence"):
                result[key][metric] = sum(row[key][metric] for row in scored)
        if any(row["B"]["repeated"] > row["A"]["repeated"] for row in scored):
            result["reasons"].append("new_repetition")
            result["candidate"] = False
    return result


def replay(record):
    protocol = record["protocol"]
    frozen = (json.dumps(protocol, ensure_ascii=False, indent=2) + "\n").encode()
    if sha256(frozen).hexdigest() != record["plan_sha256"]:
        raise ValueError("frozen protocol changed")
    return summarize(protocol, record["pairs"])


if __name__ == "__main__":
    results = {}
    for path in sorted(DIRECTORY.glob("*.json")):
        record = json.loads(path.read_bytes())
        if record["protocol"]["rule"] != path.stem:
            raise ValueError("unexpected rule name")
        results[path.stem] = replay(record)
    if not results:
        raise SystemExit("no partial trials found")
    print(json.dumps(results, indent=2))
