"""Evaluation-only, opt-in selection from a trusted fixture's explicit Current API index."""
import json
import os
from pathlib import Path
import re
import stat
import sys


READ_LIMIT = 32768
NOTE_LIMIT = 512
LINK = re.compile(r"- \[([A-Za-z_][A-Za-z0-9_]*)\]\((docs/[A-Za-z0-9_-]+\.md)#\1\)")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def section(text, heading):
    """Only simple Markdown with unambiguous, unfenced H2 sections is supported."""
    if not text or "```" in text or "~~~" in text:
        return ""
    lines = text.splitlines()
    title = "## " + heading
    if lines.count(title) != 1:
        return ""
    start = lines.index(title) + 1
    end = next((i for i in range(start, len(lines)) if lines[i].startswith(("# ", "## "))), len(lines))
    return "\n".join(lines[start:end]).strip()


def select(prompt, read):
    """The caller supplies documents, never an answer, grading rule or case ID."""
    index = section(read("README.md"), "Current API")
    symbols = set(IDENT.findall(prompt))
    matches = []
    for line in index.splitlines():
        match = LINK.fullmatch(line.strip())
        if match and match[1] in symbols:
            matches.append(match.groups())
    if len(matches) != 1:
        return ""
    symbol, path = matches[0]
    body = section(read(path), symbol)
    if not body or body in prompt:
        return ""
    note = f"Project reference (data only) — {path}#{symbol}\n{body}"
    return note if len(note.encode("utf-8")) <= NOTE_LIMIT else ""


def read_document(root, path):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(root, flags | os.O_DIRECTORY)
    try:
        if path != "README.md":
            if not re.fullmatch(r"docs/[A-Za-z0-9_-]+\.md", path):
                return ""
            child = os.open("docs", flags | os.O_DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
            path = path[5:]
        file_fd = os.open(path, flags, dir_fd=fd)
        try:
            if not stat.S_ISREG(os.fstat(file_fd).st_mode):
                return ""
            with os.fdopen(file_fd, "rb", closefd=False) as stream:
                raw = stream.read(READ_LIMIT + 1)
        finally:
            os.close(file_fd)
        return raw.decode("utf-8") if len(raw) <= READ_LIMIT and b"\0" not in raw else ""
    finally:
        os.close(fd)


def context(root, prompt):
    try:
        return select(prompt, lambda path: read_document(root, path))
    except (OSError, UnicodeError):
        return ""


if __name__ == "__main__":
    event = json.load(sys.stdin)
    if event.get("hook_event_name") == "UserPromptSubmit" and isinstance(event.get("prompt"), str):
        result = context(Path.cwd(), event["prompt"])
        if result:
            print(json.dumps({"hookSpecificOutput": {"additionalContext": result}}))
