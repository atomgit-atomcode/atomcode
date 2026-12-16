"""Package the production outputs of a tested pinned build, excluding all fixtures."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def verified_archive(path):
    # Match the download and decoded-size limits in fetch-runtime.mjs. Read
    # once so the bytes we publish are also the ones checked against the pin.
    with path.open("rb") as source:
        compressed = source.read(8 * 1024 * 1024 + 1)
    if len(compressed) > 8 * 1024 * 1024:
        raise ValueError("Runtime archive exceeds 8 MiB")
    with gzip.GzipFile(fileobj=io.BytesIO(compressed)) as gz:
        payload = gz.read(16 * 1024 * 1024 + 1)
    if len(payload) > 16 * 1024 * 1024:
        raise ValueError("Runtime payload exceeds 16 MiB")
    expected = Path(__file__).with_name("runtime-tar.sha256").read_text().strip()
    actual = sha256(payload)
    if actual != expected:
        raise ValueError(f"Runtime payload SHA-256 {actual} differs from the product pin {expected}")
    return compressed


def publish(archive, compressed, destination):
    checksum = archive.with_suffix(".gz.sha256")
    checksum.write_text(f"{sha256(compressed)}  {archive.name}\n")
    archive.replace(destination / archive.name)
    checksum.replace(destination / checksum.name)


def stage(source, destination):
    compressed = verified_archive(source)
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as temporary:
        archive = Path(temporary) / "dsh-runtime.tar.gz"
        archive.write_bytes(compressed)
        publish(archive, compressed, destination)


class RuntimeFile(tarfile.TarInfo):
    def tobuf(self, *args, **kwargs):
        # Python versions encode unused USTAR device fields differently for
        # regular files. Preserve the octal zeros used by the certified tar.
        header = bytearray(super().tobuf(*args, **kwargs))
        header[329:345] = b"0000000\0" * 2
        header[148:156] = b" " * 8
        header[148:156] = b"%06o\0 " % sum(header)
        return bytes(header)


def package(source, pin, destination):
    revision = subprocess.check_output(
        ["git", "-C", str(source), "rev-parse", "HEAD"], text=True
    ).strip()
    if revision != pin:
        raise ValueError("Runtime checkout differs from the requested pin")
    dist = source / "tmp/atomcode-spike/dist"
    version = json.loads((source / "apps/cli/package.json").read_bytes())["version"]
    files = {name: (dist / name).read_bytes() for name in (
        "lib/main.mjs", "lib/manage.mjs", "browser/tool-card.js", "browser/tool-card.css", "package.json",
    )}
    for name, origin in (
        ("LICENSE", "LICENSE"),
        ("THIRD_PARTY_NOTICES.md", "THIRD_PARTY_NOTICES.md"),
        ("licenses/cordis.txt", "vendor/cordis/LICENSE"),
        ("licenses/noble-hashes.txt", "node_modules/.pnpm/node_modules/@noble/hashes/LICENSE"),
    ):
        files[name] = (source / origin).read_bytes()
    manifest = {
        "format": 1, "version": version, "upstreamCommit": revision,
        "lockSha256": sha256((source / "pnpm-lock.yaml").read_bytes()),
        "files": {name: sha256(data) for name, data in files.items()},
    }
    files["runtime-manifest.json"] = (json.dumps(manifest, sort_keys=True, indent=2) + "\n").encode()
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as temporary:
        archive = Path(temporary) / "dsh-runtime.tar.gz"
        with archive.open("wb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", compresslevel=9, mtime=0) as gz:
            with tarfile.open(mode="w", fileobj=gz, format=tarfile.USTAR_FORMAT) as tar:
                for name, data in sorted(files.items()):
                    header = RuntimeFile(name)
                    header.size = len(data)
                    header.mode = 0o644
                    tar.addfile(header, io.BytesIO(data))
        compressed = verified_archive(archive)
        publish(archive, compressed, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--from-archive", type=Path, help="stage an already built release artifact")
    parser.add_argument("source", type=Path, nargs="?")
    parser.add_argument("pin", nargs="?")
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    if args.from_archive and not (args.source or args.pin):
        stage(args.from_archive, args.destination)
    elif args.source and args.pin and not args.from_archive:
        package(args.source, args.pin, args.destination)
    else:
        parser.error("supply SOURCE PIN DESTINATION or --from-archive ARCHIVE DESTINATION")
