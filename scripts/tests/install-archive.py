"""Run the installer's real download-and-verify text against mocked assets.

Sliced from `install.sh` like `install-digest.py`, so the shipped code is what runs.
"""
import hashlib
import io
import json
from pathlib import Path
import shlex
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / "scripts/install.sh").read_text()
CONSTANTS = "\n".join(line for line in SOURCE.splitlines() if line.startswith("REPO_"))
HELPERS = SOURCE[SOURCE.index("# Try the release's"):SOURCE.index("# --- resolve version ---")]
DOWNLOAD = SOURCE[SOURCE.index("\nBIN_NAME="):SOURCE.index('chmod +x "$DEST"')]
SH = shutil.which("sh")

PAYLOAD = b"an-atomcode-binary-ish\n" * 500
ANDROID, LINUX = "atomcode-v9.9.9-android-arm64", "atomcode-v9.9.9-linux-arm64"


def tar_gz(data, name="atomcode"):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as archive:
        info = tarfile.TarInfo(name)
        info.size = len(data)
        archive.addfile(info, io.BytesIO(data))
    return out.getvalue()


@unittest.skipUnless(SH and shutil.which("tar") and shutil.which("gzip"), "needs sh, tar, gzip")
class InstallerArchive(unittest.TestCase):
    def install(self, assets, os="linux", missing_status=22):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            served, tmp = root / "served", root / "tmp"
            served.mkdir()
            tmp.mkdir()
            for name, body in assets.items():
                (served / name).write_bytes(body)
            digest = {"sha256": hashlib.sha256(PAYLOAD).hexdigest(), "size": len(PAYLOAD)}
            manifest = json.dumps({"version": "v9.9.9", "binaries": {
                "linux-arm64": digest, "android-arm64": digest}})
            code = f'''set -eu
{CONSTANTS}
TMP={shlex.quote(str(tmp))}
DEST="$TMP/atomcode"
VERSION=v9.9.9
os={os}
arch=arm64
ext=
_fetch=fake_fetch
_down=fake_down
fake_fetch() {{ printf '%s' {shlex.quote(manifest)}; }}
fake_down() {{
    echo "GET ${{2##*/}}"
    [ -f {shlex.quote(str(served))}/"${{2##*/}}" ] || return {missing_status}
    cp {shlex.quote(str(served))}/"${{2##*/}}" "$1"
}}
{HELPERS}
{DOWNLOAD}
'''
            result = subprocess.run([SH, "-c", code], capture_output=True, text=True)
            requested = [line[4:] for line in result.stdout.splitlines() if line.startswith("GET ")]
            dest = tmp / "atomcode"
            return result, requested, dest.read_bytes() if dest.exists() else None

    def test_archive_is_enough(self):
        for member in ("atomcode", LINUX):
            with self.subTest(member=member):
                result, requested, got = self.install({f"{LINUX}.tar.gz": tar_gz(PAYLOAD, member)})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(requested, [f"{LINUX}.tar.gz"])
                self.assertEqual(got, PAYLOAD)
                self.assertIn("Digest verified", result.stdout)

    def test_unusable_archive_falls_back_to_the_binary(self):
        good = tar_gz(PAYLOAD)
        for case, archive in {
            "missing": None,
            "html": b"<html>not found</html>",
            "truncated": good[:len(good) // 2],
            "other content": tar_gz(b"something else"),
        }.items():
            with self.subTest(case=case):
                assets = {LINUX: PAYLOAD}
                if archive is not None:
                    assets[f"{LINUX}.tar.gz"] = archive
                result, requested, got = self.install(assets)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(requested, [f"{LINUX}.tar.gz", LINUX])
                self.assertEqual(got, PAYLOAD)

    def test_binary_that_does_not_match_is_still_refused(self):
        for assets in ({LINUX: b"tampered"},
                       {LINUX: b"tampered", f"{LINUX}.tar.gz": tar_gz(b"tampered")}):
            with self.subTest(assets=sorted(assets)):
                result, _, _ = self.install(assets)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("does not match its published sha256", result.stderr)

    def test_failed_download_keeps_its_exit_status(self):
        result, _, _ = self.install({}, missing_status=6)
        self.assertEqual(result.returncode, 6)

    def test_android_prefers_its_own_binary_over_a_linux_archive(self):
        result, requested, _ = self.install(
            {ANDROID: PAYLOAD, f"{LINUX}.tar.gz": tar_gz(PAYLOAD)}, os="android")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(requested, [f"{ANDROID}.tar.gz", ANDROID])

    def test_android_falls_back_to_linux_only_when_its_assets_are_missing(self):
        assets = {f"{LINUX}.tar.gz": tar_gz(PAYLOAD)}
        result, requested, _ = self.install(assets, os="android")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(requested, [f"{ANDROID}.tar.gz", ANDROID, f"{LINUX}.tar.gz"])
        result, requested, _ = self.install(assets, os="android", missing_status=6)
        self.assertEqual(result.returncode, 6)
        self.assertNotIn(f"{LINUX}.tar.gz", requested)


if __name__ == "__main__":
    unittest.main()
