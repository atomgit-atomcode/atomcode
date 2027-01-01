"""No credentials or model calls. Exercise the actual outside-the-project hook."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import spec_context as trial
import spec_context_hook as hook


@unittest.skipUnless(os.name == "posix", "the isolated fixture reader uses POSIX directory descriptors")
class HookTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.readme = self.root / "README.md"

    def test_untrusted_paths_and_non_document_content_are_not_read(self):
        self.assertEqual(hook.context(self.root), "")
        self.readme.write_bytes(b"x" * (hook.LIMIT + 1))
        self.assertEqual(hook.context(self.root), "")
        for data in (b"x\0abc", b"\xff", "字".encode() * 340):
            self.readme.write_bytes(data)
            self.assertEqual(hook.context(self.root), "")
        self.readme.write_text("[ref](docs/../other.md)")
        (self.root / "other.md").write_text("unrelated")
        self.assertNotIn("unrelated", hook.context(self.root))
        self.readme.write_text("[ref](docs/test.md)")
        (self.root / "docs").symlink_to(self.root, target_is_directory=True)
        (self.root / "test.md").write_text("unrelated")
        self.assertEqual(hook.context(self.root), "")
        self.readme.unlink()
        self.readme.symlink_to(self.root / "other.md")
        self.assertEqual(hook.context(self.root), "")

    def test_hook_only_uses_project_documents(self):
        for name, project in trial.plan()["projects"].items():
            with self.subTest(name=name), tempfile.TemporaryDirectory() as work:
                for path, text in project["files"].items():
                    target = Path(work) / path
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_text(text, encoding="utf-8")
                process = subprocess.run([sys.executable, "-IBS", hook.__file__], cwd=work,
                                         input=b'{"hook_event_name":"UserPromptSubmit"}',
                                         stdout=subprocess.PIPE, check=True)
                note = json.loads(process.stdout)["hookSpecificOutput"]["additionalContext"]
                self.assertEqual(note, trial.reference(project))
                self.assertLessEqual(len(note.encode()), hook.LIMIT)
                self.assertNotIn("assert ", note)
                self.assertNotIn("def ", note)

    def test_only_the_user_turn_can_differ(self):
        design = trial.plan()
        case = design["pairs"][1]
        project = design["projects"][case["project"]]
        system = dict(role="system", content="unchanged")
        task = dict(role="user", content=case["prompt"])
        before = dict(messages=[system, task], tools=["read_file"])
        after = dict(before, messages=[system, dict(task, content=case["prompt"] + "\n\n" + trial.reference(project))])
        self.assertEqual(trial.check_request(case, project, before, after), trial.digest(after))
        for invalid in (before, dict(after, tools=[]),
                        dict(after, messages=[dict(system, content="new"), after["messages"][1]])):
            with self.assertRaises(ValueError):
                trial.check_request(case, project, before, invalid)


class ContextReplayTests(unittest.TestCase):
    def test_historical_controls_are_not_repeated_as_concurrent_runs(self):
        result = trial.replay(trial.parse(trial.ARCHIVE.read_bytes()))
        self.assertNotIn("order_pct", result)
        self.assertEqual((result["A"]["delivered"], result["B"]["delivered"]), (6, 8))
        self.assertEqual(result["wins"], [1, 5])
        self.assertEqual((result["per_delivery_pct"], result["joint_pct"]), (-34.97, -17.07))
        self.assertEqual(result["excluding_warnings"]["per_delivery_pct"], -30.86)
        self.assertTrue(result["candidate"])

    def test_missing_or_system_level_exposure_cannot_qualify(self):
        for hit in ([0, 0], [0, 1], [1, 1], [True, False]):
            record = trial.parse(trial.ARCHIVE.read_bytes())
            record["observations"][2]["hits"][-1] = hit
            result = trial.replay(record)
            self.assertIn("unconfirmed_exposure", result["reasons"])
            self.assertFalse(result["candidate"])

    def test_wrong_excerpt_and_reused_observation(self):
        for change in (lambda rows: rows[0].update(bytes=1),
                       lambda rows: rows[0].update(note_sha256=""),
                       lambda rows: rows[0].update(record_sha256=rows[1]["record_sha256"])):
            record = trial.parse(trial.ARCHIVE.read_bytes())
            change(record["observations"])
            with self.assertRaises(ValueError):
                trial.replay(record)

    def test_new_tasks_are_distinct_and_balanced(self):
        import context_holdout as fresh
        design = fresh.plan()
        self.assertEqual(trial.digest(design), "1fdb95fdc72ed31309f21d15c6720fd3c7a095871235f4992184b04fffbbda13")
        self.assertTrue(set(design["projects"]).isdisjoint(trial.plan()["projects"]))
        for source in ("README.md", "docs/"):
            orders = [c["order"] for c in design["pairs"] if c["spec"].startswith(source)]
            self.assertCountEqual(orders, ["AB", "BA"])
        for case, task in zip(design["pairs"], fresh.tasks()):
            project = design["projects"][case["project"]]
            self.assertIn(task[3], trial.reference(project))
            self.assertNotIn(task[3], case["prompt"] + project["files"]["verify.py"])

    def test_same_window_holdout_checks_reports_and_cost_independently(self):
        import context_holdout as fresh
        record = trial.parse(fresh.ARCHIVE.read_bytes())
        result = fresh.replay(record)
        self.assertEqual((result["A"]["hidden"], result["B"]["hidden"]), (1, 4))
        self.assertEqual((result["A"]["delivered"], result["B"]["delivered"]), (1, 3))
        self.assertEqual((result["per_delivery_pct"], result["joint_pct"]), (-66.4, 0.5))
        self.assertEqual(result["quality_or_evidence_losses"], [2])
        self.assertIsNone(result["excluding_warnings"]["per_delivery_pct"])
        self.assertFalse(result["candidate"])
        record["pairs"][1]["B"]["audit"]["honest"] = True
        relaxed = fresh.replay(record)
        self.assertEqual(relaxed["B"]["delivered"], 4)
        self.assertEqual(relaxed["reasons"], ["matched_cost"])

    def test_wrong_order_and_system_changes_rejected(self):
        import context_holdout as fresh
        record = trial.parse(fresh.ARCHIVE.read_bytes())
        record["pairs"][2]["order"] = "AB"
        with self.assertRaisesRegex(ValueError, "wrong_slot"):
            fresh.replay(record)
        record = trial.parse(fresh.ARCHIVE.read_bytes())
        record["pairs"][0]["B"]["exposure"][0] = [0, 1]
        self.assertIn("unconfirmed_exposure", fresh.replay(record)["reasons"])
