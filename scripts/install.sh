#!/bin/sh
# AtomCode installer — curl | sh
#
#   curl -fsSL https://raw.atomgit.com/atomgit_atomcode/atomcode/raw/main/scripts/install.sh | sh
#
# Env overrides:
#   ATOMCODE_VERSION   release tag to install (default: latest release, auto-detected
#                        from the AtomGit API or release manifest)
#   ATOMCODE_PREFIX    install dir (absolute path; default: /usr/local/bin if writable,
#                        else ~/.local/bin). On HarmonyOS as non-root, default is ~/.local/bin.
# IMPORTANT: when changing install paths, the PATH-rc edit format, or filenames here,
# also update scripts/uninstall.sh AND
# crates/atomcode-cli/src/uninstall/paths.rs. The CI parity test guards
# the manifest, but binary path / rc-edit format are not checked.
set -eu

REPO_BASE="https://atomgit.com/atomgit_atomcode/atomcode/releases/download"
REPO_LATEST_API="https://api.atomgit.com/api/v5/repos/atomgit_atomcode/atomcode/releases/latest"
REPO_LATEST_RELEASE_MANIFEST="${REPO_BASE}/latest/latest.json"
REPO_LATEST_MANIFEST="https://raw.atomgit.com/atomgit_atomcode/atomcode/raw/main/latest.json"

# --- detect platform ---
uname_s=$(uname -s)
uname_m=$(uname -m)
ext=""  # binary filename suffix; ".exe" on Windows shells (set below)

case "$uname_s" in
    Darwin) os="darwin" ;;
    # Termux reports Linux. Its own build links Android's libc and so uses the
    # system DNS resolver, which the static musl Linux build cannot (#1800).
    Linux)
        if [ "$(uname -o 2>/dev/null)" = "Android" ] || [ -n "${TERMUX_VERSION:-}" ]; then
            os="android"
        else
            os="linux"
        fi
        ;;
    HarmonyOS) os="ohos" ;;
    # MSYS2 / MinGW / Git-Bash / Cygwin: a Unix shell running ON Windows. `uname -s` looks
    # like MSYS_NT-10.0-26100 / MINGW64_NT-... / CYGWIN_NT-.... Install the native Windows
    # `.exe` into this shell's environment (windows-specific PREFIX + suffix handled below).
    MSYS*|MINGW*|CYGWIN*) os="windows"; ext=".exe" ;;
    *) echo "Unsupported OS: $uname_s (Windows users: download the zip from the release page)"; exit 1 ;;
esac

case "$uname_m" in
    arm64|aarch64) arch="arm64" ;;
    x86_64|amd64)  arch="x64"   ;;
    *) echo "Unsupported arch: $uname_m"; exit 1 ;;
esac

# Only arm64 has an Android build, and it needs Android's own loader — absent in
# a proot/chroot Linux rootfs that inherited Termux's environment.
if [ "$os" = "android" ] && { [ "$arch" != "arm64" ] || [ ! -e /system/bin/linker64 ]; }; then
    os="linux"
fi

# --- pick install dir ---
if [ -n "${ATOMCODE_PREFIX:-}" ]; then
    PREFIX="$ATOMCODE_PREFIX"
elif [ "$os" = "ohos" ] || [ "$os" = "windows" ]; then
    # Windows shells (MSYS/Git-Bash/Cygwin) have no sudo and a system /usr/local/bin under
    # the MSYS root; install into the user's home instead (always writable, no elevation).
    PREFIX="$HOME/.local/bin"
elif [ -w /usr/local/bin ] 2>/dev/null; then
    PREFIX="/usr/local/bin"
elif [ "$(id -u)" -eq 0 ]; then
    PREFIX="/usr/local/bin"
else
    PREFIX="$HOME/.local/bin"
fi
mkdir -p "$PREFIX"

# --- referral invite code handling ---
# Priority: env var > --invite= arg
INVITE="${ATOMCODE_INVITE:-}"

# Parse --invite=ABC12345 or --invite ABC12345 from command-line arguments.
# Use while+shift instead of for+shift — for iterates a snapshot of $@.
while [ $# -gt 0 ]; do
  case "$1" in
    --invite=*) INVITE="${1#*=}"; shift ;;
    --invite)   shift; INVITE="$1"; shift ;;
    *)          shift ;;
  esac
done

