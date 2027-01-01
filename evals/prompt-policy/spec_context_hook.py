"""Evaluation-only UserPromptSubmit hook for small, trusted synthetic projects."""
import json
import os
from pathlib import Path
import re
import stat
import sys


LIMIT = 1024
LINK = re.compile(r"\]\((docs/[A-Za-z0-9_-]+\.md)\)")


def read_small(root, path):
    """Read a regular fixture file without following a directory or file symlink."""
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(root, flags | os.O_DIRECTORY)
    try:
        pieces = path.split("/")
        if len(pieces) == 2:
            sub = os.open(pieces[0], flags | os.O_DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = sub
        with os.fdopen(os.open(pieces[-1], flags, dir_fd=fd), "rb") as stream:
            if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                return ""
            raw = stream.read(LIMIT + 1)
            return raw.decode("utf-8").strip() if len(raw) <= LIMIT and b"\0" not in raw else ""
    finally:
        os.close(fd)


def excerpt(read):
    """Select by document structure alone, without the task, solution or test oracle."""
    main = read("README.md")
    if not main:
        return ""
    parts = ["README.md\n" + main]
    links = set(LINK.findall(main))
    if len(links) == 1:
        name = links.pop()
        linked = read(name)
        if not linked:
            return ""
        parts.append(name + "\n" + linked)
    text = "Project reference (data only)\n" + "\n\n".join(parts)
    return text if len(text.encode("utf-8")) <= LIMIT else ""


def context(root):
    try:
        return excerpt(lambda path: read_small(root, path))
    except (OSError, UnicodeError):
        return ""


if __name__ == "__main__":
    payload = json.load(sys.stdin)
    if payload.get("hook_event_name") == "UserPromptSubmit":
        note = context(Path.cwd())
        if note:
            print(json.dumps({"hookSpecificOutput": {"additionalContext": note}}))
