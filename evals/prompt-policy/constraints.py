"""Single-rule variants of the current checkout's native English personas."""
import ast
from pathlib import Path


def _block(crate, name, prefix, anchors):
    if crate == "coding":
        # Tool-gated paragraphs are composed by coding_persona_rows at runtime.
        fixture = Path(__file__).parent / "fixtures/mandatory.txt"
        text = fixture.read_text(encoding="utf-8")
        heading = f"## {name} DISCIPLINE (MANDATORY):"
        _, body = text.split(heading + "\n")
        rows = body.split("\n## ", 1)[0].splitlines()
    else:
        source = Path(__file__).resolve().parents[2] / "crates/atomcode-review/src/persona.rs"
        _, body = source.read_text(encoding="utf-8").split("const FIRM_REVIEW_DISCIPLINE: &str = ")
        heading, *rows = ast.literal_eval(body.split(";\n", 1)[0]).strip().splitlines()
    rules = {}
    for key, anchor in anchors.items():
        row, = (line for line in rows if line.startswith(anchor))
        rules[f"{prefix}_{key}"] = (heading, row)
    return rules


RULES = {
    **_block("coding", "TOOL", "tool", {
        "list": "- List a directory", "glob": "- Find files by name",
        "grep": "- Search file contents", "read": "- Read a file",
        "python": "- Never split,", "bash": "Use bash ONLY", "self": "Asked what you ARE",
    }),
    **_block("coding", "EXECUTION", "exec", {
        "skill": "- SKILL/PROCESS FIRST:", "fix": "- FIX, DON'T HIDE:",
        "verify": "- VERIFY BEFORE FINISHING:", "finish": "- FINISH THE JOB:",
        "retry": "- DON'T QUIT EARLY:", "past": "- A PAST FAILURE ISN'T A VERDICT:",
        "report": "- REPORT VERIFIED PROGRESS:",
    }),
    **_block("review", "REVIEW", "review", {
        "signpost": "- SIGNPOST BEFORE ACTING:", "report": "- REPORT THROUGH THE TOOL:",
        "repeat": "- NEVER REPEAT AN IDENTICAL CALL:", "stop": "- STOP WHEN DONE:",
        "empty": "- EMPTY IS A VALID RESULT:",
    }),
    "skill_first": None,
    "todo_eager": None,
}


def variant(rule: str, original: str) -> str:
    target = RULES[rule]
    if target is None:
        raise ValueError(f"{rule} is a request reminder")
    heading, row = target
    lines = original.splitlines(keepends=True)
    text = [line.rstrip("\r\n") for line in lines]
    if text.count(heading) != 1 or text.count(row) != 1:
        raise ValueError(f"{rule}: missing or repeated heading or rule")
    start, index = text.index(heading), text.index(row)
    if index <= start or any(line.startswith("#") for line in text[start + 1:index]):
        raise ValueError(f"{rule}: wrong section")
    del lines[index]
    return "".join(lines)