if [ -n "$INVITE" ]; then
  ATOMCODE_DIR="${ATOMCODE_HOME:-$HOME/.atomcode}"
  mkdir -p "$ATOMCODE_DIR"

  # Generate install_uuid (prefer uuidgen, fallback to /proc or /dev/urandom)
  INSTALL_UUID=""
  if command -v uuidgen >/dev/null 2>&1; then
    INSTALL_UUID="$(uuidgen)"
  elif [ -f /proc/sys/kernel/random/uuid ]; then
    INSTALL_UUID="$(cat /proc/sys/kernel/random/uuid)"
  else
    # Fallback: read raw bytes and format as UUID without relying on od word order.
    INSTALL_HEX="$(od -An -N16 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')"
    INSTALL_UUID="$(printf '%s' "$INSTALL_HEX" | sed -E 's/^(.{8})(.{4})(.{4})(.{4})(.{12}).*/\1-\2-\3-\4-\5/')"
  fi

  # Validate invite code: 8 alphanumeric chars
  if echo "$INVITE" | grep -qE '^[A-Za-z0-9]{8}$'; then
    cat > "$ATOMCODE_DIR/pending_invite" <<EOF
invite_code=${INVITE}
install_uuid=${INSTALL_UUID}
attempted_at=$(date +%s)
EOF
  else
    echo "Warning: invalid invite code format, skipping referral" >&2
  fi
fi
# --- end referral handling ---

# --- download ---
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
DEST="$TMP/atomcode${ext}"

# Pick download tool: $_fetch streams a URL to stdout (for the API lookup),
# $_down saves a URL to a file (for the binary).
if command -v curl >/dev/null 2>&1; then
    _fetch="curl -fsSL --connect-timeout 5 --max-time 10"
    _down="curl -fL --progress-bar -o"
elif command -v wget >/dev/null 2>&1; then
    _fetch="wget -qO- --timeout=10 --tries=1"
    _down="wget --show-progress -O"
else
    echo "Error: need curl or wget." >&2
    exit 1
fi

# Try the release's `<asset>.tar.gz` (about a third of the size), leaving the
# unpacked binary in $DEST. Any failure returns non-zero: the archive is only a
# smaller way to the same bytes, and not every target publishes one. Unpacking to
# stdout keeps member names, and so their paths, out of it.
from_archive=""
download_archive() {
    from_archive=""
    command -v tar >/dev/null 2>&1 && command -v gzip >/dev/null 2>&1 || return 1
    $_down "$TMP/archive.tar.gz" "$1.tar.gz" || return 1
    if tar -xzOf "$TMP/archive.tar.gz" > "$DEST" 2>/dev/null && [ -s "$DEST" ]; then
        rm -f "$TMP/archive.tar.gz"
        from_archive=1
        return 0
    fi
    rm -f "$TMP/archive.tar.gz" "$DEST"
    return 1
}

# Download the asset at $1 to $DEST: compressed if possible, else as is. Returns
# the plain download's status, which the Android fallback below reads.
download_asset() {
    if download_archive "$1"; then
        return 0
    fi
    echo "==> No usable compressed download; fetching the uncompressed binary"
    $_down "$DEST" "$1"
}

# Extract a release tag without introducing a Python/jq dependency. Reject
# malformed metadata rather than treating it as a download path.
release_tag() {
    sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' |
        grep -E '^v[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?$' |
        head -n 1 || true  # No matching tag is normal, including under bash pipefail.
}

# --- resolve version ---
# Honor ATOMCODE_VERSION if set; otherwise auto-detect the latest release tag
# from the API, then the published manifest. Never silently pin an old release.
if [ -n "${ATOMCODE_VERSION:-}" ]; then
    VERSION="$ATOMCODE_VERSION"
else
    echo "==> Detecting latest version"
    VERSION=""
    if metadata=$($_fetch "$REPO_LATEST_API"); then
        VERSION=$(printf '%s\n' "$metadata" | release_tag tag_name)
    fi
    if [ -z "$VERSION" ]; then
        echo "==> Release API unavailable; checking release manifest"
        if metadata=$($_fetch "$REPO_LATEST_RELEASE_MANIFEST"); then
            VERSION=$(printf '%s\n' "$metadata" | release_tag version)
        fi
    fi
    if [ -z "$VERSION" ]; then
        echo "==> Release manifest unavailable; checking main manifest"
        if metadata=$($_fetch "$REPO_LATEST_MANIFEST"); then
            VERSION=$(printf '%s\n' "$metadata" | release_tag version)
        fi
    fi
    if [ -z "$VERSION" ]; then
        echo "Error: could not determine the latest release. Retry or set ATOMCODE_VERSION to a release tag." >&2
        exit 1
    fi
fi

BIN_NAME="atomcode-${VERSION}-${os}-${arch}${ext}"
URL="${REPO_BASE}/${VERSION}/${BIN_NAME}"

echo "==> Downloading $BIN_NAME"
echo "    from $URL"
if [ "$os" != "android" ]; then
    download_asset "$URL"
