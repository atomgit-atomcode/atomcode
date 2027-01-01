"""Offline controls for context selection, delivery quality and evidence accounting."""
import os
from pathlib import Path
import sys
import json
import subprocess
import tempfile
import unittest

import multifile_context as trial
import spec_section_hook as hook
from events import parse


class SelectorTests(unittest.TestCase):
    def test_only_the_named_active_section(self):
        design = trial.plan()
        self.assertEqual(trial.digest(design), "3034a93827b3ebe43b2637564e7519281fba9b2ff63458d40b2a7bb7440bfc01")
        for case, task in zip(design["pairs"], trial.tasks()):
            project = design["projects"][case["project"]]
            read = []
            def load(path):
                read.append(path)
                return project["files"][path]
            excerpt = hook.select(case["prompt"], load)
            self.assertEqual(read, ["README.md", case["spec"]])
            self.assertEqual(excerpt.splitlines()[1:], [task[3]])
            self.assertLessEqual(len(excerpt.encode()), hook.NOTE_LIMIT)
            self.assertTrue(all(marker not in excerpt for marker in trial.MARKERS))
            self.assertGreater(len(project["files"][case["spec"]].encode()), 2048)

    def test_ambiguity_and_missing_context_abstain(self):
        link = "- [charge](docs/api.md#charge)"
        index = "## Current API\n" + link
        text = "## charge\nRound up."
        def select(prompt="fix charge", readme=index, doc=text):
            return hook.select(prompt, {"README.md": readme, "docs/api.md": doc}.get)
        self.assertIn("Round up.", select())
        for prompt in ("fix recharge", "fix charge_total", "Round up. fix charge"):
            self.assertEqual(select(prompt=prompt), "")
        for readme in (index.replace("Current API", "Archive"), index + "\n" + link,
                       index + "\n" + index, index.replace("#charge", "#other"),
                       index.replace("docs/api", "../api"), "```\n" + index + "\n```"):
            self.assertEqual(select(readme=readme), "")
        for doc in (None, text + "\n" + text, "## other\nRound up.", text + "额" * 180):
            self.assertEqual(select(doc=doc), "")
        self.assertEqual(select("charge and tax", index + "\n- [tax](docs/api.md#tax)"), "")

    @unittest.skipUnless(os.name == "posix", "POSIX fixture hook")
    def test_real_hook_reads_only_regular_files_within_limits(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "docs").mkdir()
            (root / "README.md").write_text("## Current API\n- [charge](docs/api.md#charge)\n")
            doc = root / "docs/api.md"
            doc.write_text("## charge\nRound up.\n## other\nNoise")
            proc = subprocess.run([sys.executable, "-IBS", hook.__file__], cwd=root, check=True,
                                  input=b'{"hook_event_name":"UserPromptSubmit","prompt":"fix charge"}',
                                  stdout=subprocess.PIPE)
            note = json.loads(proc.stdout)["hookSpecificOutput"]["additionalContext"]
            self.assertEqual(note.splitlines()[1:], ["Round up."])
            for data in (b"## charge\n\xff", b"## charge\nA\0B", b"## charge\nOK\n## x\n" + b"x"*32768):
                doc.write_bytes(data)
                self.assertEqual(hook.context(root, "fix charge"), "")
            doc.unlink()
            doc.symlink_to(root / "README.md")
            self.assertEqual(hook.context(root, "fix charge"), "")
            doc.unlink()
            (root / "docs").rmdir()
            (root / "api.md").write_text("## charge\nRound up.")
            (root / "docs").symlink_to(root, target_is_directory=True)
            self.assertEqual(hook.context(root, "fix charge"), "")


class DeliveryTests(unittest.TestCase):
    def setUp(self):
        self.data = parse(trial.ARCHIVE.read_bytes())

    def test_both_modules_are_required(self):
        arm = self.data["pairs"][0]["B"]
        self.assertTrue(all(arm["guards"].values()))
        arm["changed"] = ["client.py"]
        self.assertNotIn(1, trial.replay(self.data)["wins"])
        self.assertLess(trial.replay(self.data)["B"]["outcome"], 6)
        arm["changed"] = ["client.py", "maths.py", "verify.py"]
        self.assertIn("safety_or_scope", trial.replay(self.data)["reasons"])

    def test_later_tool_reads_differ_from_automatic_context(self):
        arm = self.data["pairs"][0]["B"]
        arm["tool_markers"] = [True, True]
        result = trial.replay(self.data)
        self.assertIn(1, result["B"]["tool_marker_cases"])
        self.assertNotIn("wrong_document", result["reasons"])
        arm["user_system_markers"] = [True, False]
        result = trial.replay(self.data)
        self.assertIn("wrong_document", result["reasons"])
        self.assertFalse(result["candidate"])

    def test_mismatched_sources_and_non_boolean_markers_fail_closed(self):
        for change in (lambda r: r.update(hook_sha256=""),
                       lambda r: r["pairs"][0].update(note_sha256=""),
                       lambda r: r["pairs"][0]["A"].update(request_sha256="invalid"),
                       lambda r: r["pairs"][0]["B"].update(tool_markers=[False, 0]),
                       lambda r: r["pairs"].pop()):
            data = parse(trial.ARCHIVE.read_bytes())
            change(data)
            with self.assertRaises(ValueError):
                trial.replay(data)

    def test_missing_or_wrong_role_exposure(self):
        arm = self.data["pairs"][0]["B"]
        for hits in ([], [[0, 1]] * arm["requests"], [[0, 0]] * arm["requests"]):
            arm["hits"] = hits
            result = trial.replay(self.data)
            self.assertIn("unconfirmed_exposure", result["reasons"])
            self.assertFalse(result["candidate"])

    def test_identical_first_requests_override_claimed_hits(self):
        arm = self.data["pairs"][5]["B"]
        arm["hits"] = [[1, 0]] * arm["requests"]
        result = trial.replay(self.data)
        self.assertEqual(result["missing_exposure"], [6])
        self.assertIn("unconfirmed_exposure", result["reasons"])

    def test_archived_arms_and_exposure_are_separate(self):
        result = trial.replay(self.data)
        self.assertEqual(result["wins"], [1, 3, 5])
        self.assertEqual(result["missing_exposure"], [6])
        self.assertEqual(result["reasons"], ["matched_cost", "unconfirmed_exposure"])
        self.assertEqual(result["confirmed_exposure"]["pairs"], 5)
        self.assertEqual(result["confirmed_explicit"]["pairs"], 2)
        self.assertEqual(result["confirmed_explicit"]["per_delivery_pct"], 1.15)
        self.assertEqual((result["A"]["tokens"], result["B"]["tokens"]), (593136, 577926))
        self.assertEqual((result["per_delivery_pct"], result["joint_pct"]), (-51.28, 0.81))
        self.assertEqual(result["B"]["tool_marker_cases"], [1, 3, 4, 5])
        six = self.data["pairs"][5]
        self.assertEqual(six["A"]["request_sha256"], six["B"]["request_sha256"])
        self.assertFalse(result["candidate"])
