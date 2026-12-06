#!/usr/bin/env bash
# 为设备构建 lupa（Python ↔ Lua 桥接）的 wheel。
#
# 为什么不能直接 `pip install lupa`：PyPI 上只有 manylinux 的 aarch64 轮子，那些链的是
# glibc，设备上没有；Chaquopy 的 Android 轮子仓库里有 numpy 但没有 lupa。设备上自己编也
# 不行——没有系统 C 头文件。所以只能对着同一套 CPython 交叉编译。
#
# lupa 的 sdist 自带 Lua 源码（`third-party/lua54/`）和已生成好的 Cython C 文件
# （`lupa/lua54.c`），所以既不需要联网取 Lua，也不需要 Cython：一个翻译单元 + Lua 核心
# 一起编成 `lupa/lua54.so` 即可。这正是它比 numpy 好办的地方。
#
# 输出：dist/lupa-<version>-cp312-cp312-linux_aarch64.whl
#
# 装到设备（平台标签必须显式给，pip 推不出 Android）：
#   python3 -m pip install --platform linux_aarch64 --only-binary=:all: \
#     --no-deps --target $HOME/python-packages /path/to/lupa-….whl
#
# 需要：NDK clang，以及 `dist/cpython-<ver>-arm64/include/python3.12`（仓库里已有的
# cpython 产物），即 scripts/build-android.sh 产出的那套前缀。
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
OUT=$REPO/dist
NDK=${ANDROID_NDK_HOME:-$REPO/.android-sdk/ndk/26.1.10909125}
HOST_TAG=windows-x86_64
case "$(uname -s)" in
  Linux*) HOST_TAG=linux-x86_64 ;;
  Darwin*) HOST_TAG=darwin-x86_64 ;;
esac
CC=${CC:-$NDK/toolchains/llvm/prebuilt/$HOST_TAG/bin/aarch64-linux-android26-clang}
PYINC=${PYINC:-$(ls -d "$OUT"/cpython-*-arm64/include/python3.12 2>/dev/null | head -1 || true)}

SOURCE=${1:-}
if [ -z "$SOURCE" ]; then
  SOURCE=$(ls -1 "$REPO"/lupa-*.tar.gz 2>/dev/null | head -1 || true)
fi
# The sdist the build needs lives on PyPI; a host that cannot reach it should not
# need a human to fetch it by hand. `LUPA_VERSION` picks the version,
# `LUPA_SDIST_URL` forces one direct link, `LUPA_MIRRORS` replaces the fallbacks.
#
# Deliberately NOT `pip download --no-binary`: that asks pip to *build* a wheel
# (prepare build dependencies) and this host hangs there, which is what made the
# whole script need a hand-fed tarball. Only the bytes are wanted.
#
# The mirrors' JSON API answers, but the sdist link it returns still points at
# `files.pythonhosted.org` — useless precisely when PyPI is what is unreachable.
# What does work is the mirror's own copy at the same path, so the path is looked
# up once and then offered to each host in turn.
LUPA_VERSION=${LUPA_VERSION:-2.8}
LUPA_MIRRORS=${LUPA_MIRRORS:-"https://pypi.tuna.tsinghua.edu.cn https://mirrors.aliyun.com/pypi"}
# The sdist digest PyPI's own index publishes for 2.8 (from its JSON API,
# 2026-12-06). The mirrors carry the same file, so one pin covers every source
# this script tries. A version override must bring its own reviewed digest: a
# digest that travels with a compromised mirror is worth nothing.
LUPA_PINNED_SHA256=${LUPA_PINNED_SHA256:-}
if [ "$LUPA_VERSION" = "2.8" ] && [ -z "$LUPA_PINNED_SHA256" ]; then
  LUPA_PINNED_SHA256="d8022641b9ec8ecf2c5ecbe9f47e5a70e0b87c4b5ae921b92cb02a638e0acd08"
fi
SDIST_CACHE="$OUT/lupa-sdist"