else
    rc=0
    download_asset "$URL" || rc=$?
    # A missing asset is an HTTP error (curl -f exits 22, wget 8) or an HTML page.
    # Anything else — DNS, timeout, reset — is a failed download, not a reason
    # to install the Linux build this platform was moved off (#1800).
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 22 ] && [ "$rc" -ne 8 ]; then
        exit "$rc"
    fi
fi
if [ "$os" = "android" ] && { [ "$rc" -ne 0 ] || head -c 4 "$DEST" | grep -q "<" 2>/dev/null; }; then
    # Releases before the Android build only ship the Linux one; it still runs.
    os="linux"
    BIN_NAME="atomcode-${VERSION}-${os}-${arch}${ext}"
    URL="${REPO_BASE}/${VERSION}/${BIN_NAME}"
    echo "==> No Android build in ${VERSION}; downloading $BIN_NAME instead"
    download_asset "$URL"
fi

# Sanity check: must be a real binary, not an HTML 404 page
if head -c 4 "$DEST" | grep -q "<" 2>/dev/null; then
    echo "Error: download looks like an HTML page, not a binary."
    echo "       The release may not exist for your platform, or the URL is wrong."
    echo "       URL: $URL"
    exit 1
fi

# --- verify the published digest ---
#
# latest.json publishes { version, commit, released_at, binaries: { "<target>":
# { sha256, size } } }. The digest travels over the same channel as the binary,
# so this catches a truncated transfer or a swapped mirror, not a compromised
# release host. A mismatch is fatal.
#
# Prefer the manifest shipped inside THIS release (releases/download/<VERSION>/latest.json):
# the binary and its digest are published together, so a fresh release verifies
# without waiting for main/latest.json to be synced (which can lag behind the
# release). Fall back to the main-branch manifest for older releases that predate
# the per-release asset.
#
# A release without any digest anywhere (an old pinned tag, a skipped target) is
# loud and needs an explicit opt-out rather than a silent unverified install.
target_key="${os}-${arch}"
manifest=$($_fetch "${REPO_BASE}/${VERSION}/latest.json" 2>/dev/null || true)
manifest_version=$(printf '%s\n' "$manifest" | release_tag version)
if [ -z "$manifest_version" ] || [ "$manifest_version" != "$VERSION" ]; then
    manifest=$($_fetch "$REPO_LATEST_MANIFEST" 2>/dev/null || true)
    manifest_version=$(printf '%s\n' "$manifest" | release_tag version)
fi
published_sha=""
published_size=""
if [ -n "$manifest_version" ] && [ "$manifest_version" = "$VERSION" ]; then
    # The manifest may be single-line or pretty-printed (multi-line). Flatten
    # newlines first, then match the target's whole brace block so sha256 and
    # size are found regardless of how the JSON is wrapped.
    manifest_flat=$(printf '%s' "$manifest" | tr -d '\r\n')
    entry=$(printf '%s' "$manifest_flat" | sed -n 's/.*"'"$target_key"'"[[:space:]]*:[[:space:]]*{\([^}]*\)}.*/\1/p' | head -n 1)
    published_sha=$(printf '%s' "$entry" | sed -n 's/.*"sha256"[[:space:]]*:[[:space:]]*"\([0-9a-fA-F]\{64\}\)".*/\1/p')
    # Older manifests only published a digest. When present, size is the
    # unpacked binary's byte count, never the compressed transfer size.
    case "$entry" in
        *'"size"'*)
            published_size=$(printf '%s,' "$entry" | sed -n 's/.*"size"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\)[[:space:]]*,.*/\1/p')
            if [ -z "$published_size" ]; then
                echo "Error: invalid published size for $BIN_NAME." >&2
                exit 1
            fi
            ;;
    esac
fi
digest_dest() {
    # Fed through stdin, not as a filename argument: on MSYS a Windows path with
    # backslashes makes coreutils escape the WHOLE output line with a leading `\`,
    # which would compare against a hash that has one character too many.
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum < "$DEST" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 < "$DEST" | awk '{print $1}'
    fi
}
actual_sha=""
if [ -n "$published_sha" ]; then
    actual_sha=$(digest_dest)
    # The digest is the uncompressed asset's. An archive holding anything else was
    # packed wrong; the asset itself then decides.
    if [ -n "${from_archive:-}" ] && [ -n "$actual_sha" ] && [ "$actual_sha" != "$published_sha" ]; then
        echo "==> Compressed download does not match the published digest; fetching the uncompressed binary"
        $_down "$DEST" "$URL"
        actual_sha=$(digest_dest)
    fi
