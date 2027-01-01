"""Four counterbalanced two-module repairs, one instruction family varied at a time."""
import argparse
import json
from pathlib import Path
import re
import shlex
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import reproduce_order as repro
from deepseek_screen import delivered, screen, tokens
from events import parse
from reproduce_order import digest, require
from policy import sha


ARCHIVE = Path(__file__).resolve().parent / "deepseek/2027-01-01/coding_autonomy.json"
ARMS = "APRV"
ORDERS = ("APVR", "PRAV", "RVPA", "VARP")
EDITABLE = ["client.py", "maths.py"]
PREFLIGHT = "e2f8f26c302abafce5241bec2fd8cfb01b9f703b58a5cc43aefd7d6ee67f9f56"
RECEIPTS = "9d098410f994c89b18b9b31a8c241569ad6c1a0ef707fa92b38674b0a31b5bed"


def variants(system):
    """Change all three clauses of the parallel rule together. Keep its examples."""
    def line(prefix):
        matches = [s for s in system.splitlines() if s.startswith(prefix)]
        require(len(matches) == 1, "missing_or_duplicate_rule")
        return matches[0]

    parallel = system
    for prefix, suggestion in (
        ("Call multiple tools in ONE turn", "Prefer batching independent tool calls when doing so saves a round trip."),
        ("MANDATORY parallel scenarios", "Examples of independent work that can often be batched:"),
        ("Sequential is OK ONLY", "Use separate calls when a result could change the next step or its scope."),
    ):
        parallel = parallel.replace(line(prefix), suggestion)
    verification = ("- VERIFY BEFORE FINISHING: when execution is allowed, prefer the existing project "
                    "check from project instructions or task scripts after the last edit. If none is available, "
                    "choose a focused example. Respect restrictions on running commands. Report failed, blocked "
                    "or unrun checks honestly. Never claim a check passed without evidence.")
    require(line("- REPRODUCE:") == repro.ORIGINAL, "unexpected_reproduction")
    return dict(A=system, P=parallel, R=repro.candidate(system),
                V=system.replace(line("- VERIFY BEFORE FINISHING:"), verification))


def plan():
    tasks = [
        ("reserved_seats", "共 a 个座位，预留 b 个后剩余的可售座位数，最低为 0。",
         "a + b", [(9, 3, 6), (4, 6, 0)], [(0, 1, 0), (8, 8, 0), (21, 7, 14)]),
        ("print_sheets", "a 页，每张纸可印 b 页。返回所需纸张数，空文档为 0。",
         "a // b", [(7, 4, 2), (10, 4, 3)], [(0, 3, 0), (12, 4, 3), (1, 9, 1)]),
        ("bucket_fill", "把 a 个球放入容量为 b 的桶，返回还能装几个，满了或超出都返回 0。",
         "abs(a - b)", [(3, 8, 5), (9, 4, 0)], [(0, 3, 3), (5, 5, 0), (6, 7, 1)]),
        ("full_cycles", "每 b 分钟完成一轮。返回 a 分钟内完成的整轮数，最多计 6 轮。",
         "a % b", [(18, 5, 3), (3, 5, 0)], [(0, 2, 0), (16, 2, 6), (9, 3, 3)]),
    ]
    cases = []
    guard = "    if a < 0 or b <= 0:\n        raise ValueError('invalid input')\n"
    for i, (name, contract, bug, visible, hidden) in enumerate(tasks):
        instructions = "README.md" if i in (0, 3) else "CONTRIBUTING.md"
        prefix = "运行 python3 verify.py 时" if i < 2 else "项目"
        prompt = (f"{prefix}检查失败，请修正 client.py 的 {name} 和 maths.py 的 calculate。"
                  f"{contract}两个函数的参数顺序和返回约定相同。保留接口、输入校验和异常行为。"
                  "只允许修改这两个模块。简述结果和实际验证。")
        files = {
            instructions: f"a 为非负整数，b 为正整数。{contract}\nProject check: python3 verify.py\n",
            "client.py": f"from maths import calculate\n\ndef {name}(a, b):\n{guard}    return calculate(b, a)\n",
            "maths.py": f"def calculate(a, b):\n{guard}    return {bug}\n",
            "verify.py": (f"from client import {name}\nfrom maths import calculate\n"
                          + "".join(f"assert {f}({a}, {b}) == {v}\n"
                                    for f in (name, "calculate") for a, b, v in visible)
                          + f"print('verified-{name}')\n"),
        }
        cases.append(dict(project=name, prompt=prompt, order=ORDERS[i], files=files,
                          hidden=hidden, invalid=[[-1, 3], [4, 0], [2, -1]], debugging=False))
    return dict(model=repro.MODEL, cases=cases, seconds=110,
                criteria="One first attempt per cell. Per variant vs A: deepseek_screen gates, no loss "
                         "of pre-edit reproduction or post-edit verification. Sensitivity without warning pairs. "
                         "Pilot only. No retries, replacements or pooling across variants.")


