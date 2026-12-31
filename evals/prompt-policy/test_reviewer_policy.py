"""Exercise the complete native Reviewer text without building or running Rust."""
import ast
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from constraints import RULES, variant
from reviewer_policy import render


HERE = Path(__file__).resolve().parent
DEEPSEEK = "deepseek-v4.1-flash-1214"
QWEN = "Qwen4-35B-A3B"


def native(model):
    path = HERE.parents[1] / "crates/atomcode-review/src/persona.rs"
    source = path.read_text(encoding="utf-8")
    base = ast.literal_eval(source.split("let base = format!(")[1].split(");\n")[0])
    rules = source.split('const RULES: &str = r#"')[1].split('"#;')[0]
    literal = source.split("const FIRM_REVIEW_DISCIPLINE: &str = ")[1].split(";\n")[0]
    return base.format(model=model, RULES=rules) + ast.literal_eval(literal)


class ReviewerPolicy(unittest.TestCase):
    def test_one_rule_at_a_time(self):
        for model in (DEEPSEEK, QWEN):
            base = native(model)
            for key, topic in (("review_repeat", "identical"), ("review_empty", "clean")):
                row = RULES[key][1]
                for text in (base, (base + "\n## SAFETY\n保留  \n").replace("\n", "\r\n"),
                             base + "\n## SAFETY\n引用 " + row):
                    with self.subTest(model=model, key=key, tail=text[-10:]):
                        cut = variant(key, text)
                        self.assertEqual(render(model, key, "mandatory", text), text)
                        self.assertEqual(render(model, key, "disabled", text), cut)
                        for active in (True, False):
                            self.assertEqual(render(model, key, "conditional", text, active=active),
                                             text if active else cut)
                        result = render(model, key, "recommended", text)
                        before, _, after = text.partition(row)
                        line = result[len(before):len(result) - len(after)]
                        self.assertEqual(result, before + line + after)
                        self.assertEqual(line.splitlines(), [line])
                        self.assertIn("Recommendation", line)
                        self.assertIn(topic, line)
                        self.assertNotIn(row, line)

    def test_reject_parameters(self):
        text = native(QWEN)
        key = "review_repeat"
        for args in ((DEEPSEEK, key, "mandatory", text),
                     ("other", key, "mandatory", text.replace(QWEN, "other")),
                     (QWEN, "review_stop", "disabled", text),
                     (QWEN, key, "off", text), (QWEN, key, "conditional", text)):
            with self.assertRaises(ValueError):
                render(*args)
        for active in (0, 1, "false", None):
            with self.assertRaises(ValueError):
                render(QWEN, key, "conditional", text, active=active)
        with self.assertRaises(ValueError):
            render(QWEN, key, "mandatory", text, active=False)

    def test_reject_bad_source_even_when_retained(self):
        text = native(QWEN)
        for key in ("review_empty", "review_repeat"):
            heading, row = RULES[key]
            for bad in (text.replace("AtomCode Reviewer", "Other Reviewer"),
                        text + "\n" + native(DEEPSEEK).splitlines()[0],
                        text.replace(heading, ""), text + "\n" + heading,
                        text.replace(row, ""), text + "\n" + row,
                        text + "\n" + row + "  ",
                        text.replace(row, "  ## OTHER\n" + row),
                        text.replace(row, "## OTHER\n" + row),
                        text.replace(row, "").replace(heading, row + "\n" + heading)):
                with self.assertRaises(ValueError):
                    render(QWEN, key, "mandatory", bad)

    def test_cli_preserves_bytes_and_rejects_missing_condition(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "native.txt"
            text = native(QWEN).replace("\n", "\r\n")
            path.write_bytes(text.encode())
            cmd = [sys.executable, "-IBS", str(HERE / "reviewer_policy.py"),
                   "--input", str(path), "--model", QWEN, "--key", "review_empty"]
            self.assertEqual(subprocess.check_output(cmd), text.encode())
            cmd += ["--level", "conditional"]
            error = subprocess.run(cmd, capture_output=True)
            self.assertNotEqual(error.returncode, 0)
            self.assertEqual(error.stdout, b"")
            self.assertEqual(subprocess.check_output(cmd + ["--active", "false"]),
                             variant("review_empty", text).encode())
