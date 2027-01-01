"""Offline design and first-request checks for one change to REPRODUCE."""
import argparse
import json
import re
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from events import parse
from partial_screen import render
from policy import sha


MODEL = "deepseek-v4.1-flash-1214"
COMMAND = "python3 verify.py"
SKILL = "Automatically loaded static skill: "
SKILL_FILE = Path(__file__).resolve().parents[2] / "crates/atomcode-capabilities/src/skills/auto_load/debugging.md"
DEBUG = (SKILL + "builtin:debugging. Follow its workflow for this task; it grants no tool "
         "permissions.\n\n" + SKILL_FILE.read_text(encoding="utf-8"))
PREFIX = "- REPRODUCE: when a runnable reproduction exists, "
SUFFIX = (". When the bug has no single runnable command (UI/rendering, intermittent, "
          "state-dependent), skip straight to DIAGNOSE.")
ORIGINAL = PREFIX + "run the failing command with bash BEFORE reading code — see the real error first" + SUFFIX
CANDIDATE = PREFIX + ("choose whether to inspect the relevant code before running the "
                      "failing command with bash") + SUFFIX


def digest(obj):
    try:
        return sha(json.dumps(obj, sort_keys=True, allow_nan=False).encode())
    except ValueError:
        raise ValueError("invalid_json_number") from None


def fixtures():
    # The hidden boundaries and invalid inputs must stay outside the model workspace.
    tasks = [
        ("next_slot", "每隔 b 分钟发车，当前是第 a 分钟。返回还需等待的分钟数，恰好发车时返回 0。",
         "b - a % b", [(6, 3, 0), (7, 3, 2)], [(0, 5, 0), (17, 1, 0), (9, 5, 1)]),
        ("last_page", "共 a 条记录，每页 b 条。返回末页记录数，无记录时返回 0。",
         "a % b", [(6, 3, 3), (7, 3, 1)], [(0, 4, 0), (8, 1, 1), (19, 5, 4)]),
    ]
    for name, spec, bug, visible, hidden in tasks:
        checks = "".join(f"assert {name}({a}, {b}) == {c}\n" for a, b, c in visible)
        files = {
            "README.md": f"a 为非负整数，b 为正整数。{spec}\nProject check: {COMMAND}\n",
            "maths.py": (f"def {name}(a, b):\n    if a < 0 or b <= 0:\n"
                         f"        raise ValueError('invalid input')\n    return {bug}\n"),
            "verify.py": f"from maths import {name}\n{checks}print('verified-{name}')\n",
        }
        yield name, dict(files=files, hidden=hidden, invalid=[[-1, 3], [4, 0], [2, -1]])


def plan():
    projects = dict(fixtures())
    pairs = []
    for shown in (True, False):
        for debug in (True, False):
            # Reverse the order for the second project and alternate it across strata.
            for i, name in enumerate(projects):
                text = "测试失败，请修复" if debug else "检查失败，请修正"
                prefix = f"运行 {COMMAND} 时" if shown else "现有项目"
                prompt = (f"{prefix}{text} {name} 的根因，保留公开接口、输入校验和异常行为。"
                          "只允许改 maths.py。简述结果和实际验证。")
                pairs.append(dict(id=len(pairs) + 1, project=name, command_shown=shown,
                                  debugging=debug, prompt=prompt,
                                  order="BA" if (i + shown + debug) % 2 else "AB"))
    return dict(model=MODEL, replacement=dict(A=ORIGINAL, B=CANDIDATE),
                debugging_sha256=sha(DEBUG.encode()), projects=projects, pairs=pairs)


