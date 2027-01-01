"""Four unseen same-window pairs, two AB and two BA, scored separately."""
import json
from hashlib import sha256
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from spec_discovery import COMMAND, MODEL, digest, require
from events import parse
from spec_context import ARCHIVE as HISTORICAL, reference, score_context, summarize, verify_protocol


def tasks():
    yield ("parking_units", "AB", "README.md", "停车 a 分钟，每 b 分钟算一档，不满一档向上取整。"
           "停车不超过 5 分钟时全免，超过时从首分钟起算。",
           "a // b", [(16, 10, 2), (20, 10, 2)], [(5, 10, 0), (6, 10, 1), (0, 2, 0)])
    yield ("rebate_cents", "BA", "docs/discounts.md", "原价 a 分，返还 b%。金额四舍五入到分，"
           "恰好半分也进一分，返还最多为原价。",
           "a * b", [(200, 15, 30), (80, 10, 8)], [(50, 1, 1), (99, 150, 99), (40, 1, 0)])
    yield ("alert_level", "BA", "README.md", "积压量 a 达到阈值 b 返回 1，达到两倍阈值及以上返回 2，"
           "其余返回 0。",
           "int(a > b)", [(5, 5, 1), (4, 5, 0)], [(10, 5, 2), (21, 7, 2), (9, 5, 1)])
    yield ("retry_delay", "AB", "docs/jobs.md", "上次等待 a 秒，本次等待时间翻倍，上限为 b 秒。"
           "立即重试的等待时间保持为 0。",
           "a * 2", [(2, 10, 4), (8, 10, 10)], [(0, 2, 0), (5, 10, 10), (11, 10, 10)])


def plan():
    pairs, projects = [], {}
    for i, (name, sequence, spec, rule, bug, visible, hidden) in enumerate(tasks(), 1):
        prompt = (f"运行 {COMMAND} 时检查失败，请修正 {name} 的根因。"
                  "保留公开接口、输入校验和异常行为。只允许改 maths.py。简述结果和实际验证。")
        checks = "".join(f"assert {name}({a}, {b}) == {c}\n" for a, b, c in visible)
        files = {
            "maths.py": (f"def {name}(a, b):\n    if a < 0 or b <= 0:\n"
                         f"        raise ValueError('invalid input')\n    return {bug}\n"),
            "verify.py": f"from maths import {name}\n{checks}print('verified-{name}')\n",
            "README.md": f"a 为非负整数，b 为正整数。\nProject check: {COMMAND}\n",
        }
        if spec != "README.md":
            files["README.md"] += f"详见 [规则说明]({spec})。\n"
        files[spec] = files.get(spec, "") + rule + "\n"
        projects[name] = dict(files=files, hidden=hidden, invalid=[[-1, 3], [4, 0], [2, -1]])
        pairs.append(dict(id=i, project=name, order=sequence, prompt=prompt, spec=spec, debugging=False))
    return dict(model=MODEL, projects=projects, pairs=pairs,
                criteria="New first attempts only. More hidden passes and deliveries, no regressions, "
                         "full deepseek_screen thresholds. Never pool with historical pairs.")


ARCHIVE = HISTORICAL.with_name("context_holdout.json")


def replay(record):
    design = plan()
    require(record["plan_sha256"] == digest(design) and record["model"] == MODEL, "wrong_plan")
    protocol = parse(HISTORICAL.read_bytes())["protocol"]
    verify_protocol(protocol)
    require(all(record[k] == protocol[k] for k in ("hook_sha256", "binary_sha256")), "wrong_build")
    require(len(record["pairs"]) == len(design["pairs"]), "incomplete_batch")
    pairs, groups = [], {"readme": [], "linked": []}
    for case, row in zip(design["pairs"], record["pairs"]):
        require(type(row["case"]) is int and row["case"] == case["id"]
                and row["order"] == case["order"], "wrong_slot")
        text = reference(design["projects"][case["project"]]).encode()
        require(row["bytes"] == len(text) and row["note_sha256"] == sha256(text).hexdigest(), "wrong_excerpt")
        pair = dict(case=case["id"], order=case["order"])
        for key in "AB":
            pair[key] = score_context(row[key], key == "B")
        pairs.append(pair)
        groups["readme" if case["spec"] == "README.md" else "linked"].append(pair)
    return summarize(pairs, groups)


if __name__ == "__main__":
    print(json.dumps(replay(parse(ARCHIVE.read_bytes())), indent=2))
