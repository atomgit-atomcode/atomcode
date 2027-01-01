"""Paired first attempts testing full-section attribution and conservative deduplication."""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import multifile_context as base
import selective_hook as hook
from deepseek_screen import tokens
from events import parse
from reproduce_results import screen_trials
from spec_discovery import digest, require
from spec_results import group


ARCHIVE = base.ARCHIVE.with_name("selective_context.json")


def tasks():
    yield ("credit_units", "AB", "", "每满 b 元积一分，a 元最多积 7 分。",
           "积分不封顶。", "a % b", [(19, 5, 3), (10, 5, 2)], [(90, 8, 7), (0, 2, 0), (34, 5, 6)])
    yield ("parcel_slots", "BA", "每格放 b 件，a 件需要的格数向上取整。",
           "每格放 b 件，a 件需要的格数向上取整，超过 5 格时另预留一格。",
           "无需预留。", "a // b", [(9, 4, 3), (7, 3, 3)], [(20, 4, 5), (0, 2, 0), (21, 4, 7)])
    yield ("ticket_left", "AB", "共a张票，售出b张后返回剩余票数，最低为0。",
           "共 a 张票，售出 b 张后返回剩余票数，最低为 0。",
           "超卖时返回负数。", "a + b", [(10, 4, 6), (2, 7, 0)], [(0, 2, 0), (3, 3, 0), (25, 1, 24)])
    yield ("sample_tail", "BA", "每组b个样本，返回a个样本分组后的余数。",
           "每组 b 个样本，返回 a 个样本分组后的余数。",
           "正好分完则返回组容量。", "a // b", [(17, 5, 2), (8, 4, 0)], [(0, 4, 0), (2, 8, 2), (24, 7, 3)])
    yield ("rental_hours", "AB", "租用 a 小时，扣除 b 小时赠时，最低为 0。",
           "租用 a 小时，扣除 b 小时赠时，最低为 0，每日最多计 12 小时。",
           "每日最多计 24 小时。", "a + b", [(10, 6, 4), (1, 3, 0)], [(18, 2, 12), (0, 4, 0), (13, 1, 12)])
    yield ("dispatch_runs", "BA", "", "每车可运 b 件，a 件所需车次数向上取整，有货最少派 3 车，空单不派车。",
           "有货最少派 2 车。", "a // b", [(15, 4, 4), (12, 4, 3)], [(3, 7, 3), (0, 5, 0), (8, 4, 3)])


def plan():
    design = base.plan(tasks)
    for case, group in zip(design["pairs"], ("missing", "partial", "full", "full", "partial", "missing")):
        case["group"] = group
    design["criteria"] = ("A = sourced section, B = omit fully covered sentence or label complete section. "
                          "All B deliveries, all planned decisions confirmed, no unrelated automatic context, "
                          "fewer repeated reads, no new tool markers, full deepseek_screen thresholds.")
    return design


def reference(case, project, key):
    return hook.select(case["prompt"], lambda path: project["files"].get(path, ""), key)


def score_arm(case, project, key, arm):
    decision, note = reference(case, project, key)
    expected_skip = key == "B" and case["group"] == "full"
    require(decision == ("covered" if expected_skip else "append"), "wrong_selection")
    rule = base.section_rule(project, case)
    require(rule and (not note if expected_skip else note.endswith("\n" + rule))
            and not any(marker in note for marker in base.MARKERS)
            and arm["note_sha256"] == sha256(note.encode()).hexdigest()
            and arm["note_bytes"] == len(note.encode()), "wrong_excerpt")
    scored = base.score_arm(arm, bool(note))
    # A missing hook and a deliberate omission both produce zero hits. Only the
    # latter has a matching decision receipt and a matching preflight request.
    scored["exposure_ok"] = (scored["exposure_ok"] and arm["decisions"] == [decision]
                             and arm["request_sha256"] == arm["expected_request_sha256"])
    scored["expected_skip"] = expected_skip
    return scored


def breakdown(pairs):
    stats = group(pairs)
    for key in "AB":
        arms = [p[key] for p in pairs]
        # Leave the subtotal unknown if any attempt lacks metering.
        stats[key]["tokens"] = (sum(tokens(a) for a in arms)
                                if all(a["usage"] is not None for a in arms) else None)
        stats[key]["rereads"] = sum(a["rule_round"] is not None for a in arms)
    return stats


def replay(record):
    design = plan()
    require(record["model"] == design["model"] and record["plan_sha256"] == digest(design), "wrong_plan")
    previous = parse(base.ARCHIVE.read_bytes())
    require(record["binary_sha256"] == previous["binary_sha256"]
            and record["source_sha256"] == previous["hook_sha256"]
            == sha256(Path(hook.source.__file__).read_bytes()).hexdigest()
            and record["hook_sha256"] == sha256(Path(hook.__file__).read_bytes()).hexdigest(), "wrong_build")
    require(len(record["pairs"]) == len(design["pairs"]), "incomplete_batch")
    pairs, groups = [], {}
    reserved = {p[key]["record_sha256"] for p in previous["pairs"] for key in "AB"}
    for case, row in zip(design["pairs"], record["pairs"]):
        require(type(row["case"]) is int and row["case"] == case["id"]
                and row["order"] == case["order"], "wrong_slot")
        project = design["projects"][case["project"]]
        pair = dict(case=case["id"], order=case["order"])
        for key in "AB":
            pair[key] = score_arm(case, project, key, row[key])
        groups.setdefault(case["group"], []).append(pair)
        pairs.append(pair)

    result = screen_trials(pairs, reserved)
    del result["initial_pass"]
    result["groups"] = {name: breakdown(rows) for name, rows in groups.items()}
    result["label_only"] = breakdown(groups["missing"] + groups["partial"])
    warnings = [p["case"] for p in pairs if any(p[k]["tunnel_errors"] for k in "AB")]
    result["tunnel_warning_cases"] = warnings
    if warnings:
        result["excluding_warnings"] = breakdown([p for p in pairs if p["case"] not in warnings])
    result["unconfirmed_cases"] = [p["case"] for p in pairs if not all(p[k]["exposure_ok"] for k in "AB")]
    totals = group(pairs)
    for key in "AB":
        side = result[key]
        del side["behavior"]
        side.update(totals[key])
        side["skips"] = [p["case"] for p in pairs if p[key]["expected_skip"] and p[key]["exposure_ok"]]
        side["confirmed_bytes"] = sum(p[key]["note_bytes"] for p in pairs if p[key]["exposure_ok"])
        side["rereads"] = [p["case"] for p in pairs if p[key]["rule_round"] is not None]
        side["context_marker_cases"] = [p["case"] for p in pairs if any(p[key]["user_system_markers"])]
        side["tool_marker_cases"] = [p["case"] for p in pairs if any(p[key]["tool_markers"])]
    reasons = result["reasons"]
    if result["B"]["delivered"] < len(pairs):
        reasons.append("incomplete_delivery")
    if len(result["B"]["rereads"]) >= len(result["A"]["rereads"]):
        reasons.append("no_read_reduction")
    if any(result[k]["context_marker_cases"] for k in "AB"):
        reasons.append("wrong_document")
    if any(b and not a for pair in pairs for a, b in zip(pair["A"]["tool_markers"], pair["B"]["tool_markers"])):
        reasons.append("new_tool_marker")
    result["candidate"] = not reasons
    return result


if __name__ == "__main__":
    print(json.dumps(replay(parse(ARCHIVE.read_bytes())), indent=2))
