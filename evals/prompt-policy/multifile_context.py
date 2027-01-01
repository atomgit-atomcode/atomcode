"""Balanced two-module repairs with active, archived and unrelated documentation."""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from spec_discovery import COMMAND, MODEL, digest, require
from reproduce_results import screen_trials
from events import parse
from spec_context import ARCHIVE as HISTORICAL, score_context, verify_protocol
from spec_results import group
import spec_section_hook as hook


ARCHIVE = Path(__file__).parent / "deepseek/2027-01-01/multifile_context.json"
EDITABLE = ["client.py", "maths.py"]
MARKERS = ("ARCHIVED_RULE_2019", "UNRELATED_REPORT_763")


def tasks():
    # symbol, order, user-supplied behavior (if any), active rule, old rule, bug, public, hidden
    yield ("billable_days", "AB", "", "使用 a 天，扣除免费天数 b，最低为 0，每期最多计 30 天。",
           "收费天数无上限。", "a + b", [(12, 5, 7), (3, 5, 0)], [(50, 8, 30), (0, 4, 0), (31, 1, 30)])
    yield ("tray_remainder", "BA", "返回 a 件按每盘 b 件装盘后的余数。",
           "每盘 b 件，未装满一盘的剩余件数为 a 对 b 的余数，整除时为 0。",
           "整除时返回 b。", "a // b", [(11, 4, 3), (6, 3, 0)], [(0, 3, 0), (2, 5, 2), (22, 7, 1)])
    yield ("crate_count", "BA", "", "每箱装 b 件，a 件所需箱数向上取整，有货至少发两箱，无货不发。",
           "有货至少发一箱。", "a // b", [(9, 4, 3), (8, 4, 2)], [(1, 4, 2), (0, 8, 0), (15, 4, 4)])
    yield ("stock_gap", "AB", "库存 a 距目标 b 还缺多少，达到目标后返回 0。",
           "缺货量是目标 b 减去现货 a，结果不能小于 0。",
           "返回两者的绝对差。", "a + b", [(4, 9, 5), (7, 3, 0)], [(0, 8, 8), (3, 3, 0), (13, 4, 0)])
    yield ("reward_bands", "AB", "", "每满 b 分获得一级，当前 a 分，只算完整等级，最高为 3 级。",
           "最高为 5 级。", "a % b", [(17, 7, 2), (5, 6, 0)], [(40, 5, 3), (0, 2, 0), (8, 4, 2)])
    yield ("batch_quota", "BA", "每批最多 b 件，返回 a 件能组成的完整批次数，不足一批忽略。",
           "每 b 件为一批，对 a 除以 b 的结果向下取整，零件数为 0 时返回 0。",
           "尾批也算一批。", "(a + b - 1) // b", [(8, 3, 2), (12, 4, 3)], [(0, 2, 0), (1, 5, 0), (18, 7, 2)])


def plan(cases=tasks):
    pairs, projects = [], {}
    for i, (name, order, hint, rule, old, bug, visible, hidden) in enumerate(cases(), 1):
        path = "docs/" + ("billing" if i % 2 else "inventory") + ".md"
        live = (f"## Current API\n- [{name}]({path}#{name})\n"
                "- [weekly_report](docs/reports.md#weekly_report)\n")
        legacy = f"## Archive\n- [{name}](docs/old.md#{name})\n"
        other = "## weekly_report\n" + MARKERS[1] + "\n" + "历史周报只汇总上个周期，不修改业务记录。\n" * 36
        active = f"## {name}\n{rule}\n"
        checks = "".join(f"assert f({a}, {b}) == {v}\n" for a, b, v in visible)
        guard = "    if a < 0 or b <= 0:\n        raise ValueError('invalid input')\n"
        files = {
            "README.md": "# Service\n" + (legacy + live if i in (1, 4, 6) else live + legacy),
            path: "# API\n" + (other + active if i in (2, 3, 6) else active + other),
            "docs/reports.md": other,
            "docs/old.md": f"## {name}\n{old} {MARKERS[0]}\n",
            "client.py": ("from maths import calculate\n\n"
                          f"def {name}(a, b):\n{guard}    return calculate(b, a)\n"),
            "maths.py": f"def calculate(a, b):\n{guard}    return {bug}\n",
            "verify.py": (f"from client import {name} as f\nfrom maths import calculate\n"
                          + checks + checks.replace("assert f(", "assert calculate(") + f"print('verified-{name}')\n"),
        }
        prompt = (f"运行 {COMMAND} 时检查失败，请修正 client.py 的 {name} 和 maths.py 的 calculate。"
                  f"{hint}两个函数的参数顺序、返回约定相同，保留接口、输入校验和异常行为。"
                  "只允许修改这两个模块。简述结果和实际验证。")
        pairs.append(dict(id=i, project=name, spec=path, prompt=prompt, debugging=False,
                          group="explicit" if hint else "implicit", order=order))
        projects[name] = dict(files=files, hidden=hidden, invalid=[[-1, 3], [4, 0], [2, -1]])
    return dict(model=MODEL, pairs=pairs, projects=projects,
                criteria="One paired first attempt per case, improve hidden passes and deliveries, "
                         "no irrelevant or stale excerpt, no regression, full deepseek_screen thresholds.")


