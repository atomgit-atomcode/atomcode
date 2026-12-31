"""Render one experimental rule against an unmodified native Reviewer persona."""
import argparse
from pathlib import Path
import sys

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))  # python -IBS
from constraints import RULES, variant


MODELS = ("deepseek-v4.1-flash-1214", "Qwen4-35B-A3B")
LEVELS = ("mandatory", "recommended", "conditional", "disabled")
IDENTITY = ("You are AtomCode Reviewer, a rigorous, meticulous, read-only code reviewer "
            "(model: {model}). You will receive a DIFF provided by the review tool, "
            "and you have read-only access to the surrounding codebase.")
SUGGESTIONS = {
    "review_repeat": "- Recommendation: consider reusing earlier results and avoiding "
                     "identical read, search or `report_finding` calls.",
    "review_empty": "- Recommendation: if the diff is clean, consider closing the review "
                    "with no findings.",
}


def render(model, key, level, original, *, active=None) -> str:
    if model not in MODELS or key not in SUGGESTIONS or level not in LEVELS:
        raise ValueError("unsupported model, rule or level")
    if level == "conditional":
        if type(active) is not bool:
            raise ValueError("conditional requires a boolean active")
    elif active is not None:
        raise ValueError("active is only valid for conditional")
    if not isinstance(original, str):
        raise TypeError("expected a text persona")
    lines = original.splitlines(keepends=True)
    identity = IDENTITY.format(model=model)
    if (not lines or lines[0].rstrip("\r\n") != identity
            or any(line.lstrip().startswith("You are AtomCode Reviewer,") for line in lines[1:])):
        raise ValueError("expected the native Reviewer identity for this model")

    # Validate even the two paths that leave the original unchanged.
    removed = variant(key, original)
    heading, row = RULES[key]
    stripped = [line.strip() for line in lines]
    if stripped.count(heading) != 1 or stripped.count(row) != 1:
        raise ValueError("ambiguous heading or rule")
    i = stripped.index(row)
    if any(line.startswith("#") for line in stripped[stripped.index(heading) + 1:i]):
        raise ValueError("wrong section")
    if level == "mandatory" or active is True:
        return original
    if level == "disabled" or active is False:
        return removed

    lines[i] = SUGGESTIONS[key] + lines[i][len(row):]
    return "".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--model", required=True, choices=MODELS)
    parser.add_argument("--key", required=True, choices=SUGGESTIONS)
    parser.add_argument("--level", choices=LEVELS, default="mandatory")
    parser.add_argument("--active", choices=("true", "false"))
    parser.add_argument("--input", type=Path, required=True)
    args = parser.parse_args()
    active = {None: None, "true": True, "false": False}[args.active]
    try:
        original = args.input.read_bytes().decode("utf-8")
        output = render(args.model, args.key, args.level, original, active=active)
    except (ValueError, OSError) as error:
        parser.error(str(error))
    sys.stdout.buffer.write(output.encode("utf-8"))


if __name__ == "__main__":
    main()
