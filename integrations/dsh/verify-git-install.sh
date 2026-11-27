#!/usr/bin/env bash
# A pinned HTTPS fixture is resolved to a disposable repository by Git itself.
set -euo pipefail
: "${DSH_P0_DIST:?set DSH_P0_DIST to the built runtime directory}"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
repo="$root/source"
profile="$root/profile"
git init -q "$repo"
cat > "$repo/package.json" <<'JSON'
{"name":"dsh-prepare-fixture","version":"1.0.0","scripts":{"prepare":"node prepare.cjs"},"files":["rows.yml","prepared.txt"],"dsh":{"bundle":{"patch":"./rows.yml"}}}
JSON
echo '[]' > "$repo/rows.yml"
echo "require('node:fs').writeFileSync('prepared.txt','prepared by approved Git build')" > "$repo/prepare.cjs"
mkdir -p "$repo/packages/nested"
cat > "$repo/packages/nested/package.json" <<'JSON'
{"name":"dsh-nested-fixture","version":"1.0.0","scripts":{"prepare":"node prepare.cjs"},"dsh":{"bundle":{"patch":"./rows.yml"}}}
JSON
echo '[]' > "$repo/packages/nested/rows.yml"
cp "$repo/prepare.cjs" "$repo/packages/nested/prepare.cjs"
git -C "$repo" add .
git -C "$repo" -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm fixture
commit=$(git -C "$repo" rev-parse HEAD)
url=https://dsh-fixture.invalid/prepare.git
mkdir "$root/bin"
git_bin=$(command -v git)
cat > "$root/bin/git" <<SH
#!/bin/sh
exec "$git_bin" -c "url.file://$repo.insteadOf=$url" "\$@"
SH
chmod +x "$root/bin/git"
export PATH="$root/bin:$PATH"
manager="$DSH_P0_DIST/lib/manage.mjs"
spec="git+$url#$commit"
if node "$manager" install "$profile" "$spec" > "$root/first" 2>&1; then
  echo 'Git build unexpectedly ran without approval' >&2
  exit 1
fi
test ! -e "$profile/node_modules/dsh-prepare-fixture/prepared.txt"
key=$(sed -n 's/^Pending build approvals: //p' "$root/first")
if [[ -z "$key" ]]; then cat "$root/first" >&2; exit 1; fi
node "$manager" install "$profile" "$spec" "$key"
grep -Fx 'prepared by approved Git build' "$profile/node_modules/dsh-prepare-fixture/prepared.txt"
nested="$spec&path:/packages/nested"
install_nested() {
  if [[ -n "${ATOMCODE_BIN:-}" ]]; then
    "$ATOMCODE_BIN" --no-telemetry plugin install "dsh:$nested" "$@"
  else
    if (($#)); then shift; fi
    node "$manager" install "$profile" "$nested" "$@"
  fi
}
if [[ -n "${ATOMCODE_BIN:-}" ]]; then
  export ATOMCODE_HOME="$root/product"
  profile="$ATOMCODE_HOME/dsh/profiles/atomcode"
  pin=$(cat "$(dirname "$0")/runtime-tar.sha256")
  runtime="$ATOMCODE_HOME/dsh/runtime/0.2.2-rc.3/$pin"
  mkdir -p "$runtime"
  for item in lib browser licenses package.json runtime-manifest.json; do cp -R "$DSH_P0_DIST/$item" "$runtime/"; done
fi
if install_nested > "$root/nested-first" 2>&1; then
  echo 'Nested Git build unexpectedly ran without approval' >&2
  exit 1
fi
nested_key=$(sed -n 's/^Pending build approvals: //p' "$root/nested-first")
if [[ "$nested_key" != "dsh-nested-fixture@$nested" ]]; then cat "$root/nested-first" >&2; exit 1; fi
install_nested --approve-build "$nested_key"
grep -Fx 'prepared by approved Git build' "$profile/node_modules/dsh-nested-fixture/prepared.txt"
if [[ -n "${DSH_DAEMON_BIN:-}" ]]; then
  # Use a fresh revision so pnpm cannot reuse the earlier approved build.
  echo 'WebUI build approval fixture' > "$repo/packages/nested/README.md"
  git -C "$repo" add packages/nested/README.md
  git -C "$repo" -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm web-fixture
  web_commit=$(git -C "$repo" rev-parse HEAD)
  DSH_NESTED_FIXTURE_SPEC="git+$url#$web_commit&path:/packages/nested" node "$(dirname "$0")/../../webui/scripts/dsh-management-e2e.mjs"
fi
