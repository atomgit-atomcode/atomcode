#!/usr/bin/env bash
# Run against a dependency-installed upstream checkout using its own generator and client.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cd "${1:?pass the path to the DSH source checkout}"
mkdir -p tmp/atomcode-spike
probe=$(mktemp -d tmp/atomcode-spike/commands.XXXXXX)
config="$probe.config.ts"
trap 'rm -rf "$probe"; rm -f "$config"' EXIT
cp "$here/fixtures/remote-commands.probe.ts" "$probe/remote-commands.spec.ts"
cp "$here/../dsh-spike/vitest.config.ts" "$config"
node --import tsx --input-type=module - "$probe" <<'JS'
import { writeFileSync } from 'node:fs'
import { WorkspaceTypertGenerator } from './packages/typert/generator/src/workspace.ts'
const [artifact] = new WorkspaceTypertGenerator(process.cwd()).generate(['@deepseek-ai/dsh-commands'], ['host'])
writeFileSync(process.argv[2] + '/commands.remote.mjs', artifact.remote.js)
JS
node node_modules/vitest/vitest.mjs run --config "$config" "$probe/remote-commands.spec.ts"
