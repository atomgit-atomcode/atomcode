"""Bundle the staged Windows x64 candidate and its native acceptance tests.

The runtime archive is published apart from the binaries; point
DSH_RUNTIME_ARCHIVE at the one this checkout pins.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent


def cargo_json(args):
    return json.loads(subprocess.check_output(["cargo", *args], cwd=ROOT))


def test_binary(target, package, selector):
    listing = cargo_json(["nextest", "list", "--locked", "--release", "--target", target,
                          "-p", package, *selector, "--list-type", "binaries-only", "--message-format", "json"])
    binary, = listing["rust-binaries"].values()
    return Path(binary["binary-path"])


def package(target):
    metadata = cargo_json(["metadata", "--locked", "--no-deps", "--format-version", "1"])
    version, = [p["version"] for p in metadata["packages"] if p["name"] == "atomcode"]
    name = f"atomcode-v{version}-windows-x64.exe"
    dist = ROOT / "dist" / f"v{version}"
    staged = (dist / name).read_bytes()
    if staged != (Path(metadata["target_directory"]) / target / "release/atomcode.exe").read_bytes():
        raise ValueError("Staged CLI differs from this target's release executable")
    archive = os.environ.get("DSH_RUNTIME_ARCHIVE")
    if not archive:
        raise ValueError("Set DSH_RUNTIME_ARCHIVE to the dsh-runtime.tar.gz this checkout pins")
    pin = (HERE / "runtime-tar.sha256").read_text().strip()
    if pin.encode() not in staged:
        raise ValueError("Staged executable does not embed the current runtime digest")
    out = ROOT / "dist/qa"
    out.mkdir(exist_ok=True)
    kit = out / f"atomcode-{version}-dsh-windows-x64.zip"
    with tempfile.TemporaryDirectory(dir=out) as directory:
        temp = Path(directory)
        subprocess.run(["python3", str(HERE / "package-runtime.py"), "--from-archive",
                        str(Path(archive).resolve(strict=True)), str(temp)], check=True)
        tests = {
            "capabilities-tests.exe": test_binary(target, "atomcode-capabilities", ["--lib"]),
            "coding-tests.exe": test_binary(target, "atomcode-coding", ["--test", "runtime_criteria"]),
        }
        with zipfile.ZipFile(temp / kit.name, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
            bundle.writestr(name, staged)
            bundle.write(temp / "dsh-runtime.tar.gz", "dsh-runtime.tar.gz")
            for item in ["runtime-tar.sha256", "runtime-version", "verify-release.mjs", "verify-install.mjs", "verify-drivers.mjs"]:
                bundle.write(HERE / item, item)
            for item, path in tests.items():
                bundle.write(path, item)
            bundle.writestr("run.mjs", f"import {{runWindowsKit}} from './verify-release.mjs'\nawait runWindowsKit('{version}')\n")
        with zipfile.ZipFile(temp / kit.name) as bundle:
            if bundle.testzip() is not None:
                raise ValueError("Invalid QA zip")
        (temp / kit.name).replace(kit)
    print(f"{hashlib.sha256(kit.read_bytes()).hexdigest()}  {kit}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=["x86_64-pc-windows-gnu", "x86_64-pc-windows-gnullvm"])
    package(parser.parse_args().target)
