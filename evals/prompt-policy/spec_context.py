"""Offline paired comparison of an automatic document excerpt with frozen native runs."""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from reproduce_results import screen_trials
from events import parse
import spec_context_hook as hook
import spec_results as original
from spec_discovery import digest, plan, require


ARCHIVE = original.ARCHIVE.with_name("spec_context.json")
PROTOCOL = "608f88df9a9457ccc715839e7ebaff3bb8fcbf5870c4c6c0ec75464c243f6639"


def reference(project):
    return hook.excerpt(lambda path: project["files"].get(path, "").strip())


def check_request(case, project, native, candidate):
    """Compare complete normalized requests, including all tool and provider options."""
    text = reference(project)
    messages = native["messages"]
    require(text and messages[1] == dict(role="user", content=case["prompt"]), "wrong_native_input")
    changed = dict(messages[1], content=case["prompt"] + "\n\n" + text)
    expected = dict(native, messages=messages[:1] + [changed] + messages[2:])
    require(digest(expected) == digest(candidate), "unexpected_request_change")
    return digest(candidate)


def score_context(arm, enabled, editable=("maths.py",)):
    # Both sides retain the native guideline. Count the added excerpt in user/system messages.
    scored = original.score(arm, "A", editable)
    hits = arm["hits"]
    scored["exposure_ok"] = (scored["exposure_ok"] and len(hits) == scored["requests"]
                             and digest(hits) == digest([[int(enabled), 0]] * scored["requests"]))
    return scored


def verify_protocol(protocol):
    require(digest(protocol) == PROTOCOL, "wrong_protocol")
    require(sha256(Path(hook.__file__).read_bytes()).hexdigest() == protocol["hook_sha256"], "changed_hook")


def replay(record):
    design = plan()
    frozen = record["protocol"]
    verify_protocol(frozen)
    require(digest(design) == frozen["plan_sha256"], "wrong_protocol")
    raw = original.ARCHIVE.read_bytes()
    require(sha256(raw).hexdigest() == frozen["historical_controls"], "changed_controls")
    baseline = parse(raw)
    require(baseline["binary_sha256"] == frozen["binary_sha256"]
            and baseline["model"] == design["model"] == frozen["model"], "wrong_binary_or_model")
    rows = record["observations"]
    require(len(rows) == len(baseline["pairs"]) == len(design["pairs"]), "incomplete_batch")
    pairs, groups = [], {}
    # A is deliberately reused as the historical control. B must be a new attempt.
    reserved = {p["B"]["record_sha256"] for p in baseline["pairs"]}
    for case, control, row in zip(design["pairs"], baseline["pairs"], rows):
        require(type(row["case"]) is int and row["case"] == case["id"] == control["case"], "wrong_case")
        text = reference(design["projects"][case["project"]]).encode()
        require(text and row["bytes"] == len(text) and row["note_sha256"] == sha256(text).hexdigest(),
                "wrong_excerpt")
        a, b = original.score(control["A"], "A"), score_context(row, True)
        pair = dict(case=case["id"], order="historical", A=a, B=b)
        pairs.append(pair)
        groups.setdefault(case["source"], []).append(pair)

    result = summarize(pairs, groups, reserved)
    del result["order_pct"]
    return result


def summarize(pairs, groups, reserved=()):
    result = screen_trials(pairs, reserved)
    del result["initial_pass"]
    result["groups"] = {k: original.group(v) for k, v in groups.items()}
    target = original.group(groups["readme"] + groups["linked"])
    result["underspecified"] = target
    warned = [p["case"] for p in pairs if any(p[key]["tunnel_errors"] for key in "AB")]
    result["tunnel_warning_cases"] = warned
    if warned:
        result["excluding_warnings"] = original.group([p for p in pairs if p["case"] not in warned])
    totals = original.group(pairs)
    for key in "AB":
        side = result[key]
        del side["behavior"]
        side.update(totals[key])
    for metric in ("hidden", "delivered"):
        if target["B"][metric] <= target["A"][metric]:
            result["reasons"].append("no_gain_" + metric)
    result["candidate"] = not result["reasons"]
    return result


if __name__ == "__main__":
    print(json.dumps(replay(parse(ARCHIVE.read_bytes())), indent=2))
