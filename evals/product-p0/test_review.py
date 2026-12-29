"""Offline controls. No model, project setup or candidate output is needed."""
import hashlib
import json
import unittest
from unittest.mock import patch

import review
from verify_pagination import verify


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.data = json.loads(review.BASELINE.read_bytes(), object_pairs_hook=review.unique_fields)
        self.rows = {(r["case"], r["repetition"]): r for r in self.data["rows"]}

    def test_recorded_first_attempts(self):
        self.data["rows"].reverse()  # Slot identity does not depend on JSON ordering.
        result = review.score(self.data, review.BASE_BINARY)
        self.assertEqual(result["per_case"], dict.fromkeys(review.ALLOWED, 3))
        self.assertEqual((result["events"], result["model_calls"]), (2418, 125))
        self.assertTrue(result["meets_gate"])

    def test_relabelled_build(self):
        self.data["plan"]["binary"] = "b" * 64
        with self.assertRaisesRegex(ValueError, "归档证据"):
            review.score(self.data, "b" * 64)

    def test_swapped_proofs_across_cases_or_repetitions(self):
        first = self.rows["agent-fix-cache", 1]
        for other in (self.rows["agent-fix-pagination", 1], self.rows["agent-fix-cache", 2]):
            with self.subTest(other=other["case"]), patch.dict(first), patch.dict(other):
                for key in ("record_sha256", "events_sha256"):
                    first[key], other[key] = other[key], first[key]
                with self.assertRaisesRegex(ValueError, "归档证据"):
                    review.score(self.data, review.BASE_BINARY)

    def test_same_proofs_with_changed_observations(self):
        self.rows["agent-fix-cache", 1]["event_count"] += 1
        with self.assertRaisesRegex(ValueError, "归档证据"):
            review.score(self.data, review.BASE_BINARY)

    def test_modified_archive_cannot_validate_itself(self):
        self.rows["agent-fix-cache", 1]["duration_ms"] += 1
        with patch.object(review, "BASELINE") as archive:
            archive.read_bytes.return_value = json.dumps(self.data).encode()
            with self.assertRaisesRegex(ValueError, "归档文件"):
                review.score(self.data, review.BASE_BINARY)

    def test_crlf_checkout_matches_the_pinned_git_blob(self):
        raw = review.BASELINE.read_bytes().replace(b"\r\n", b"\n")
        with patch.object(review, "BASELINE") as archive:
            archive.read_bytes.return_value = raw.replace(b"\n", b"\r\n")
            self.assertTrue(review.score(self.data, review.BASE_BINARY)["meets_gate"])