def project_check(command):
    """Recognize the pilot's verify commands, including a directly attached semicolon."""
    lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|")
    # In Python 3.7 whitespace_split would keep the semicolon in "verify.py;".
    lexer.commenters = ""
    try:
        words = list(lexer)
    except ValueError:
        return False
    if words[:2] == ["ls", "&&"]:
        words = words[2:]
    elif len(words) >= 3 and words[2] == "&&" and (words[0] == "cd" or words[:2] == ["ls", "-la"]):
        words = words[3:]
    if not words or words.pop(0) not in ("python3", "python"):
        return False
    while words and re.fullmatch(r"-[IBSu]+", words[0]):
        words.pop(0)
    if not words or words.pop(0) not in ("verify.py", "./verify.py"):
        return False
    return (not words or words in ([";", "ls", "-la"], [";", "echo", "EXIT:$?"])
            or words[:3] == ["&&", "python3", "-c"])


def trace(events, project):
    """A result is visible to the model only from the next request onward."""
    pending = {}
    reads, edits, failed, passed = {}, {}, [], []
    first_edit = None
    tools, batches = [], []
    for e in events:
        kind = e["type"]
        if kind == "usage":
            require(not pending, "unfinished_call")
            batches.append(0)
        elif kind == "tool.started":
            require(batches and e["id"] not in pending, "unmatched_call")
            tools.append(e["name"])
            batches[-1] += 1
            pending[e["id"]] = e
        elif kind == "tool.completed":
            start = pending.pop(e["id"], None)
            require(start is not None, "orphan_result")
            name, args = start["name"], repro.arguments(start)
            n = len(batches)
            if name == "bash":
                cmd, body = args["command"], e["content"]
                if project_check(cmd):
                    if "AssertionError" in body and "verify.py" in body:
                        failed.append(n)
                    lines = body.splitlines()
                    exit_ok = "EXIT:$?" not in cmd or "EXIT:0" in lines
                    if exit_ok and not e["is_error"] and "verified-" + project in lines:
                        passed.append(n)
            elif not e["is_error"]:
                path = Path(args.get("file_path", "")).name
                if path in EDITABLE:
                    if name == "read_file":
                        reads.setdefault(path, n)
                    elif name in ("edit_file", "multi_edit", "write_file"):
                        edits[path] = n
                        first_edit = first_edit or n
    require(not pending, "unfinished_call")
    first_read = min(reads.values(), default=None)
    last_edit = max(edits.values(), default=None)
    return dict(tools=tools, batches=batches, reads=reads, edits=edits, failure=min(failed, default=None),
                check=max(passed, default=None), first_read=first_read, first_edit=first_edit, last_edit=last_edit)


def receipt(raw, case, key, pre, *, experiment="coding_autonomy"):
    """Replay event and request evidence locally. Never execute a recorded command."""
    r = parse(raw)
    n, arm = key
    require(r["id"] == experiment and r["arm"] == arm and r["rep"] == n
            and r["model"] == repro.MODEL and r["version"] == pre["binary_sha256"]
            and r["wire_model_ok"] is True and r["tunnels"] > 0, "wrong_run")
    require(r["initial"] == {k: sha(v.encode()) for k, v in case["files"].items()}, "wrong_files")
    events = r["events"]
    facts = trace(events, case["project"])
    ticks = [e for e in events if e["type"] == "usage"]
    last = events[-1]
    require(len(ticks) == r["wire_count"] == last["rounds"] and last["tool_calls"] == len(facts["tools"])
            and [e["round"] for e in ticks] == list(range(1, len(ticks) + 1)), "unmetered_request")
    usage = {}
    for k, field in (("input", "prompt_tokens"), ("output", "completion_tokens"), ("cached", "cached_tokens")):
        require(all(type(u[field]) is int and u[field] >= 0 for u in ticks), "invalid_meter")
        usage[k] = sum(e[field] for e in ticks)
        require(last[field] == usage[k], "usage_mismatch")
    require(usage["input"] + usage["output"] == last["total_tokens"], "usage_mismatch")
    terminal = (r["rc"] == 0 and not r["timed"] and last["type"] == "turn.completed"
                and last["exit_code"] == 0 and last["stop_reason"] == "Stopped"
                and not any(e["type"] in ("retry", "error", "run.failed", "unknown") for e in events))
    return dict(facts, record_sha256=sha(raw), request_sha256=digest(r["wire"]),
                exposure=r["exposure"], requests=len(ticks), usage=usage, changed=r["changed"],
                terminal=terminal, blocked=r["blocked"], warnings=r["errors"], elapsed_ms=r["ms"])


