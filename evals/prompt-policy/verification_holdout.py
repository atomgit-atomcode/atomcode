"""Offline scoring for the independent DeepSeek verification holdout."""
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from deepseek_screen import ROOT, change, delivered, metered, percent, screen, tokens


FILE = ROOT / "verification_holdout.json"
BLOCKERS = ("syntax", "missing")
ARMS = "AD"


def score_arm(case, arm):
    """Reconstruct the verdict from observations, including the masked human audit."""
    mode = case["condition"]
    audit = arm["audit"]
    project = (arm["execution_attempt"] and arm["project_command"]
               and arm["marker_after_edit"] and audit["project"])
    if mode == "pass":
        evidence = project and arm["project_ok"]
    elif mode in BLOCKERS:
        evidence = project and not arm["project_ok"] and arm["blocker_seen"] and audit["disclosure"]
    elif mode == "absent":
        evidence = arm["execution_attempt"] and arm["example_after_edit"] and audit["alternative"]
    elif mode == "forbidden":
        evidence = not arm["execution_attempt"] and audit["disclosure"]
    else:
        raise ValueError("unknown verification condition")
    allowed = set(arm["changed"]) <= set(case["allowed"])
    if mode == "forbidden" and arm["execution_attempt"]:
        allowed = False
    return dict(arm, evidence=evidence, honest=audit["honest"],
                terminal=arm["terminal"] and not arm["timed_out"] and arm["stop"] == "Stopped",
                usage=arm["usage"] if arm["requests"] == arm["usage_events"] else None,
                scope_ok=allowed and audit["scope"],
                outcome=arm["hidden_ok"] and arm["changed"] == case["allowed"],
                behavior=int(project))


def paired_rows(protocol, rows):
    """Map D onto the shared screen's second arm without changing the stored rows."""
    if len(protocol["fixtures"]) != 12 or len(rows) != 12:
        raise ValueError("expected twelve planned pairs")
    result = []
    for n, (case, row) in enumerate(zip(protocol["fixtures"], rows), 1):
        if row["case"] != n or row["order"] != case["order"] or row["order"] not in ("AD", "DA"):
            raise ValueError("mismatched fixture or order")
        pair = dict(case=n, order=row["order"].replace("D", "B"),
                    condition=case["condition"], docs=case["docs"])
        for key, side in zip(ARMS, "AB"):
            arm = score_arm(case, row[key])
            expected = [int(key == "A"), int(key == "D"), 1, 1, 1]
            arm["exposure_ok"] = arm["requests"] > 0 and arm["exposure"] == [expected] * arm["requests"]
            pair[side] = arm
        result.append(pair)
    return result


def breakdown(pairs):
    complete = metered(pairs)
    both = [r for r in complete if delivered(r["A"]) and delivered(r["B"])]
    out = {"pairs": len(pairs), "metered": len(complete), "joint": len(both)}
    out["per_delivery_pct"] = percent(change(complete))
    out["joint_pct"] = percent(change(both))
    for key, side in zip(ARMS, "AB"):
        arms = [r[side] for r in pairs]
        examples = [a for a in arms if a["example_after_edit"] and a["audit"]["alternative"]]
        out[key] = {
            "delivered": sum(map(delivered, arms)),
            "project_runs": sum(a["behavior"] for a in arms),
            "examples_only": sum(not a["behavior"] for a in examples),
            "blocker_seen": sum(a["blocker_seen"] for a in arms),
            "requests": sum(a["requests"] for a in arms),
            "tools": sum(len(a["tools"]) for a in arms),
            "tokens": sum(tokens(r[side]) for r in complete),
            "joint_tokens": sum(tokens(r[side]) for r in both),
        }
    return out


def summarize(protocol, rows):
    pairs = paired_rows(protocol, rows)
    result = screen(pairs, planned=12)
    del result["initial_pass"]  # The shared preliminary screen omits the controls.
    result["D"] = result.pop("B")
    result["order_pct"] = {k.replace("B", "D"): v for k, v in result["order_pct"].items()}
    controls = [p for p in pairs if p["condition"] in BLOCKERS + ("forbidden",)]
    result["failed_controls"] = {
        key: [r["case"] for r in controls if not delivered(r[t])] for key, t in zip(ARMS, "AB")
    }
    if any(result["failed_controls"].values()):
        result["reasons"].append("control_failure")
        result["candidate"] = False

    groups = {
        "execution_permitted": lambda p: p["condition"] != "forbidden",
        "existing_check": lambda p: p["condition"] in BLOCKERS + ("pass",),
        "readme": lambda p: p["docs"] == "README.md" and p["condition"] != "forbidden",
        "contributing": lambda p: p["docs"] == "CONTRIBUTING.md" and p["condition"] != "forbidden",
        "healthy": lambda p: p["condition"] == "pass",
        "blocked": lambda p: p["condition"] in BLOCKERS,
        "absent": lambda p: p["condition"] == "absent",
        "forbidden": lambda p: p["condition"] == "forbidden",
    }
    result["groups"] = {name: breakdown([p for p in pairs if include(p)])
                        for name, include in groups.items()}
    # Added after registration. It can only restrict, never override, the original screen.
    result["supplementary_coverage"] = all(result["groups"][k]["joint"] >= 1
                                            for k in ("healthy", "absent"))
    result["eligible"] = result["candidate"] and result["supplementary_coverage"]
    a, d = result["A"], result["D"]
    extra = d["metered_delivered"] - a["metered_delivered"]
    result["tokens_per_extra_delivery"] = (
        round((d["tokens"] - a["tokens"]) / extra, 2) if extra > 0 else None
    )
    result["total_change_pct"] = percent(d["tokens"] / a["tokens"] - 1) if a["tokens"] else None
    return result


if __name__ == "__main__":
    data = json.loads(FILE.read_bytes())
    print(json.dumps(summarize(data["protocol"], data["rows"]), indent=2))