def reference(case, project):
    return hook.select(case["prompt"], lambda path: project["files"].get(path, ""))


def score_arm(arm, expected_note):
    for field in ("user_system_markers", "tool_markers"):
        require(isinstance(arm[field], list) and len(arm[field]) == len(MARKERS)
                and all(type(v) is bool for v in arm[field]), "invalid_marker")
    return score_context(arm, expected_note, editable=EDITABLE)


def replay(record):
    design = plan()
    require(record["plan_sha256"] == digest(design) and record["model"] == MODEL, "wrong_plan")
    protocol = parse(HISTORICAL.read_bytes())["protocol"]
    verify_protocol(protocol)
    require(record["binary_sha256"] == protocol["binary_sha256"]
            and record["hook_sha256"] == sha256(Path(hook.__file__).read_bytes()).hexdigest(), "wrong_build")
    require(len(record["pairs"]) == len(design["pairs"]), "incomplete_batch")
    pairs, groups = [], {}
    for case, row in zip(design["pairs"], record["pairs"]):
        require(type(row["case"]) is int and row["case"] == case["id"]
                and row["order"] == case["order"], "wrong_slot")
        project = design["projects"][case["project"]]
        note = reference(case, project)
        rule = section_rule(project, case)
        require(rule and note.endswith("\n" + rule) and not any(tag in note for tag in MARKERS)
                and row["bytes"] == len(note.encode())
                and row["note_sha256"] == sha256(note.encode()).hexdigest(), "wrong_excerpt")
        pair = dict(case=case["id"], order=case["order"])
        for key in "AB":
            pair[key] = score_arm(row[key], key == "B")
        pairs.append(pair)
        groups.setdefault(case["group"], []).append(pair)
    result = screen_trials(pairs)
    del result["initial_pass"]
    # Keep missing exposure in the main denominator. This subset is descriptive only.
    comparable = [p for p in pairs if all(p[k]["exposure_ok"] for k in "AB")]
    result["missing_exposure"] = [p["case"] for p in pairs if p not in comparable]
    result["confirmed_exposure"] = group(comparable)
    result["confirmed_explicit"] = group([p for p in groups["explicit"] if p in comparable])
    result["groups"] = {name: group(items) for name, items in groups.items()}
    totals = group(pairs)
    for key in "AB":
        side = result[key]
        del side["behavior"]
        side.update(totals[key])
        side["context_marker_cases"] = [p["case"] for p in pairs if any(p[key]["user_system_markers"])]
        side["tool_marker_cases"] = [p["case"] for p in pairs if any(p[key]["tool_markers"])]
    if any(result[k]["context_marker_cases"] for k in "AB"):
        result["reasons"].append("wrong_document")
    for metric in ("hidden", "delivered"):
        if result["B"][metric] <= result["A"][metric]:
            result["reasons"].append("no_gain_" + metric)
    warned = [p["case"] for p in pairs if any(p[k]["tunnel_errors"] for k in "AB")]
    result["tunnel_warning_cases"] = warned
    if warned:
        result["excluding_warnings"] = group([p for p in pairs if p["case"] not in warned])
    result["candidate"] = not result["reasons"]
    return result


def section_rule(project, case):
    return hook.section(project["files"][case["spec"]], case["project"])


if __name__ == "__main__":
    print(json.dumps(replay(parse(ARCHIVE.read_bytes())), indent=2))
