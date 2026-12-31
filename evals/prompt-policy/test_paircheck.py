"""Offline checks for single-rule first-request pairs."""
from copy import deepcopy
from pathlib import Path
import re
import unittest

from constraints import variant
from paircheck import matches
from test_constraints import cases


def reminder(file, start):
    source = Path(__file__).resolve().parents[2] / "crates/atomcode-coding/src" / file
    raw, = re.findall(r'"(' + start + r'.*?)(?<!\\)"', source.read_text(encoding="utf-8"), re.S)
    body = raw.replace("\\\n", "").replace(r'\"', '"')
    return dict(role="user", content=f"<system-reminder>\n{body}\n</system-reminder>")


SYSTEM = dict(role="system", content="persona", name="agent")
TASK = dict(role="user", content="Refactor storage")
SKILL = reminder("skill_first.rs", "Before you explore")
TODO = reminder("todo.rs", "This request shows strong signals")
SOFT = reminder("todo.rs", "Before acting, decide")


def request(*messages):
    return dict(messages=deepcopy(list(messages)), tool_choice="auto",
                tools=[{"type": "function", "function": {"name": "read", "strict": True}}])


class PairCheck(unittest.TestCase):
    def check_pair(self, key, a, b, result):
        before = deepcopy((a, b))
        self.assertIs(matches(key, a, b), result)
        self.assertEqual((a, b), before)

    def test_static(self):
        for key, original, _, _ in cases():
            with self.subTest(key=key):
                system = dict(SYSTEM, content=original)
                changed = dict(system, content=variant(key, original))
                a = request(system, TASK, SKILL)
                self.check_pair(key, a, request(changed, TASK, SKILL), True)
                for b in (a, request(changed, TASK), request(changed, SKILL, TASK),
                          request(changed, dict(TASK, content="other"), SKILL),
                          request(dict(changed, name="other"), TASK, SKILL)):
                    self.check_pair(key, a, b, False)
                self.check_pair(key, request(system, SYSTEM, TASK),
                                request(changed, SYSTEM, TASK), False)
                self.check_pair(key, request(system, SKILL), request(changed, SKILL), False)
                self.check_pair(key, request(SYSTEM, TASK), request(changed, TASK), False)

    def test_dynamic(self):
        a = request(SYSTEM, TASK, SKILL, TODO)
        for key, target, other in (("skill_first", SKILL, TODO), ("todo_eager", TODO, SKILL)):
            with self.subTest(key=key):
                b = request(SYSTEM, TASK, other)
                self.check_pair(key, a, b, True)
                altered = deepcopy(b)
                altered["tools"][0]["function"]["strict"] = 1
                for invalid in (a, request(SYSTEM, TASK, target), request(SYSTEM, TASK),
                                dict(b, stream=True), dict(b, tool_choice="none"), altered):
                    self.check_pair(key, a, invalid, False)
                self.check_pair(key, request(SYSTEM, TASK, target, target),
                                request(SYSTEM, TASK, target), False)
                self.check_pair(key, request(SYSTEM, target, TASK), request(SYSTEM, TASK), False)
                for prefix in ((TASK,), (SYSTEM,), (SYSTEM, other), (SYSTEM, dict(TASK, content=" "))):
                    self.check_pair(key, request(*prefix, target), request(*prefix), False)
                for wrong in (dict(target, role="assistant"), SOFT,
                              dict(target, content=target["content"] + " extra"),
                              dict(target, content=target["content"].replace("\n", r"\n"))):
                    self.check_pair(key, request(SYSTEM, TASK, wrong), request(SYSTEM, TASK), False)

    def test_unknown_and_multipart_task(self):
        task = dict(TASK, content=[dict(type="text", text=TASK["content"])])
        a, b = request(SYSTEM, task, SKILL), request(SYSTEM, task)
        self.check_pair("unknown", a, b, False)
        self.check_pair("skill_first", a, b, True)