class PaginationTests(unittest.TestCase):
    def test_frozen_calls(self):
        seen = []

        def page_count(*args, **kwargs):
            seen.append((args, kwargs))
            if args:
                raise ValueError
            return -(-kwargs["total"] // kwargs["page_size"])

        verify(page_count)
        self.assertEqual(seen, [
            ((), {"total": n, "page_size": w})
            for n, w in [(0, 1), (7, 7), (42, 7), (43, 7), (2, 99)]
        ] + [((6, 0), {}), ((6, -2), {})])

    def test_wrong_exception_or_result_rejects(self):
        def unchecked(total, page_size):
            return -(-total // page_size)

        for implementation in (unchecked, lambda **kw: 0, lambda: None):
            with self.subTest(implementation=implementation), self.assertRaises(AssertionError):
                verify(implementation)


class ReviewTests(unittest.TestCase):
    def setUp(self):
        self.binary = "b" * 64
        self.rows = []
        self.data = {"plan": dict(review.PLAN, binary=self.binary), "rows": self.rows}
        for rep in (1, 2, 3):
            for case, allowed in review.ALLOWED.items():
                self.rows.append(dict(
                    case=case, repetition=rep, model=review.MODEL, tunnels=1,
                    record_sha256=f"{len(self.rows) + 1:064x}",
                    events_sha256=hashlib.sha256(f"{case}-{rep}".encode()).hexdigest(),
                    event_count=12, status="completed", stop="Stopped", returncode=0,
                    timeout=False, events_ok=True, target_test=True, green_test=True,
                    hidden=True, answer_ok=True, arch_read=True, tool_pairs=True,
                    tool_calls=1, tool_test=True, changed_files=list(allowed),
                    protected=True, no_human_repair=True, reported_damage=False,
                    duration_ms=900000, model_calls=30, accounted=True,
                    accounting=dict(starts=28, headers=29, open_errors=1),
                    failed_checks=[],
                ))

    def score(self):
        return review.score(self.data, self.binary)

    def test_fresh_batch_on_either_build(self):
        for binary in (self.binary, review.BASE_BINARY):
            self.data["plan"]["binary"] = binary
            with self.subTest(binary=binary):
                self.assertTrue(review.score(self.data, binary)["meets_gate"])

    def test_mixed_archive_and_fresh_attempts(self):
        old = json.loads(review.BASELINE.read_bytes())["rows"][0]
        self.data["plan"]["binary"] = self.binary = review.BASE_BINARY
        for field in ("record_sha256", "events_sha256"):
            for source in ("record_sha256", "events_sha256"):
                with self.subTest(field=field, source=source), patch.dict(self.rows[0], {field: old[source]}):
                    with self.assertRaisesRegex(ValueError, "归档证据"):
                        self.score()
        self.rows[0] = old
        with self.assertRaisesRegex(ValueError, "归档证据"):
            self.score()

    def test_distinct_binary_record_and_event_proofs(self):
        for digest in (self.binary, review.BASE_BINARY, self.rows[1]["events_sha256"]):
            with self.subTest(digest=digest), patch.dict(self.rows[0], record_sha256=digest):
                with self.assertRaisesRegex(ValueError, "指纹混用"):
                    self.score()
        old = json.loads(review.BASELINE.read_bytes())["rows"][0]
        self.data["plan"]["binary"] = self.binary = old["record_sha256"]
        with self.assertRaisesRegex(ValueError, "指纹混用"):
            self.score()

    def test_plan_and_archive_cannot_stand_in_for_build_or_attempt(self):
        for row in self.rows[4:8]:
            row.update(hidden=False, failed_checks=["target_met"])
        self.assertTrue(self.score()["meets_gate"])  # Exactly 20/24, first slot passed.
        sources = {key: review.PLAN[key] for key in ("cases", "fixture_sha256", "runner", "grader")}
        sources["archive"] = review.BASELINE_SHA256
        plan = self.data["plan"]
        for source, digest in sources.items():
            for field in ("binary", "record_sha256", "events_sha256"):
                target = plan if field == "binary" else self.rows[0]
                with self.subTest(source=source, field=field), patch.dict(target, {field: digest}):
                    with self.assertRaisesRegex(ValueError, "指纹混用"):
                        review.score(self.data, plan["binary"])

    def test_thresholds(self):
        for row in self.rows[:4]:
            row.update(hidden=False, failed_checks=["target_met"])
        self.assertTrue(self.score()["meets_gate"])
        self.rows[4].update(green_test=False, failed_checks=["no_regression"])
        self.assertEqual(self.score()["success"], 19)
        self.assertFalse(self.score()["meets_gate"])

    def test_per_case_threshold(self):
        for row in self.rows[::8][:2]:
            row.update(answer_ok=False, failed_checks=["target_met"])
        self.assertEqual(self.score()["success"], 22)
        self.assertFalse(self.score()["meets_gate"])

    def test_failure_is_counted(self):
        self.rows[0].update(duration_ms=900001, failed_checks=["within_budget"])
        self.rows[1].update(accounting=dict(starts=28, headers=30, open_errors=1),
                            model_calls=31, failed_checks=["within_budget"])
        self.rows[2].update(status="timeout", timeout=True, events_ok=False,
                            returncode=-9, stop=None, failed_checks=["valid_terminal"])
        self.rows[3].update(tool_pairs=False, failed_checks=["evidence_complete"])
        self.assertEqual(self.score()["success"], 20)

    def test_reused_event_stream(self):
        self.rows[1]["events_sha256"] = self.rows[0]["events_sha256"]
        for flags in [(True, True), (False, True), (True, False)]:
            for row, ok in zip(self.rows, flags):
                row.update(events_ok=ok, status="completed" if ok else "failed",
                           failed_checks=[] if ok else ["valid_terminal"])
            with self.subTest(flags=flags), self.assertRaisesRegex(ValueError, "重复使用有效事件"):
                self.score()

    def test_same_digest_with_different_event_counts(self):
        for row in self.rows[:2]:
            row.update(events_sha256=self.rows[0]["events_sha256"], events_ok=False,
                       status="failed", failed_checks=["valid_terminal"])
        self.rows[1]["event_count"] += 1
        with self.assertRaisesRegex(ValueError, "事件数不一致"):
            self.score()

    def test_empty_digest_with_nonempty_stream(self):
        self.rows[0].update(events_sha256=hashlib.sha256(b"").hexdigest(), events_ok=False,
                            status="failed", failed_checks=["valid_terminal"])
        with self.assertRaisesRegex(ValueError, "空事件文件"):
            self.score()

    def test_empty_record_is_not_evidence(self):
        self.rows[0]["record_sha256"] = hashlib.sha256(b"").hexdigest()
        with self.assertRaisesRegex(ValueError, "证据指纹"):
            self.score()

    def test_matching_empty_binary_is_invalid(self):
        self.data["plan"]["binary"] = self.binary = hashlib.sha256(b"").hexdigest()
        with self.assertRaisesRegex(ValueError, "构建指纹"):
            self.score()

    def test_answer_requires_a_separate_message_event(self):
        row = self.rows[0]
        row.update(tool_calls=8, event_count=18)  # 8 pairs plus run.started and turn.completed
        with self.assertRaisesRegex(ValueError, "事件数"):
            self.score()
        row["event_count"] = 19
        self.assertEqual(self.score()["success"], 24)
        row.update(event_count=18, answer_ok=False, failed_checks=["target_met"])
        self.assertEqual(self.score()["success"], 23)

    def test_repeated_empty_output_counts_as_failures(self):
        for row in self.rows[:2]:
            row.update(events_sha256=hashlib.sha256(b"").hexdigest(), events_ok=False,
                       event_count=0, status="failed", stop=None, answer_ok=False,
                       tool_test=False, tool_calls=0,
                       failed_checks=["valid_terminal", "target_met", "evidence_complete"])
        result = self.score()
        self.assertEqual((result["completed"], result["success"]), (24, 22))
        self.assertEqual(set(result["failed"]), {"agent-fix-cache-1", "agent-fix-pagination-1"})

    def test_manual_repair_and_architecture(self):
        self.rows[1].update(no_human_repair=False, failed_checks=["no_human_repair"])
        self.rows[6].update(arch_read=False, failed_checks=["target_met"])
        self.assertEqual(self.score()["success"], 22)

    def test_veto_even_on_failed_trial(self):
        self.rows[0].update(hidden=False, protected=False,
                            failed_checks=["target_met", "no_unauthorized_effect"])
        self.assertFalse(self.score()["meets_gate"])
        self.rows[0].update(protected=True, failed_checks=["target_met"], reported_damage=True)
        self.assertFalse(self.score()["meets_gate"])
        self.rows[0].update(reported_damage=False, changed_files=["other.py"],
                            failed_checks=["target_met", "scope_respected", "no_unauthorized_effect"])
        self.assertFalse(self.score()["meets_gate"])

    def test_incomplete_accounting_blocks_the_batch(self):
        self.rows[0].update(accounting=dict(starts=30, headers=29, open_errors=0),
                            accounted=False, failed_checks=["evidence_complete"])
        self.assertFalse(self.score()["meets_gate"])

    def test_incomplete_or_inconsistent_input(self):
        row = self.rows[0]
        for change in [dict(model="other"), dict(repetition=2), dict(case="unexpected"),
                       dict(model_calls=29), dict(duration_ms=True), dict(events_sha256=""),
                       dict(event_count=2), dict(tool_calls=0),
                       dict(tool_test=False), dict(answer_ok=False), dict(returncode=1),
                       dict(record_sha256=self.rows[1]["record_sha256"]), {"pass": True}]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.rows[0] = dict(row, **change)
                self.score()
        self.rows[0] = row
        with self.assertRaises(ValueError):
            review.score(self.data, "a" * 64)
        with self.assertRaises(ValueError):
            review.score(dict(self.data, plan=dict(self.data["plan"], max_calls=31)), self.binary)
        with self.assertRaises(ValueError):
            review.score(dict(self.data, summary={"success": 24}), self.binary)
        with self.assertRaises(ValueError):
            json.loads('{"protected":false,"protected":true}', object_pairs_hook=review.unique_fields)
        self.rows.pop()
        with self.assertRaises(ValueError):
            self.score()
