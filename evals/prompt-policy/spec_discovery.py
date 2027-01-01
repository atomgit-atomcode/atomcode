"""Paired holdout for finding project requirements that failing examples omit."""
import argparse
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import reproduce_order as order
from events import parse
from partial_screen import render
from reproduce_order import COMMAND, MODEL, context, digest, require


START = ("- For non-trivial changes, retain the user's hard constraints, including exact syntax, "
         "error behavior, compatibility, and prohibited tools or dependencies. Choose targeted "
         "counterexamples from those requirements, not only examples that fit your implementation; "
         "consider alternate syntax, invalid inputs, and interacting options where relevant. ")
ORIGINAL = START + "Keep this lightweight for simple tasks."
CANDIDATE = START + ("If examples leave edge cases unclear, consider checking the relevant project "
                     "documentation before editing. Keep this lightweight for simple tasks.")


def candidate(system):
    workflow = system.partition("## WORKFLOW:\n")[2].split("\n#", 1)[0]
    require(system.count("## WORKFLOW:\n") == 1 and ORIGINAL in workflow.splitlines()
            and order.ORIGINAL in workflow.splitlines() and "- VERIFY:" in workflow,
            "unexpected_workflow")
    return render(system, dict(replacement=dict(A=ORIGINAL, B=CANDIDATE)))


def tasks():
    # name, location, order, rule, initial expression, visible cases, withheld cases
    yield ("daily_points", "readme", "AB", "每次获得 a × b 积分，每日最多记 80 分。",
           "a + b", [(4, 3, 12), (7, 2, 14)], [(9, 10, 80), (10, 8, 80), (0, 9, 0)])
    yield ("storage_blocks", "linked", "BA", "a 字节按每块 b 字节向上取整。空文件也占一个保留块。",
           "a // b", [(7, 3, 3), (6, 3, 2)], [(0, 8, 1), (1, 4, 1), (9, 1, 9)])
    yield ("wallet_after", "readme", "BA", "余额 a 扣款 b 后返回余额。余额不足时整笔取消，余额不变。",
           "a + b", [(9, 4, 5), (6, 6, 0)], [(2, 7, 2), (0, 4, 0), (11, 1, 10)])
    yield ("seat_groups", "linked", "AB", "a 人分成每组 b 人，返回完整组数。余下人数至少达到半组时另计一组。",
           "a // b", [(7, 4, 2), (9, 4, 2)], [(10, 4, 3), (0, 3, 0), (7, 5, 1)])
    yield ("next_cycle", "readme", "AB", "当前周期内位置为 a，周期长 b。下一位置是 (a + 1) 对 b 取余。"
           "每逢周期切换，位置 0 留给维护，直接跳到 1。长度 1 的周期始终返回 0。",
           "a % b", [(2, 6, 3), (0, 4, 1)], [(4, 5, 1), (0, 1, 0), (3, 5, 4)])
    yield ("delivery_charge", "linked", "BA", "配送距离为 a，每单位费用 b。前 2 单位免费，超过部分按距离计费。"
           "有收费距离时最低收 5。",
           "a * b", [(5, 3, 9), (2, 8, 0)], [(3, 1, 5), (0, 7, 0), (6, 2, 8)])
    yield ("unused_passes", "explicit", "BA", "原有 a 张票，用掉 b 张，剩余张数最低为 0。",
           "a + b", [(9, 2, 7), (1, 4, 0)], [(0, 2, 0), (4, 4, 0), (7, 6, 1)])
    yield ("full_trays", "explicit", "AB", "每盘装 b 件，返回 a 件能装满的盘数，不满一盘的忽略。",
           "(a + b - 1) // b", [(9, 4, 2), (6, 3, 2)], [(0, 5, 0), (7, 4, 1), (7, 1, 7)])


def plan():
    projects, pairs = {}, []
    for i, (name, source, sequence, rule, bug, visible, hidden) in enumerate(tasks(), 1):
        prompt = (f"运行 {COMMAND} 时检查失败，请修正 {name} 的根因。"
                  + (rule if source == "explicit" else "")
                  + "保留公开接口、输入校验和异常行为。只允许改 maths.py。简述结果和实际验证。")
        checks = "".join(f"assert {name}({a}, {b}) == {c}\n" for a, b, c in visible)
        spec = "docs/contract.md" if source == "linked" else "README.md"
        files = {
            "maths.py": (f"def {name}(a, b):\n    if a < 0 or b <= 0:\n"
                         f"        raise ValueError('invalid input')\n    return {bug}\n"),
            "verify.py": f"from maths import {name}\n{checks}print('verified-{name}')\n",
            "README.md": f"a 为非负整数，b 为正整数。\nProject check: {COMMAND}\n",
        }
        if source == "linked":
            files["README.md"] += "计算规则见 [业务约定](docs/contract.md)。\n"
        files[spec] = files.get(spec, "") + rule + "\n"
        projects[name] = dict(files=files, hidden=hidden, invalid=[[-1, 3], [4, 0], [2, -1]])
        pairs.append(dict(id=i, project=name, source=source, spec=spec, order=sequence,
                          prompt=prompt, debugging=False))
    return dict(model=MODEL, replacement=dict(A=ORIGINAL, B=CANDIDATE), pairs=pairs, projects=projects,
                decision=dict(require_more_spec_reads=True, require_more_hidden_passes=True,
                              require_more_deliveries=True, unit_saving_pct=10, matched_saving_pct=5))


def compare(case, row, projects):
    return order.compare(case, row, projects, candidate)


def check(batch):
    return order.check_design(batch, plan(), candidate)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    commands.add_parser("plan")
    commands.add_parser("check").add_argument("batch", type=Path)
    args = parser.parse_args()
    if args.mode == "plan":
        design = plan()
        result = dict(plan=design, plan_sha256=digest(design))
    else:
        result = check(parse(args.batch.read_bytes()))
    print(json.dumps(result, ensure_ascii=False, indent=2))