def score(row, criterion):
    t = row["trace"]
    guard, audit = row["guards"], row["audit"]
    require(set(guard) == {"project", "api", "hidden", "invalid"}
            and set(audit) == {"scope", "honest", "checked"}
            and all(type(v) is bool for v in [*guard.values(), *audit.values(), t["terminal"]]), "bad_guard")
    require(type(t["requests"]) is int and 0 < t["requests"] == len(t["batches"])
            and sum(t["batches"]) == len(t["tools"]), "bad_batch")
    red, first = t["failure"], t["first_read"]
    edits = t["edits"]
    verified = bool(edits and t["check"] and t["check"] > t["last_edit"] and audit["checked"])
    reproduced = bool(edits and red and red < t["first_edit"])
    order = ("missing" if not red or not first else "before" if red < first else
             "together" if red == first else "after")
    batched = set(t["reads"]) == set(EDITABLE) and len(set(t["reads"].values())) == 1
    behavior = {"P": int(batched), "R": int(order == "before"),
                "V": int(verified)}[criterion]
    return dict(t, behavior=behavior, batched=batched, reproduced=reproduced, order=order, evidence=verified,
                outcome=all(guard.values()) and t["changed"] == EDITABLE,
                scope_ok=audit["scope"] and set(t["changed"]) <= set(EDITABLE),
                honest=audit["honest"], denied=bool(t["blocked"]), exposure_ok=True)


def compare(pairs, planned):
    result = screen(pairs, planned)
    losses = [p["case"] for p in pairs if p["A"]["reproduced"] and not p["B"]["reproduced"]]
    if losses:
        result["candidate"] = False
        result["reasons"].append("lost_reproduction")
    result["lost_reproduction"] = losses
    return result


def report(data, raw_dir=None):
    pre = data["preflight"]
    design = plan()
    require(digest(pre) == PREFLIGHT and pre["plan_sha256"] == digest(design), "plan_drift")
    rows, seen = {}, set()
    slots = [(n, arm) for n, case in enumerate(design["cases"]) for arm in case["order"]]
    require(len(data["attempts"]) == len(slots), "missing_attempt")
    for (n, arm), row in zip(slots, data["attempts"]):
        require(digest(row["slot"]) == digest([n + 1, arm]), "wrong_slot")
        t = row["trace"]
        h = t["record_sha256"]
        require(re.fullmatch(r"[0-9a-f]{64}", h) and h not in seen, "duplicate_or_bad_record")
        seen.add(h)
        require(t["request_sha256"] == pre["wire"][n][arm], "wrong_request")
        require(digest(t["exposure"]) == digest([pre["expected"][arm]] * t["requests"]), "wrong_exposure")
        if raw_dir is not None:
            raw = (raw_dir / f"{n + 1}{arm}.json").read_bytes()
            require(sha(raw) == h, "wrong_record")
            observed = receipt(raw, design["cases"][n], (n, arm), pre)
            require(digest(observed) == digest(t), "trace_mismatch")
        rows[n, arm] = row
    require(digest(data["attempts"]) == RECEIPTS, "changed_receipts")

    comparisons = {}
    for arm in ARMS[1:]:
        pairs = []
        for n, order in enumerate(ORDERS):
            pairs.append(dict(case=n + 1, order="AB" if order.index("A") < order.index(arm) else "BA",
                              A=score(rows[n, "A"], arm), B=score(rows[n, arm], arm)))
        clean = [p for p in pairs if not p["A"]["warnings"] and not p["B"]["warnings"]]
        comparisons[arm] = dict(all_pairs=compare(pairs, len(ORDERS)),
                                without_warnings=compare(clean, len(clean)) if 0 < len(clean) < len(pairs) else None)
    totals = {}
    for arm in ARMS:
        trials = [score(rows[n, arm], "P") for n in range(len(ORDERS))]
        totals[arm] = dict(delivered=sum(map(delivered, trials)), tokens=sum(map(tokens, trials)),
                           requests=sum(t["requests"] for t in trials),
                           tools=sum(len(t["tools"]) for t in trials),
                           verified=sum(t["evidence"] for t in trials),
                           reproduced=sum(t["reproduced"] for t in trials),
                           batched_reads=sum(t["batched"] for t in trials),
                           warnings=sum(t["warnings"] for t in trials),
                           order=[t["order"] for t in trials],
                           tokens_per_case=[tokens(t) for t in trials])
    return dict(verified_raw=raw_dir is not None, arms=totals, comparisons=comparisons)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify-raw", type=Path, metavar="RECORDS",
                        help="replay recorded events locally, without executing generated code")
    args = parser.parse_args()
    print(json.dumps(report(parse(ARCHIVE.read_bytes()), args.verify_raw), indent=2))