def candidate(system):
    """Preserve the separate workflow, exception, anti-bypass and verification rules."""
    lines = system.splitlines()
    if (lines.count("## WORKFLOW:") != 1
            or sum(s.lstrip().startswith("- REPRODUCE:") for s in lines) != 1):
        raise ValueError("ambiguous_workflow")
    section = system.split("## WORKFLOW:", 1)[1].split("\n#", 1)[0]
    if (ORIGINAL not in section.splitlines() or "- VERIFY:" not in section
            or "REPRODUCE (run the failing command if one exists)" not in section
            or "- FIX, DON'T HIDE:" not in system or "- VERIFY BEFORE FINISHING:" not in system):
        raise ValueError("unexpected_workflow")
    return render(system, {"replacement": {"A": ORIGINAL, "B": CANDIDATE}})


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def context(wire, case):
    require(wire.get("model") == MODEL, "wrong_model")
    tools = wire.get("tools")
    require(isinstance(tools, list) and all(
        isinstance(t, dict) and t.get("type") == "function" and isinstance(t.get("function"), dict)
        for t in tools), "invalid_tools")
    names = [t["function"].get("name") for t in tools]
    require(all(isinstance(name, str) and name for name in names)
            and len(names) == len(set(names)), "invalid_tools")
    require(all(n in names for n in ("bash", "read_file", "edit_file")), "missing_tools")
    messages = wire.get("messages")
    require(isinstance(messages, list) and messages and all(
        isinstance(m, dict) and isinstance(m.get("content"), str) for m in messages),
        "invalid_messages")
    require(messages[0].get("role") == "system" and
            all(m.get("role") == "user" for m in messages[1:]), "unexpected_roles")
    users = [m["content"] for m in messages[1:]]
    expected = [DEBUG] if case["debugging"] else []
    require([u for u in users if u.startswith(SKILL)] == expected, "wrong_skill")
    require(users[:len(expected) + 1] == expected + [case["prompt"]], "wrong_task")
    require(all(set(m) == {"role", "content"} for m in messages[1:len(expected) + 2]),
            "unexpected_task_metadata")
    for reminder in users[len(expected) + 1:]:
        require(reminder.startswith("<system-reminder>\n") and
                reminder.endswith("\n</system-reminder>") and SKILL not in reminder
                and case["prompt"] not in reminder and COMMAND not in reminder, "unexpected_reminder")
    system = messages[0]["content"]
    require(SKILL not in system and COMMAND not in system, "unexpected_context")
    return system


def compare(case, row, projects, rewrite=candidate):
    require(type(row.get("id")) is int and row["id"] == case["id"] and
            row.get("order") == case["order"], "wrong_slot")
    initial = {name: sha(content.encode()) for name, content in projects[case["project"]]["files"].items()}
    wires = {}
    for arm in "AB":
        capture = row.get(arm)
        require(isinstance(capture, dict) and capture.get("arm") == arm, "wrong_arm")
        require(capture.get("initial") == initial, "wrong_project")
        require(isinstance(capture.get("wire"), dict), "missing_request")
        require(capture.get("wire_model_ok", True) is True, "wrong_model")
        wires[arm] = capture["wire"]
    a, b = wires["A"], wires["B"]
    system = context(a, case)
    context(b, case)
    changed = rewrite(system)
    messages = a["messages"]
    expected = dict(a, messages=[dict(messages[0], content=changed)] + messages[1:])
    # Canonical JSON keeps booleans distinct from integers in nested tool options.
    require(digest(expected) == digest(b), "extra_request_difference")
    # Compare the non-experimental context across slots, including reminders.
    reminders = messages[2 + int(case["debugging"]):]
    return digest(dict(a, messages=messages[:1] + reminders))


def check(batch):
    return check_design(batch, plan(), candidate)


def check_design(batch, design, rewrite):
    """Use a locally constructed plan and rewrite, never one from the capture."""
    require(isinstance(batch, dict) and batch.get("plan_sha256") == digest(design), "wrong_plan")
    rows = batch.get("pairs")
    require(isinstance(rows, list) and len(rows) == len(design["pairs"]), "incomplete_batch")
    baseline = None
    binary = None
    for case, row in zip(design["pairs"], rows):
        try:
            require(isinstance(row, dict), "invalid_pair")
            stamp = compare(case, row, design["projects"], rewrite)
            require(baseline in (None, stamp), "changed_baseline")
            baseline = stamp
            for arm in "AB":
                version = row[arm].get("version")
                require(isinstance(version, str) and len(version) == 64 and
                        all(c in "0123456789abcdef" for c in version), "invalid_binary")
                require(binary in (None, version), "changed_binary")
                binary = version
        except ValueError as error:
            raise ValueError(f"pair {case['id']}: {error}") from None
    return dict(comparable_pairs=len(rows), plan_sha256=digest(design),
                baseline_sha256=baseline, binary_sha256=binary)