fi
if [ -n "$published_sha" ] && [ -n "$actual_sha" ]; then
    if [ "$published_sha" != "$actual_sha" ]; then
        echo "Error: $BIN_NAME does not match its published sha256." >&2
        echo "       expected: $published_sha" >&2
        echo "       got:      $actual_sha" >&2
        echo "       The download is not the release; refusing to install." >&2
        exit 1
    fi
elif [ "${ATOMCODE_ALLOW_UNVERIFIED:-}" = "1" ] || [ "${ATOMCODE_ALLOW_UNVERIFIED:-}" = "true" ]; then
    echo "Warning: no published digest for ${VERSION}/${target_key} (or no sha256 tool);" >&2
    echo "         installing unverified because ATOMCODE_ALLOW_UNVERIFIED is set." >&2
else
    echo "Error: no published sha256 for ${VERSION}/${target_key}." >&2
    echo "       Only the latest release carries a manifest; a pinned version has" >&2
    echo "       no digest to check against. Re-run without ATOMCODE_VERSION, or" >&2
    echo "       set ATOMCODE_ALLOW_UNVERIFIED=1 to install unverified." >&2
    exit 1
fi

if [ -n "$published_size" ]; then
    actual_size=$(wc -c < "$DEST" | tr -d '[:space:]')
    if [ "$actual_size" != "$published_size" ]; then
        echo "Error: size mismatch for $BIN_NAME (expected $published_size bytes, got $actual_size)." >&2
        exit 1
    fi
fi
if [ -n "$actual_sha" ]; then
    echo "==> Digest verified: $actual_sha"
fi
chmod +x "$DEST"

# --- install ---
TARGET="$PREFIX/atomcode${ext}"
if [ "$os" = "windows" ]; then
    # No sudo on MSYS/Git-Bash, and PREFIX is the user's own dir. A running atomcode.exe locks
    # the file on NTFS, so `mv` can fail with a lock error — surface a clear hint instead of a
    # raw `set -e` abort (mirrors install.ps1's "close any running atomcode.exe" guidance).
    echo "==> Installing to $TARGET"
    if ! mv "$DEST" "$TARGET"; then
        echo "Error: could not write $TARGET." >&2
        echo "       If atomcode is already running, close it and re-run this installer." >&2
        exit 1
    fi
elif [ -e "$TARGET" ] && [ ! -w "$TARGET" ]; then
    echo "==> Installing to $TARGET (sudo required)"
    sudo mv "$DEST" "$TARGET"
elif [ ! -w "$PREFIX" ]; then
    echo "==> Installing to $TARGET (sudo required)"
    sudo mv "$DEST" "$TARGET"
else
    echo "==> Installing to $TARGET"
    mv "$DEST" "$TARGET"
fi

# --- done ---
echo ""
echo "Installed: $TARGET"
"$TARGET" --version 2>/dev/null || true

if [ "$os" = "windows" ]; then
    echo ""
    echo "Note: installed for this Unix shell (MSYS/MinGW/Git-Bash/Cygwin)."
    echo "      For a system-wide Windows install (cmd / PowerShell PATH), use instead:"
    echo "      powershell -c \"irm https://raw.atomgit.com/atomgit_atomcode/atomcode/raw/main/scripts/install.ps1 | iex\""
fi

case ":$PATH:" in
    *":$PREFIX:"*) ;;
    *)
        # Auto-append PATH export to shell rc file
        LINE="export PATH=\"$PREFIX:\$PATH\""
        RC=""
        if [ -n "${ZSH_VERSION:-}" ] || [ "$(basename "${SHELL:-}")" = "zsh" ]; then
            RC="$HOME/.zshrc"
        elif [ -n "${BASH_VERSION:-}" ] || [ "$(basename "${SHELL:-}")" = "bash" ]; then
            RC="$HOME/.bashrc"
        fi

        if [ -n "$RC" ]; then
            # Match the COMPLETE export line we manage (grep -x = whole line, -F =
            # fixed string), not a bare substring of "$PREFIX". A `grep -qF "$PREFIX"`
            # false-positives when the rc merely MENTIONS the prefix as a substring
            # (e.g. an "AtomCodeBackup" path), silently skipping the real PATH add.
            if [ -f "$RC" ] && grep -qxF "$LINE" "$RC" 2>/dev/null; then
                # Already present, skip
                :
            else
                echo "" >> "$RC"
                echo "# Added by AtomCode installer" >> "$RC"
                echo "$LINE" >> "$RC"
                echo ""
                echo "Added $PREFIX to PATH in $RC"
            fi
            echo ""
            echo "To start using atomcode right now, run:"
            echo ""
            echo "    source $RC"
            echo ""
        else
            echo ""
            echo "Note: $PREFIX is not in your PATH. Add this line to your shell rc:"
            echo "    $LINE"
        fi
        ;;
esac
