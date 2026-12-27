"""Exercise the installer's digest verification with a mocked manifest.

Mirrors `install-version.py`: slice the REAL installer text so the test covers
the shipped code, not a reimplementation. The slice runs from the digest marker
to `chmod`, which is after the version resolver, so the resolver's own tests are
unaffected.
"""
import hashlib
import os
import shlex
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / "scripts/install.sh").read_text()
CONSTANTS = "\n".join(line for line in SOURCE.splitlines() if line.startswith("REPO_"))
RESOLVER = SOURCE[SOURCE.index("release_tag() {"):SOURCE.index('\nBIN_NAME=')]
VERIFY = SOURCE[
    SOURCE.index("# --- verify the published digest ---"): SOURCE.index('chmod +x "$DEST"')
]

PAYLOAD = b"an-atomcode-binary-ish\n"


def working_sh():
    """A shell that actually runs; Windows' `bash` may be a non-functional WSL stub."""
    found = shutil.which("bash") or shutil.which("sh")
    if not found:
        return None
    try:
        probe = subprocess.run([found, "-c", "exit 0"], capture_output=True)
    except OSError:
        return None
    return found if probe.returncode == 0 else None


SH = working_sh()


def manifest(version: str, target: str | None, sha: str | None) -> str:
    if target is None:
        binaries = "{}"
    else:
        entry = "{}" if sha is None else '{"sha256": "%s", "size": %d}' % (sha, len(PAYLOAD))
        binaries = '"%s": %s' % (target, entry)
    return '{"version": "%s", "commit": "x", "released_at": "y", "binaries": {%s}}' % (
        version,
        binaries,
    )


@unittest.skipUnless(SH, "no working shell is available")
class InstallerDigest(unittest.TestCase):
    def run_verifier(self, manifest_body: str, allow_unverified: bool = False,
                     release_manifest: str | None = None):
        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory) / "atomcode"
            dest.write_bytes(PAYLOAD)
            code = f'''set -eu
{CONSTANTS}
_fetch=fake_fetch
fake_fetch() {{
    if [ "$1" = "$REPO_LATEST_MANIFEST" ]; then
        printf '%s' {shlex.quote(manifest_body)}
        return 0
    fi
    if [ "$1" = "${{REPO_BASE}}/${{VERSION}}/latest.json" ] && [ -n {shlex.quote(release_manifest or "")} ]; then
        printf '%s' {shlex.quote(release_manifest or "")}
        return 0
    fi
    printf ''
    return 1
}}
{RESOLVER}
os=linux
arch=x64
ext=
BIN_NAME="atomcode-${{VERSION}}-${{os}}-${{arch}}${{ext}}"
DEST={shlex.quote(str(dest))}
{VERIFY}
echo VERIFIED_OK
'''
            env = os.environ.copy()
            env["ATOMCODE_VERSION"] = "v9.9.9"
            env.pop("ATOMCODE_ALLOW_UNVERIFIED", None)
            if allow_unverified:
                env["ATOMCODE_ALLOW_UNVERIFIED"] = "1"
            return subprocess.run([SH, "-c", code], env=env, capture_output=True, text=True)

    def test_matching_digest_installs(self):
        sha = hashlib.sha256(PAYLOAD).hexdigest()
        result = self.run_verifier(manifest("v9.9.9", "linux-x64", sha))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Digest verified", result.stdout)
        self.assertIn("VERIFIED_OK", result.stdout)

    def test_size_is_optional_but_a_published_size_must_match(self):
        sha = hashlib.sha256(PAYLOAD).hexdigest()
        for size, success in [("", True), (', "size": 9999', False), (', "size": 12.5', False)]:
            with self.subTest(size=size):
                body = '{"version":"v9.9.9","binaries":{"linux-x64":{"sha256":"%s"%s}}}' % (sha, size)
                result = self.run_verifier(body, allow_unverified=True)
                self.assertEqual(result.returncode == 0, success, result.stderr)
                if not success:
                    self.assertIn("size", result.stderr)
                    self.assertNotIn("Digest verified", result.stdout)
                    self.assertNotIn("VERIFIED_OK", result.stdout)

    def test_swapped_binary_is_refused(self):
        wrong = "0" * 64
        result = self.run_verifier(manifest("v9.9.9", "linux-x64", wrong))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match its published sha256", result.stderr)
        self.assertNotIn("VERIFIED_OK", result.stdout)

    def test_pinned_version_without_a_manifest_is_refused(self):
        result = self.run_verifier(manifest("v1.0.0", "linux-x64", "0" * 64))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no published sha256", result.stderr)
        self.assertIn("ATOMCODE_ALLOW_UNVERIFIED", result.stderr)

    def test_missing_target_is_refused(self):
        sha = hashlib.sha256(PAYLOAD).hexdigest()
        result = self.run_verifier(manifest("v9.9.9", "darwin-arm64", sha))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no published sha256", result.stderr)

    def test_explicit_opt_out_installs_unverified_with_a_warning(self):
        result = self.run_verifier(manifest("v1.0.0", None, None), allow_unverified=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("installing unverified", result.stderr)
        self.assertIn("VERIFIED_OK", result.stdout)

    def test_release_asset_manifest_verifies_without_main_sync(self):
        """A fresh release ships its own latest.json; main/latest.json may still lag behind."""
        sha = hashlib.sha256(PAYLOAD).hexdigest()
        result = self.run_verifier(
            manifest("v1.0.0", "linux-x64", "0" * 64),   # stale main manifest (previous release)
            release_manifest=manifest("v9.9.9", "linux-x64", sha),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Digest verified", result.stdout)
        self.assertIn("VERIFIED_OK", result.stdout)

    def test_release_manifest_with_wrong_version_falls_back_to_main(self):
        """If the per-release asset does not match VERSION, the main manifest is still consulted."""
        sha = hashlib.sha256(PAYLOAD).hexdigest()
        result = self.run_verifier(
            manifest("v9.9.9", "linux-x64", sha),
            release_manifest=manifest("v1.0.0", "linux-x64", "0" * 64),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Digest verified", result.stdout)
        self.assertIn("VERIFIED_OK", result.stdout)

    def test_pretty_printed_manifest(self):
        """A pretty-printed (multi-line) manifest must still resolve the digest."""
        sha = hashlib.sha256(PAYLOAD).hexdigest()
        body = (
            '{\n'
            '  "version": "v9.9.9",\n'
            '  "released_at": "y",\n'
            '  "binaries": {\n'
            '    "linux-x64": {\n'
            f'      "sha256": "{sha}",\n'
            f'      "size": {len(PAYLOAD)}\n'
            '    }\n'
            '  }\n'
            '}\n'
        )
        result = self.run_verifier(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Digest verified", result.stdout)
        self.assertIn("VERIFIED_OK", result.stdout)


if __name__ == "__main__":
    unittest.main()