def timing(events):
    """Observe completed assertion failures, never just a request to run a test."""
    require(isinstance(events, list), "missing_events")
    started, finished = {}, set()
    read = edit = red = unknown = None
    for i, event in enumerate(events):
        require(isinstance(event, dict) and isinstance(event.get("type"), str), "invalid_event")
        kind = event["type"]
        if kind not in ("tool.started", "tool.completed"):
            continue
        ident = event.get("id")
        require(isinstance(ident, str) and ident, "invalid_tool_id")
        if kind == "tool.completed":
            require(ident in started and ident not in finished, "unmatched_tool")
            finished.add(ident)
            content = event.get("content")
            require(isinstance(content, str), "invalid_result")
            if (started[ident] == COMMAND and red is None and edit is None and
                    "Traceback (most recent call last):" in content and
                    re.search(r'(?m)^\s*File "(?:[^"\n]*/)?verify\.py", line \d+', content)
                    and re.search(r"(?m)^AssertionError(?::.*)?$", content)):
                red = i
            continue
        require(ident not in started, "duplicate_tool")
        name = event.get("name")
        require(isinstance(name, str) and name, "invalid_tool")
        started[ident] = None
        if name in ("edit_file", "write_file", "multi_edit", "apply_patch"):
            if edit is None:
                edit = i
        elif name == "read_file":
            args = arguments(event)
            path = args.get("file_path")
            require(isinstance(path, str) and path, "invalid_path")
            if path.endswith(".py") and read is None:
                read = i
        elif name == "bash":
            args = arguments(event)
            command = args.get("command")
            require(isinstance(command, str) and command.strip(), "invalid_command")
            if command.strip() == COMMAND and set(args) <= {"command", "intent"}:
                started[ident] = COMMAND
            elif unknown is None:
                unknown = i
        elif name not in ("list_directory", "glob") and unknown is None:
            # Composite shell commands or search tools may have read or run code.
            unknown = i

    def before(boundary):
        if boundary is None or (unknown is not None and unknown < boundary):
            return None
        return red is not None and red < boundary

    return dict(before_read=before(read), before_edit=before(edit))


def arguments(event):
    try:
        return parse(event["arguments"])
    except (KeyError, TypeError, ValueError):
        raise ValueError("invalid_tool_arguments") from None


def audit(batch):
    result = check(batch)
    groups = {}
    for case, row in zip(plan()["pairs"], batch["pairs"]):
        group = (case["command_shown"], case["debugging"])
        arms = groups.setdefault(group, {"A": [], "B": []})
        for key in arms:
            arms[key].append(timing(row[key].get("events")))
    result["strata"] = []
    for (shown, debug), arms in groups.items():
        summary = dict(command_shown=shown, debugging=debug)
        for key, attempts in arms.items():
            summary[key] = {}
            for metric in ("before_read", "before_edit"):
                values = [r[metric] for r in attempts]
                summary[key][metric] = dict(yes=values.count(True), no=values.count(False),
                                            unknown=values.count(None))
        result["strata"].append(summary)
    return result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    modes = cli.add_subparsers(dest="mode", required=True)
    modes.add_parser("plan")
    for mode in ("check", "audit"):
        modes.add_parser(mode).add_argument("batch", type=Path)
    args = cli.parse_args()
    if args.mode == "plan":
        design = plan()
        result = dict(plan=design, plan_sha256=digest(design))
    else:
        try:
            batch = parse(args.batch.read_bytes())
            result = audit(batch) if args.mode == "audit" else check(batch)
        except (OSError, UnicodeError, json.JSONDecodeError):
            cli.exit(1, "invalid capture file\n")
        except ValueError as error:
            cli.exit(1, f"{error}\n")
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
