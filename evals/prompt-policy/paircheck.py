"""Check the sole permitted difference between two captured first requests."""
import ast
import json
from pathlib import Path

from constraints import RULES, variant


def _reminders():
    src = Path(__file__).resolve().parents[2] / "crates/atomcode-coding/src"
    skill = (src / "skill_first.rs").read_text(encoding="utf-8")
    _, body = skill.split("const SKILL_FIRST_BODY: &str =")
    todo = (src / "todo.rs").read_text(encoding="utf-8")
    strong, = (line.strip() for line in todo.splitlines()
               if line.strip().startswith('"This request shows strong signals'))
    # Both Rust literals use escapes shared with Python.
    return {
        key: f"<system-reminder>\n{ast.literal_eval(literal)}\n</system-reminder>"
        for key, literal in (("skill_first", body.split(";\n", 1)[0].strip()),
                             ("todo_eager", strong))
    }


_REMINDERS = _reminders()


def _is_task(message):
    if message.get("role") != "user":
        return False
    content = message.get("content")
    if isinstance(content, list):
        content = "".join(part["text"] for part in content if isinstance(part, dict)
                          and part.get("type") == "text" and isinstance(part.get("text"), str))
    return (isinstance(content, str) and bool(content.strip())
            and not content.lstrip().startswith("<system-reminder>"))


def matches(key: str, a: dict, b: dict) -> bool:
    """Compare normalized JSON requests without changing either input."""
    if not isinstance(key, str) or key not in RULES or not isinstance(a, dict) or not isinstance(b, dict):
        return False
    messages = a.get("messages")
    if not isinstance(messages, list) or not all(isinstance(m, dict) for m in messages):
        return False
    systems = [i for i, m in enumerate(messages) if m.get("role") == "system"]
    if not systems:
        return False

    expected = messages.copy()
    if key in _REMINDERS:
        targets = [i for i, m in enumerate(messages)
                   if m.get("role") == "user" and m.get("content") == _REMINDERS[key]]
        if len(targets) != 1 or not any(map(_is_task, messages[:targets[0]])):
            return False
        del expected[targets[0]]
    else:
        if len(systems) != 1 or not any(map(_is_task, messages)):
            return False
        index = systems[0]
        original = messages[index].get("content")
        if not isinstance(original, str):
            return False
        try:
            changed = variant(key, original)
        except ValueError:
            return False
        expected[index] = dict(messages[index], content=changed)

    # JSON booleans must stay distinct from 0 and 1, even in nested tool schemas.
    return json.dumps(dict(a, messages=expected), sort_keys=True) == json.dumps(b, sort_keys=True)
