"""Check deletions by position, independently of the variant selectors."""
from pathlib import Path
import re
import unittest

from constraints import RULES, variant


def cases():
    crates = Path(__file__).resolve().parents[2] / "crates"
    for group, name, keys in (
        ("tool", "TOOL", "list glob grep read python bash self"),
        ("exec", "EXECUTION", "skill fix verify finish retry past report"),
        ("review", "REVIEW", "signpost report repeat stop empty"),
    ):
        if group == "review":
            source = (crates / "atomcode-review/src/persona.rs").read_text(encoding="utf-8")
            raw, = re.findall(r'^const FIRM_REVIEW_DISCIPLINE: &str = "(.*?)";$', source, re.M | re.S)
            block = raw.replace("\\\n", "").replace(r'\"', '"').replace(r"\n", "\n")
        else:
            sections = (Path(__file__).parent / "fixtures/mandatory.txt").read_text(encoding="utf-8")
            tool, execution = sections.split("## EXECUTION DISCIPLINE (MANDATORY):")
            block = tool.rstrip() if group == "tool" else "## EXECUTION DISCIPLINE (MANDATORY):" + execution
            block = "\n\n" + block
        heading, *rows = block.strip().splitlines()
        if group == "tool":
            rows.pop(0)  # Introduction
        for key, row in zip(keys.split(), rows):
            yield f"{group}_{key}", "## GENERAL\nKeep everything." + block, heading, row


class Constraints(unittest.TestCase):
    def test_keys(self):
        expected = {key for key, *_ in cases()} | {"skill_first", "todo_eager"}
        self.assertEqual(len(expected), 21)
        self.assertEqual(RULES.keys(), expected)

    def test_exact_deletion(self):
        for key, original, _, row in cases():
            for tail in ("", "\n", "\n\n## SAFETY\n保留原文。  \n"):
                with self.subTest(key=key, tail=tail):
                    before, _, after = (original + tail).partition(row)
                    expected = before + (after[1:] if after.startswith("\n") else after)
                    self.assertEqual(variant(key, original + tail), expected)

    def test_invalid(self):
        for key, original, heading, row in cases():
            missing = original.replace(row, "")
            for invalid in (missing, original + "\n" + row, original.replace(heading, ""),
                            original + "\n" + heading, missing + "\n## OTHER\n" + row,
                            original.replace(row, row + " altered")):
                with self.subTest(key=key), self.assertRaises(ValueError):
                    variant(key, invalid)

    def test_nonstatic(self):
        original = next(cases())[1]
        for key in ("skill_first", "todo_eager", "unknown"):
            with self.subTest(key=key), self.assertRaises((ValueError, KeyError)):
                variant(key, original)