# Prints candidate download URLs, best first. The path comes from the PyPI JSON
# API; when that is unreachable, the mirror's simple index is parsed instead so
# at least one host can still be asked.
sdist_candidates() {
  python3 - "$LUPA_VERSION" ${LUPA_MIRRORS} <<'PY'
import json, re, sys, urllib.request

version, mirrors = sys.argv[1], sys.argv[2:]


def fetch(url):
    with urllib.request.urlopen(url, timeout=30) as fh:
        return fh.read().decode("utf-8", "replace")


def path_of(url):
    rest = url.split("://", 1)[-1]
    _, _, tail = rest.partition("/")
    return "/" + tail


path = None
try:
    for entry in json.loads(fetch(f"https://pypi.org/pypi/lupa/{version}/json")).get("urls", []):
        if entry.get("packagetype") == "sdist":
            path = path_of(entry["url"])
            break
except Exception:
    pass

if path is None:
    pattern = re.compile(r'href="([^"#]*lupa-%s\.tar\.gz)' % re.escape(version))
    for mirror in mirrors:
        try:
            match = pattern.search(fetch(mirror.rstrip("/") + "/simple/lupa/"))
        except Exception:
            continue
        if match:
            path = path_of(match.group(1)) if "://" in match.group(1) else "/" + match.group(1).lstrip("/")
            break

if path is None:
    sys.exit(1)

print("https://files.pythonhosted.org" + path)
for mirror in mirrors:
    print(mirror.rstrip("/") + path)
PY
}

download_sdist() {
  if [ -z "$LUPA_PINNED_SHA256" ]; then
    echo "error: no digest pinned for lupa $LUPA_VERSION — set LUPA_PINNED_SHA256 after reviewing the release" >&2
    return 1
  fi
  rm -rf "$SDIST_CACHE"
  mkdir -p "$SDIST_CACHE"
  local urls="" url
  if [ -n "${LUPA_SDIST_URL:-}" ]; then
    urls=$LUPA_SDIST_URL
  else
    echo "→ 查 lupa $LUPA_VERSION 的源码包地址" >&2
    urls=$(sdist_candidates) || true
  fi
  if [ -z "$urls" ]; then
    echo "  （连索引都查不到；用 LUPA_SDIST_URL=<直链> 指定一个可用的源）" >&2
    return 1
  fi
  for url in $urls; do
    echo "→ 尝试 $url" >&2
    if curl -fsSL --retry 2 --connect-timeout 20 \
        -o "$SDIST_CACHE/lupa-$LUPA_VERSION.tar.gz" "$url"; then
      # Every source is checked against the same pin: a mirror that serves a
      # different file (or a truncated one) must not become the build input.
      got=$(sha256sum "$SDIST_CACHE/lupa-$LUPA_VERSION.tar.gz" | cut -d' ' -f1)
      if [ "$got" != "$(printf '%s' "$LUPA_PINNED_SHA256" | tr 'A-F' 'a-f')" ]; then
        echo "  sha256 mismatch (got $got), trying the next source" >&2
        rm -f "$SDIST_CACHE/lupa-$LUPA_VERSION.tar.gz"
        continue
      fi
      echo "$SDIST_CACHE/lupa-$LUPA_VERSION.tar.gz"
      return 0
    fi
  done
  return 1
}
if [ -z "$SOURCE" ] || [ ! -f "$SOURCE" ]; then
  SOURCE=$(download_sdist) || true
else
  # A hand-fed tarball is checked too when a digest is pinned: the build input
  # should be the release, not "a file that happens to be here".
  if [ -z "$LUPA_PINNED_SHA256" ]; then
    echo "error: no digest pinned for lupa $LUPA_VERSION — set LUPA_PINNED_SHA256 after reviewing the release" >&2
    exit 1
  fi
  got=$(sha256sum "$SOURCE" | cut -d' ' -f1)
  if [ "$got" != "$(printf '%s' "$LUPA_PINNED_SHA256" | tr 'A-F' 'a-f')" ]; then
    echo "error: $SOURCE sha256 mismatch (expected $LUPA_PINNED_SHA256, got $got)" >&2
    exit 1
  fi
fi
if [ -z "$SOURCE" ] || [ ! -f "$SOURCE" ]; then
  echo "usage: $0 <lupa-sdist.tar.gz>" >&2
  echo "  (也可以不传：脚本会从 PyPI 取 lupa $LUPA_VERSION，取不到就按同样路径改走镜像)" >&2
  exit 2
fi
if [ -z "${PYINC:-}" ] || [ ! -f "$PYINC/Python.h" ]; then
  echo "error: 找不到 CPython 头文件（PYINC=$PYINC）" >&2
  echo "  先产出 dist/cpython-*-arm64（scripts/build-android.sh）" >&2
  exit 2
fi
for tool in "$CC"; do
  [ -x "$tool" ] || { echo "error: 找不到编译器 $tool" >&2; exit 2; }
done

