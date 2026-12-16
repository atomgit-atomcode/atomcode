#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || -z "$1" ]]; then
  echo "Usage: $0 OUTPUT_DIRECTORY" >&2
  exit 2
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
pin=3c8592f5417a5cb74e52832ac656260f3a3b58ee
source_repo="${DSH_SOURCE_REPO:-https://github.com/deepseek-ai/deepseek-harness.git}"
if [[ "$(node --version)" != v24.22.3 ]]; then
  echo "Put Node 24.22.3 first on PATH to build the pinned DSH runtime." >&2
  exit 1
fi
# Upstream's postinstall installs worktree-local hooks and fails midway on older Git.
git_version="$(git --version | awk '{print $3}')"
IFS=. read -r git_major git_minor _ <<< "$git_version"
if (( git_major < 2 || (git_major == 2 && git_minor < 26) )); then
  echo "Put Git 2.26 or newer first on PATH to build the pinned DSH runtime (found $git_version at $(command -v git))." >&2
  exit 1
fi
mkdir -p "$1"
output="$(cd "$1" && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
git init -q "$scratch"
git -C "$scratch" fetch --depth 1 "$source_repo" "$pin"
git -C "$scratch" checkout --quiet --detach "$pin"
(
  cd "$scratch"
  required="$(node -p 'require("./package.json").packageManager')"
  if [[ "pnpm@$(pnpm --version)" != "$required" ]]; then
    echo "Install $required to build the pinned DSH runtime." >&2
    exit 1
  fi
  pnpm install --frozen-lockfile
  build=tmp/atomcode-spike
  mkdir -p "$build/sidecar"
  cp "$root"/integrations/dsh-spike/*.ts "$build/"
  cp "$root"/integrations/dsh/sidecar/*.mjs "$build/sidecar/"
  node --test "$root/integrations/dsh/sidecar/rpc.test.mjs"
  node node_modules/vitest/vitest.mjs run --config "$build/vitest.config.ts"
  for mode in production manager; do
    node node_modules/vite/bin/vite.js build --config "$build/vite.sidecar.config.ts" --mode "$mode"
  done
  node "$root/integrations/dsh/browser/build.mjs" "$PWD" "$PWD/$build/dist/browser"
  node "$root/integrations/dsh/verify-credentials.mjs" "$PWD/$build/dist/lib/main.mjs"
)
python3 "$root/integrations/dsh/package-runtime.py" "$scratch" "$pin" "$output"
echo "Verified release archive: $output/dsh-runtime.tar.gz"
