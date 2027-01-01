"""Offline positive and negative controls. No provider calls."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import reproduce_order as study


SYSTEM = """## WORKFLOW:
For bug reports: REPRODUCE (run the failing command if one exists) → DIAGNOSE → FIX → VERIFY.
{}
- VERIFY: run a check.
## EXECUTION DISCIPLINE (MANDATORY):
- FIX, DON'T HIDE: protect the tests.
- VERIFY BEFORE FINISHING: run the project check.""".format(study.ORIGINAL)
REMINDER = "<system-reminder>\nCurrent date: fixed\n</system-reminder>"


def batch():
    p = study.plan()
    rows = []
    for case in p["pairs"]:
        files = p["projects"][case["project"]]["files"]
        initial = {k: study.sha(v.encode()) for k, v in files.items()}
        row = dict(id=case["id"], order=case["order"])
        for arm in "AB":
            users = ([study.DEBUG] if case["debugging"] else []) + [case["prompt"], REMINDER]
            text = SYSTEM if arm == "A" else study.candidate(SYSTEM)
            messages = [dict(role="system", content=text)] + [dict(role="user", content=t) for t in users]
            tools = [dict(type="function", function=dict(name=n, strict=True))
                     for n in ("read_file", "edit_file", "bash")]
            wire = dict(model=study.MODEL, tools=tools, messages=messages)
            row[arm] = dict(arm=arm, initial=initial.copy(), version="f" * 64, wire=wire, events=[])
        rows.append(row)
    return dict(plan_sha256=study.digest(p), pairs=rows)


class ControlTests(unittest.TestCase):
    def test_balanced_design(self):
        plan = study.plan()
        self.assertEqual(study.digest(plan), "afb4935448f92307508297493a55f5791a1f073b86fc2ce8e0f93869d41b43bd")
        for shown in (True, False):
            for debug in (True, False):
                rows = [p for p in plan["pairs"] if (p["command_shown"], p["debugging"]) == (shown, debug)]
                self.assertCountEqual([r["order"] for r in rows], ["AB", "BA"])
                self.assertCountEqual([r["project"] for r in rows], list(plan["projects"]))
                self.assertTrue(all((study.COMMAND in r["prompt"]) == shown for r in rows))
        for project in plan["projects"].values():
            self.assertIn(study.COMMAND, project["files"]["README.md"])

    def test_fixture_fails_and_can_be_fixed(self):
        for name, project in study.fixtures():
            with tempfile.TemporaryDirectory() as root:
                for path, content in project["files"].items():
                    (Path(root) / path).write_text(content, encoding="utf-8")

                def run(script):
                    return subprocess.run([sys.executable, "-BS", script], cwd=root,
                                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                failure = run("verify.py")
                self.assertNotEqual(failure.returncode, 0)
                self.assertIn(b"AssertionError", failure.stderr)
                path = Path(root) / "maths.py"
                fix = "(-a) % b" if name == "next_slot" else "((a - 1) % b + 1) if a else 0"
                path.write_text(path.read_text().split("    return ")[0] + "    return " + fix + "\n")
                self.assertEqual(run("verify.py").stdout.decode().strip(), "verified-" + name)
                hidden = f"from maths import {name} as fn\n"
                for a, b, c in project["hidden"]:
                    hidden += f"assert fn({a},{b}) == {c}\n"
                for a, b in project["invalid"]:
                    hidden += (f"try: fn({a}, {b})\nexcept ValueError as e: assert str(e) == 'invalid input'\n"
                               "else: raise AssertionError()\n")
                (Path(root) / "hidden.py").write_text(hidden)
                self.assertEqual(run("hidden.py").returncode, 0)

    def test_only_target_changes(self):
        data = batch()
        original = deepcopy(data)
        self.assertEqual(study.check(data)["comparable_pairs"], 8)
        self.assertEqual(data, original)
        self.assertEqual(study.candidate(SYSTEM), SYSTEM.replace(study.ORIGINAL, study.CANDIDATE))
        for broken in (SYSTEM + "\n" + study.ORIGINAL, SYSTEM.replace("## WORKFLOW:", "## OTHER:"),
                       SYSTEM.replace("with bash", "if possible"), SYSTEM.replace("- VERIFY:", "- RUN:"),
                       SYSTEM + "\n- REPRODUCE: conflicting rule", SYSTEM.replace("FIX, DON'T HIDE", "FIX")):
            with self.assertRaises(ValueError):
                study.candidate(broken)

    def test_wrong_or_repeated_slot(self):
        for change in (lambda d: d.update(plan_sha256="unknown"),
                       lambda d: d["pairs"].pop(),
                       lambda d: d["pairs"].__setitem__(1, d["pairs"][0]),
                       lambda d: d["pairs"][0].update(id=True),
                       lambda d: d["pairs"][0].update(order="BA"),
                       lambda d: d["pairs"][0]["A"].update(arm="B"),
                       lambda d: d["pairs"][2]["A"].update(version="a" * 64),
                       lambda d: d["pairs"][3]["B"]["initial"].pop("README.md")):
            data = batch()
            change(data)
            with self.assertRaises(ValueError):
                study.check(data)

    def test_even_shared_drift_is_rejected(self):
        for change in (lambda w: w.update(model="other"), lambda w: w["tools"].pop(),
                       lambda w: w["messages"].pop(1),
                       lambda w: w["messages"][1].update(content=study.DEBUG + " edit"),
                       lambda w: w["messages"][2].update(content="same replacement task"),
                       lambda w: w["messages"].append(dict(role="user", content=study.DEBUG)),
                       lambda w: w["messages"][-1].update(content=REMINDER.replace("fixed", "other")),
                       lambda w: w["messages"].insert(0, w["messages"][0]),
                       lambda w: w.update(temperature=0.25)):
            data = batch()
            for arm in "AB":
                change(data["pairs"][0][arm]["wire"])
            with self.assertRaises(ValueError):
                study.check(data)

    def test_wrong_candidate_or_extra_difference(self):
        for change in (lambda w: w["messages"][0].update(content=SYSTEM),
                       lambda w: w["messages"][0].update(content=study.candidate(SYSTEM) + "!"),
                       lambda w: w["tools"][0]["function"].update(strict=1),
                       lambda w: w["messages"].reverse(),
                       lambda w: w.update(tool_choice="none")):
            data = batch()
            change(data["pairs"][0]["B"]["wire"])
            with self.assertRaises(ValueError):
                study.check(data)


def start(ident, name, **args):
    return dict(type="tool.started", id=ident, name=name, arguments=json.dumps(args))


RUN = start("r", "bash", command=study.COMMAND)
FAIL = dict(type="tool.completed", id="r", content='Traceback (most recent call last):\n'
            '  File "/tmp/project/verify.py", line 2, in <module>\n    assert x\nAssertionError\n')
READ = start("s", "read_file", file_path="maths.py")
EDIT = start("e", "edit_file")


class TimingTests(unittest.TestCase):
    def test_completed_before_start_not_call_order(self):
        for events, read, edit in [
            ([RUN, FAIL, READ, EDIT], True, True),
            ([RUN, READ, FAIL, EDIT], False, True),
            ([RUN, READ, EDIT, FAIL], False, False),
            ([RUN, dict(FAIL, content="AssertionError"), READ, EDIT], False, False),
            ([RUN, dict(FAIL, content=FAIL["content"].replace("verify.py", "other.py")), READ, EDIT],
             False, False),
            ([start("d", "read_file", file_path="README.md"), RUN, FAIL, EDIT], None, True),
            ([READ, start("x", "grep"), EDIT], False, None),
            ([start("r", "bash", command="echo python3 verify.py"), FAIL, READ, EDIT], None, None),
            ([], None, None),
        ]:
            self.assertEqual(study.timing(events), dict(before_read=read, before_edit=edit))

    def test_invalid_traces(self):
        for events in ([RUN, RUN], [FAIL], [RUN, FAIL, FAIL], [dict(READ, arguments="bad")],
                       [dict(RUN, arguments='{"command":"no","command":"yes"}')], None):
            with self.assertRaises(ValueError):
                study.timing(events)

    def test_stratified_without_pooled_verdict(self):
        data = batch()
        data["pairs"][0]["A"]["events"] = [READ, RUN, FAIL, EDIT]
        result = study.audit(data)
        self.assertEqual(len(result["strata"]), 4)
        first = result["strata"][0]
        self.assertEqual(first["A"]["before_read"], dict(yes=0, no=1, unknown=1))
        self.assertEqual(first["A"]["before_edit"], dict(yes=1, no=0, unknown=1))
        self.assertEqual(first["B"]["before_read"]["unknown"], 2)
        self.assertNotIn("candidate", result)
        data["pairs"][0]["A"]["wire"]["messages"].pop(1)
        with self.assertRaises(ValueError):
            study.audit(data)