WORK=$OUT/lupa-build
rm -rf "$WORK"
mkdir -p "$WORK"
tar -C "$WORK" -xzf "$SOURCE"
SRC=$(ls -d "$WORK"/lupa-*/ | head -1)
cd "$SRC"

VERSION=$(python3 -c 'import re;print(re.search(r"__version__\s*=\s*[\"\x27]([^\"\x27]+)",open("lupa/version.py").read()).group(1))')
echo "→ lupa $VERSION"

LUA=third-party/lua54
[ -f "$LUA/lapi.c" ] || { echo "error: sdist 里没有 $LUA（Lua 源码）" >&2; exit 2; }

# Lua 核心的对象清单直接取它自己的 Makefile，避免手抄漏文件。
LUA_SRCS=$(python3 - "$LUA/Makefile" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
names, keep = [], False
for line in text.splitlines():
    line = line.split('#', 1)[0].rstrip()
    if not line.strip():
        continue
    m = re.match(r'(CORE|AUX|LIB)_O\s*=(.*)', line)
    if m:
        names += m.group(2).replace('\\', '').split()
        keep = line.endswith('\\')
    elif keep and line.startswith((' ', '\t')):
        names += line.replace('\\', '').split()
        keep = line.endswith('\\')
    else:
        keep = False
print(' '.join(n[:-2] + '.c' for n in names if n.endswith('.o')))
PY
)
COUNT=$(printf '%s\n' $LUA_SRCS | wc -l)
echo "→ 编译 lupa/lua54 + $COUNT 个 Lua 源文件"

# LUA_USE_POSIX 让 os.time/os.date 走 POSIX 实现；不定义 LUA_USE_LINUX，它会连带
# 要求 readline（设备上没有）。
#
# `-lm` 不能省：Lua 的 `lmathlib.c` 用 `pow`，它只住在 libm 里。构建机上宿主把
# libm 并进了 libc，所以漏掉这一行照样编得过；到了 bionic 上就是
# `dlopen failed: cannot locate symbol "pow"`（真机上踩到过一次）。
"$CC" -shared -fPIC -O2 -DLUA_USE_POSIX \
  -I"$PYINC" -I"$LUA" \
  -o lua54.cpython-312.so \
  lupa/lua54.c $(for f in $LUA_SRCS; do printf '%s/%s ' "$LUA" "$f"; done) \
  -lm \
  -Wl,-soname,lua54.cpython-312.so

echo "→ 组装 wheel"
rm -rf wheel
mkdir -p wheel/lupa
# 只要运行时要的东西：模块初始化脚本、版本、以及编好的扩展。.pyx/.pxi 是构建输入。
cp lupa/__init__.py lupa/version.py wheel/lupa/
cp lua54.cpython-312.so wheel/lupa/
DIST="lupa-$VERSION.dist-info"
mkdir -p "wheel/$DIST"
printf 'Metadata-Version: 2.1\nName: lupa\nVersion: %s\nSummary: Python wrapper around Lua and LuaJIT.\nRequires-Python: >=3.8\n' \
  "$VERSION" > "wheel/$DIST/METADATA"
# 标签决定 pip 是否接受：cp312 对上运行时 ABI，linux_aarch64 是安装时要求的平台。
printf 'Wheel-Version: 1.0\nGenerator: atomcode-android\nRoot-Is-Purelib: false\nTag: cp312-cp312-linux_aarch64\n' \
  > "wheel/$DIST/WHEEL"
python3 - "$VERSION" <<'PY'
import base64, hashlib, os, sys, zipfile
version = sys.argv[1]
root, dist = "wheel", f"lupa-{version}.dist-info"
names = []
for base, _dirs, files in os.walk(root):
    for name in files:
        names.append(os.path.relpath(os.path.join(base, name), root))
records = []
for rel in names:
    data = open(os.path.join(root, rel), "rb").read()
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    records.append(f"{rel},sha256={digest},{len(data)}")
records.append(f"{dist}/RECORD,,")
open(os.path.join(root, dist, "RECORD"), "w").write("\n".join(records) + "\n")
out = f"lupa-{version}-cp312-cp312-linux_aarch64.whl"
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
    for rel in names + [f"{dist}/RECORD"]:
        zf.write(os.path.join(root, rel), rel)
print("   ", out, os.path.getsize(out), "bytes")
PY

mkdir -p "$OUT"
cp "$(ls lupa-*.whl | head -1)" "$OUT/"
echo "→ $OUT/$(ls lupa-*.whl | head -1)"