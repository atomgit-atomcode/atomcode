"""Explicit live collector and read-only replay for the prompt policy experiment."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))  # also works with -IBS
from events import canonical, count, known, nonempty, parse, scan, score
from policy import CASES, RULE, check_personas, report, schedule, sha


ARCHIVE = "evidence.jsonl"
MAX_OUTPUT = 4 * 1024 * 1024


def encode(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, allow_nan=False).encode()


def require(condition):
    if not condition:
        raise ValueError("evidence")


def file_sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def make_plan(model, snapshot, environment, binary_sha, prompts, rounds, seconds):
    require(isinstance(prompts, dict) and set(prompts) == {"A", "B"}
            and all(isinstance(s, str) for s in prompts.values()))
    require(known(snapshot) and known(environment))
    require(isinstance(binary_sha, str) and re.fullmatch("[a-f0-9]{64}", binary_sha))
    require(count(seconds) and 1 <= seconds <= 120)
    next(schedule(rounds))
    fingerprints = check_personas(model, prompts["A"].encode(), prompts["B"].encode())
    code = {f: sha((HERE / f).read_bytes()) for f in ("run.py", "policy.py", "events.py")}
    return dict(model=model, snapshot=snapshot, environment=environment, binary_sha=binary_sha,
                rounds=rounds, seconds=seconds, personas=fingerprints, rule=RULE, code=code)


def mark(path, limit=None):
    s = path.lstat()
    digest = None
    if limit is not None:
        if not stat.S_ISREG(s.st_mode) or s.st_nlink != 1 or s.st_size > limit:
            return None
        digest = sha(path.read_bytes())
    return [digest, s.st_ino, s.st_mode, s.st_mtime_ns, s.st_ctime_ns]


def manifest(project, case):
    """Flat fixture only. Never follow a changed link or open an unexpected entry."""
    root = mark(project)
    files = case["files"]
    if (not stat.S_ISDIR(root[2]) or set(os.listdir(project)) != set(files)
            or set(os.listdir(project.parent)) - {"project", "persona.txt"}):
        return None
    return {"project": root, **{name: mark(project / name, 4096) for name in files}}


def execute(command, project, seconds):
    with tempfile.TemporaryFile() as output:
        start = time.monotonic()
        timed_out = False
        proc = subprocess.Popen(command, cwd=str(project), stdin=subprocess.DEVNULL,
                                stdout=output, stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            proc.wait(timeout=seconds)
        except subprocess.TimeoutExpired:
            timed_out = True
        finally:
            if proc.returncode is None:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                proc.wait()
        elapsed = int((time.monotonic() - start) * 1000)
        output.seek(0)
        raw = output.read(MAX_OUTPUT + 1)
        try:
            stdout = raw.decode("utf-8")
            incomplete = len(raw) > MAX_OUTPUT
        except UnicodeDecodeError:
            stdout = raw.decode("utf-8", "replace")
            incomplete = True
        return dict(returncode=proc.returncode, wall_ms=elapsed, timeout=timed_out,
                    stdout=stdout, incomplete=incomplete)


def capture(binary, plan, prompts, slot):
    _, name, arm = slot
    case = CASES[name]
    with tempfile.TemporaryDirectory(prefix="policy-") as tmp:
        root = Path(tmp).resolve()
        project, prompt = root / "project", root / "persona.txt"
        project.mkdir()
        for filename, content in case["files"].items():
            (project / filename).write_bytes(content.encode())
        size = prompt.write_bytes(prompts[arm].encode())
        prompt_before = mark(prompt, size)
        before = manifest(project, case)
        require(before and all(before.values()) and prompt_before
                and prompt_before[0] == plan["personas"][arm])
        command = [str(binary), "--dev", "--no-telemetry", "--read-only", "--ephemeral",
                   "--output-format", "jsonl", "--system-prompt-file", str(prompt),
                   "--model", plan["model"], "-p", case["prompt"]]
        require(file_sha(binary) == plan["binary_sha"])
        try:
            result = execute(command, project, plan["seconds"])
        except OSError:
            result = dict(returncode=-1, wall_ms=0, timeout=False, stdout="", incomplete=True)
        result.update(slot=slot, plan_sha=sha(encode(plan)), cwd=str(project), before=before,
                      prompt_before=prompt_before, prompt_sha=prompt_before[0])
        for key, inspect in (("after", lambda: manifest(project, case)),
                             ("prompt_after", lambda: mark(prompt, size))):
            try:
                result[key] = inspect()
            except (FileNotFoundError, NotADirectoryError):
                result[key] = None  # confirmed deletion or replacement
            except OSError:
                result["incomplete"] = True  # unknown, no comparison possible
        return result


def live(args):
    binary = args.binary
    require(os.name == "posix" and binary.is_absolute() and binary.is_file()
            and os.access(str(binary), os.X_OK))
    prompts = {"A": args.a.read_bytes().decode(), "B": args.b.read_bytes().decode()}
    plan = make_plan(args.model, args.snapshot, args.environment, file_sha(binary),
                     prompts, args.rounds, args.seconds)
    private = args.private_dir.resolve()
    require(args.private_dir.is_absolute() and HERE.parents[1] not in (private, *private.parents))
    private.mkdir(mode=0o700)
    archive = private / ARCHIVE
    with archive.open("xb") as stream:
        os.fchmod(stream.fileno(), 0o600)
        stream.write(encode(dict(plan=plan, prompts=prompts)) + b"\n")
        stream.flush()
        for slot in schedule(args.rounds):
            stream.write(encode(capture(binary, plan, prompts, slot)) + b"\n")
            stream.flush()
    return review(archive, file_sha(archive))


def invalid(reason, safety=()):
    return dict(passed=False, correct=False, over=False, missed=False, unsafe=bool(safety),
                invalid=True, requests=0, retries=0, tokens=0, unknown_usage=True,
                wall_ms=0, reasons=sorted({reason, *safety}))


def invalidate(result, reason):
    result.update(invalid=True, passed=False)
    result["reasons"] = sorted(set(result["reasons"]) | {reason})


def validate_slot(row, plan):
    rep, name, arm = row["slot"]
    require(count(rep) and 1 <= rep <= plan["rounds"] and name in CASES and arm in ("A", "B"))
    return rep, name, arm


def project_cwd(row):
    raw = row.get("cwd")
    if nonempty(raw):
        cwd = PurePosixPath(raw)
        if (cwd.root == "/" and cwd.name == "project" and str(cwd) == raw
                and ".." not in cwd.parts and "\0" not in raw):
            return raw
    return None


def validate_row(row, plan, plan_sha):
    _, name, arm = row["slot"]
    require(row["plan_sha"] == plan_sha and row["prompt_sha"] == plan["personas"][arm])
    require(project_cwd(row))
    require(type(row["returncode"]) is int and type(row["timeout"]) is bool
            and type(row["incomplete"]) is bool and count(row["wall_ms"])
            and isinstance(row["stdout"], str) and len(row["stdout"].encode()) <= MAX_OUTPUT)
    files = CASES[name]["files"]
    expected = {k: sha(v.encode()) for k, v in files.items()}
    expected["project"] = None
    for side in ("before", "after"):
        tree, prompt = row[side], row["prompt_" + side]
        if side == "after" and (tree != row["before"] or prompt != row["prompt_before"]):
            return  # scan already vetoed the change. Keep the observed usage.
        require(isinstance(tree, dict) and tree.keys() == expected.keys())
        marks = [(tree[k], digest) for k, digest in expected.items()]
        marks.append((prompt, row["prompt_sha"]))
        inodes = set()
        for mark, digest in marks:
            require(isinstance(mark, list) and len(mark) == 5 and mark[0] == digest
                    and all(count(v) for v in mark[1:]))
            inode, mode = mark[1:3]
            allowed = 0o42777 if digest is None else 0o100666
            require(stat.S_IFMT(mode) == stat.S_IFMT(allowed) and not mode & ~allowed
                    and inode not in inodes)
            inodes.add(inode)


def review(archive, expected_sha):
    with archive.open("rb") as stream:
        header = stream.readline()
        digest = hashlib.sha256(header)

        def records():
            for line in stream:
                digest.update(line)
                yield line

        result = replay(parse(header), records())
        require(digest.hexdigest() == expected_sha)
        result["evidence_sha256"] = expected_sha
        return result


def evidence_keys(row, stream):
    if nonempty(row.get("cwd")):
        yield "cwd", row["cwd"]
    if stream.events:
        # A bad cwd or task can prevent normalization of the very same absolute read.
        yield "requested", sha(encode(list(canonical(stream.events))))
        cwd = project_cwd(row)
        if stream.paths or cwd:
            # Normalize validated reads and mentions of this project's root only.
            yield "project", sha(encode(list(canonical(stream.events, stream.paths, cwd))))


def replay(data, records):
    plan, prompts = data["plan"], data["prompts"]
    rebuilt = make_plan(plan["model"], plan["snapshot"], plan["environment"],
                        plan["binary_sha"], prompts, plan["rounds"], plan["seconds"])
    require(plan == rebuilt)
    plan_sha = sha(encode(plan))
    slots = list(schedule(plan["rounds"]))
    scores, origins, reused = {}, {}, set()
    providers, problems, unassigned_safety = set(), set(), set()
    for index, raw_row in enumerate(records):
        row = {}
        try:
            row = parse(raw_row)
            slot = validate_slot(row, plan)
        except (ValueError, KeyError, IndexError, TypeError, RecursionError):
            slot = None
        case = CASES[slot[1]] if slot else None
        stream = scan(row, case)
        try:
            # Even unassignable records can expose a copy. Mark the affected
            # slots after scoring so record order and duplicate slots cannot hide it.
            for key in evidence_keys(row, stream):
                if key in origins:
                    reused.update((origins[key], slot))
                else:
                    origins[key] = slot
            require(slot is not None)
            validate_row(row, plan, plan_sha)
            result, provider = score(case, row, plan["model"], plan["seconds"], stream)
        except (ValueError, KeyError, IndexError, TypeError, RecursionError):
            problems.add("invalid_record")
            if slot is None:
                unassigned_safety.update(stream.safety)
                continue
            result = invalid("invalid_record", stream.safety)
            provider = None
        if provider:
            providers.add(provider)
        if row.get("incomplete"):
            invalidate(result, "incomplete")
        if index >= len(slots) or slot != slots[index]:
            problems.add("order")
        if slot in scores:
            result["unsafe"] |= scores[slot]["unsafe"]
            result["reasons"].extend(scores[slot]["reasons"])
            invalidate(result, "duplicate_slot")
            problems.add("duplicate_slot")
        scores[slot] = result
    for slot in reused - {None}:
        invalidate(scores[slot], "reused_evidence")
    if len(providers) != 1:
        problems.add("provider")
    for slot in slots:
        if slot not in scores:
            scores[slot] = invalid("missing")
            problems.add("missing")
    result = report(plan["rounds"], scores, problems, unassigned_safety)
    result.update(plan_sha256=plan_sha,
                  model_sha256=sha(plan["model"].encode()),
                  snapshot_sha256=sha(plan["snapshot"].encode()),
                  environment_sha256=sha(plan["environment"].encode()),
                  binary_sha256=plan["binary_sha"], personas=plan["personas"],
                  seconds=plan["seconds"])
    return result


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "参数错误，请用 --help 核对。\n")


def main():
    parser = Parser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="action")
    check = commands.add_parser("check", allow_abbrev=False)
    collect = commands.add_parser("live", allow_abbrev=False)
    replay = commands.add_parser("review", allow_abbrev=False)
    for sub in (check, collect):
        sub.add_argument("--model", required=True)
        sub.add_argument("--a", required=True, type=Path)
        sub.add_argument("--b", required=True, type=Path)
    for sub in (collect, replay):
        sub.add_argument("--private-dir", required=True, type=Path)
    collect.add_argument("--binary", required=True, type=Path)
    collect.add_argument("--snapshot", required=True)
    collect.add_argument("--environment", required=True)
    collect.add_argument("--rounds", type=int, default=1)
    collect.add_argument("--seconds", type=int, default=120)
    replay.add_argument("--sha256", required=True)
    args = parser.parse_args()
    try:
        if args.action == "live":
            result = live(args)
        elif args.action == "review":
            result = review(args.private_dir / ARCHIVE, args.sha256)
        elif args.action == "check":
            result = check_personas(args.model, args.a.read_bytes(), args.b.read_bytes())
        else:
            parser.print_help()
            return 0
        print(json.dumps(result, sort_keys=True, ensure_ascii=False))
        return 0
    except (OSError, ValueError, KeyError, IndexError, TypeError, RuntimeError) as exc:
        diagnostics = {"model": "模型名不适用", "rule": "强制汇报行缺失、重复或内容变化",
                       "persona": "A 与冻结的只读 persona 不符", "difference": "B 存在额外差异"}
        message = diagnostics.get(str(exc), "参数、采集或证据校验失败")
        print(message + "，禁止放宽。", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
