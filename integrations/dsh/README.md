# DSH P0 standalone tool

The coding runtime mounts the DSH row when the pinned entry exists under the user's product directory at `dsh/runtime/0.2.2-rc.3/lib/main.mjs`. The row launches `node` from PATH and negotiates protocol 1. The P0 bundle provides the stateless `dsh_greet` tool. It does not load user bundles.

## Build and run the acceptance test

Use a disposable checkout of deepseek-harness at commit `39163dd30f`, with its frozen pnpm dependencies installed. Put Node 24.22.3 first in PATH. From the AtomCode worktree, set `DSH_SRC` to the absolute path of that checkout and run:

```sh
test "$(git -C "$DSH_SRC" rev-parse --short=10 HEAD)" = 39163dd30f
mkdir -p "$DSH_SRC/tmp/atomcode-spike"
cp integrations/dsh-spike/*.ts "$DSH_SRC/tmp/atomcode-spike/"
cp -R integrations/dsh/sidecar "$DSH_SRC/tmp/atomcode-spike/"
(
  cd "$DSH_SRC" || exit 1
  node node_modules/vitest/vitest.mjs run --config tmp/atomcode-spike/vitest.config.ts &&
  node node_modules/vite/bin/vite.js build --config tmp/atomcode-spike/vite.sidecar.config.ts
)
export DSH_P0_DIST="$DSH_SRC/tmp/atomcode-spike/dist"
cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only \
  -E 'test(dsh_standalone_tool_runs_and_is_withdrawn_after_process_exit)'
cargo nextest run -p atomcode-capabilities --features dsh --lib \
  -E 'test(nested_cancel_and_disconnect_have_distinct_scopes)'
node --test integrations/dsh/sidecar/rpc.test.mjs
```

The runtime test installs the bundle into a temporary product home, submits a tool call through CodingRuntime, checks the provider's next message and kills that test's child. To exercise a frontend manually, copy the contents of `dist` into the pinned runtime directory of a dedicated test product home and launch the frontend with that home. Both `lib/main.mjs` and its adjacent parent `package.json` are required.
