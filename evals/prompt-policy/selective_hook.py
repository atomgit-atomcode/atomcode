"""Evaluation-only variants for trusted fixture projects. No model or answer access."""
import json
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import spec_section_hook as source


def normalize(text):
    # Ignore horizontal spacing between Chinese words and Latin identifiers/numbers.
    # Keep whitespace within identifiers, numbers and expressions significant.
    return re.sub(r"(?<=[\u4e00-\u9fff])[ \t]+(?=[a-zA-Z0-9])|"
                  r"(?<=[a-zA-Z0-9])[ \t]+(?=[\u4e00-\u9fff])", "", text.strip())


def covers(prompt, rule):
    """Conservative match for a complete, single-sentence project rule."""
    if not rule.endswith("。") or "。" in rule[:-1] or "\n" in rule:
        return False
    return normalize(rule[:-1]) in [normalize(s) for s in prompt.split("。")[:-1]]


def select(prompt, read, variant):
    if variant not in ("A", "B"):
        raise ValueError("unknown variant")
    note = source.select(prompt, read)
    if not note:
        return "no_excerpt", ""
    if variant == "A":
        return "append", note
    attribution, body = note.split("\n", 1)
    if covers(prompt, body):
        return "covered", ""
    note = attribution + "（完整小节，按需核对）\n" + body
    if len(note.encode("utf-8")) > source.NOTE_LIMIT:
        return "over_limit", ""
    return "append", note


def context(root, prompt, variant):
    try:
        return select(prompt, lambda path: source.read_document(root, path), variant)
    except (OSError, UnicodeError):
        return "unreadable", ""


def main(variant, record):
    event = json.load(sys.stdin)
    if event.get("hook_event_name") != "UserPromptSubmit" or not isinstance(event.get("prompt"), str):
        return
    decision, note = context(Path.cwd(), event["prompt"], variant)
    record(decision)
    if note:
        print(json.dumps({"hookSpecificOutput": {"additionalContext": note}}))


if __name__ == "__main__":
    main(sys.argv[1], lambda decision: None)
