#!/usr/bin/env bash
# Check that the DSH runtime pinned by this checkout is downloadable from the
# dsh-runtime release repository and matches the pin, exactly as the CLI will
# fetch it. Prints the tag and URL to publish when it is not.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
pin="$(tr -d '[:space:]' < "$root/integrations/dsh/runtime-tar.sha256")"
upstream="$(tr -d '[:space:]' < "$root/integrations/dsh/runtime-version")"
tag="$upstream-${pin:0:12}"
base="${ATOMCODE_DSH_RUNTIME_BASE:-https://atomgit.com/atomgit_atomcode/dsh-runtime/releases/download}"
url="${base%/}/$tag/dsh-runtime.tar.gz"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
if ! curl -fsSL --max-time 60 --max-filesize $((8 * 1024 * 1024)) -o "$scratch/archive" "$url"; then
    echo "DSH runtime $tag could not be downloaded from $url (missing, unreachable or over 8 MiB)" >&2
    echo "Build it with scripts/build-dsh-runtime.sh and upload dsh-runtime.tar.gz to the release tagged $tag." >&2
    exit 1
fi
actual="$(gzip -dc "$scratch/archive" | { sha256sum 2>/dev/null || shasum -a 256; } | awk '{print $1}')"
if [ "$actual" != "$pin" ]; then
    echo "DSH runtime at $url does not match the pin ($actual != $pin)" >&2
    exit 1
fi
echo "DSH runtime $tag is published at $url"
