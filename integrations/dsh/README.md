# DSH plugin integration

Each coding runtime mounts one DSH host. It stays dormant while both the pinned entry and the required-policy ledger are absent. On startup, at a model step, or on browser discovery, it checks for the pinned entry under the user's product directory at `dsh/runtime/0.3.0-rc.2/<payload-sha256>/lib/main.mjs`. When activated, the host launches `node` from PATH and negotiates protocol 1. The built-in profile provides the stateless `dsh_greet` tool. Selected bundles with current content approval add their admitted Cordis rows.

## Build and run the acceptance test

Use a disposable checkout of deepseek-harness at commit `3c8592f541`, with its frozen pnpm dependencies installed. Put Node 24.22.3 first in PATH. From the AtomCode worktree, set `DSH_SRC` to the absolute path of that checkout and run:

```sh
test "$(git -C "$DSH_SRC" rev-parse --short=10 HEAD)" = 3c8592f541
bash integrations/dsh/verify-remote-commands.sh "$DSH_SRC"
mkdir -p "$DSH_SRC/tmp/atomcode-spike"
cp integrations/dsh-spike/*.ts "$DSH_SRC/tmp/atomcode-spike/"
cp -R integrations/dsh/sidecar "$DSH_SRC/tmp/atomcode-spike/"
(
  cd "$DSH_SRC" || exit 1
  node node_modules/vitest/vitest.mjs run --config tmp/atomcode-spike/vitest.config.ts &&
  node node_modules/vite/bin/vite.js build --config tmp/atomcode-spike/vite.sidecar.config.ts &&
  for mode in manager approval-test instructions-test-plugin drive-test-plugin; do
    node node_modules/vite/bin/vite.js build --mode "$mode" --config tmp/atomcode-spike/vite.sidecar.config.ts || exit 1
  done
)
export DSH_P0_DIST="$DSH_SRC/tmp/atomcode-spike/dist"
node integrations/dsh/browser/build.mjs "$DSH_SRC" "$DSH_P0_DIST/browser"
cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only \
  -E 'test(dsh_standalone_tool_runs_and_is_withdrawn_after_process_exit)'
cargo nextest run -p atomcode-capabilities --features dsh --lib \
  -E 'test(nested_cancel_and_disconnect_have_distinct_scopes)'
node --test integrations/dsh/sidecar/rpc.test.mjs
```

The runtime test installs the bundle into a temporary product home, submits a tool call through CodingRuntime, checks the provider's next message and kills that test's child. To exercise a frontend manually, copy the contents of `dist` into the pinned runtime directory of a dedicated test product home and launch the frontend with that home. Both `lib/main.mjs` and its adjacent parent `package.json` are required.

## Pinned runtime artifact

The pinned compatibility job packages the two Node
entry points, the browser assets, the runtime package manifest and upstream notices. The workflow
artifact contains `dsh-runtime.tar.gz` and its SHA-256 checksum. The archive includes
`runtime-manifest.json` with the DSH version, source commit, pnpm lockfile digest and the digest of
each payload file. The final browser test runs from the unpacked archive before upload. The packager checks the uncompressed tar against the reviewed product pin in `runtime-tar.sha256` before writing the distribution. This digest survives changes in gzip encoding. Latest and preview builds stay
out of this distribution path.

After an AtomCode upgrade, select **Install DSH runtime** in WebUI plugin settings or run `atomcode plugin install-dsh-runtime` if the plugin list reports a missing pinned runtime. This installs the current archive while preserving the package profile, trust decisions and cached older versions. Listing plugins requires no download. Uninstall can fetch the current manager directly.

For the internal release, put Git 2.26 or newer, Node 24.22.3 and the upstream-pinned pnpm on PATH, then run `scripts/build-dsh-runtime.sh "$output_dir"`. It checks out the locked commit in a temporary directory, installs frozen dependencies, and runs the sidecar RPC and upstream source compatibility tests before building either sidecar entry point or the browser assets. A failed assertion stops packaging. The source suite skips cases whose fixtures are absent, including installed plugins, the native storage socket and the AtomCode executable. Run those integration checks with their fixtures for release acceptance. The packager verifies the resulting tar payload against the pinned digest. Set `DSH_SOURCE_REPO` to the absolute path or URL of a trusted Git mirror to source the same commit internally.

To reproduce the packaging step after building the pinned checkout, run
`python3 integrations/dsh/package-runtime.py "$DSH_SRC" 3c8592f5417a5cb74e52832ac656260f3a3b58ee "$output_dir"`.
The archive must satisfy the CLI’s compressed and decoded size limits and its built-in digest.

The runtime is not uploaded with each AtomCode release. It is published once per pin to the
`atomgit_atomcode/dsh-runtime` repository, as the `dsh-runtime.tar.gz` asset of the release tagged
`<runtime-version>-<first 12 hex digits of runtime-tar.sha256>` (for example `0.3.0-rc.2-7fba63f9cadd`).
Every build carrying that pin, development builds included, downloads the same asset; set
`ATOMCODE_DSH_RUNTIME_BASE` to point the CLI at another mirror with the same `<tag>/dsh-runtime.tar.gz`
layout. This variable is separate from `ATOMCODE_UPDATE_DOWNLOAD_BASE`, so self-update is unaffected.
The first explicit DSH install or marketplace lookup downloads that asset and verifies the
compiled-in tar digest before extracting. The per-digest directory is published by rename under a
cross-process lock. Existing profiles and approvals stay in the product home across payload changes.
Plain plugin inventory and native-only startup do not download the asset. To run the mirror
acceptance test, set `DSH_RUNTIME_ARCHIVE` to the built archive and run
`python3 integrations/dsh/verify-first-use.py`.

When `runtime-tar.sha256` or `runtime-version` changes, publish the new archive before releasing a
binary that carries it. `bash scripts/check-dsh-runtime-published.sh` downloads the asset exactly as
the CLI does and checks it against the pin; it prints the tag to publish when the asset is missing.
The macOS, Linux-native and macOS-to-Linux/Windows binary release scripts run this check before
building and stop when it fails. Releases made before the runtime moved still download from
`v<version>/dsh-runtime.tar.gz` under the AtomCode releases; keep those assets.

A plugin can delete a regular file through `ctx.fs.deleteFile(target, expected, signal)`.
The native approval names the target and the delete intent. Each deletion needs an explicit
answer, including in Auto mode. A versioned request fails with `FS_STALE_VERSION` when the
reviewed file changes. The returned `before` is null when a reviewed text basis is unavailable.
If a result policy withholds the receipt, inspect the file before retrying.


`ctx.fs.moveFile(source, destination, options, signal)` sends both paths through their
native write policies. The source review identifies the destination and proposed content.
The destination can require a new file, require an observed version, or permit overwrite.
If the destination is published and the source cannot be removed, inspect `sourceDeleted`
and `sourceFailure` on the successful receipt. A withheld receipt requires checking both paths.

A plugin can use `await ctx.fs.watch(target, changed, signal)` during a live
operation. A subscription observes a file in an existing parent directory or a
directory's direct entries. The signal cancels setup. Await the returned close
function to release the subscription. Changes in a burst may coalesce. Both
registration and notification pass the native `read_file` policies. A callback
that needs content reads it through the filesystem service in its own listener
scope. Revoking trust or retiring the shadow closes its watches.

### Batch shell commands

During a live plugin operation, use `ctx.shell.resolve` and pass the resulting spec
to `ctx.shell.execute`. The native Bash tool reviews the command, optional stdin and
explicit environment in the agent's current working directory. Each execution needs
its own approval, including in Auto mode. Native credential policy also applies.
The child inherits only host path, home, temporary directory, locale and platform settings.
An explicit sandbox policy or alternate working directory fails before execution.

Output becomes readable after exit and result-policy approval. A withheld result
can follow a successful filesystem change, so inspect the affected files before
retrying. After `kill()`, await `result()` for the native cancellation outcome.
A pending approval is withdrawn. For a running local batch, the host waits for
the managed process group (or Windows job) to empty. If the host cannot
observe termination it reports an error. A child that starts a new POSIX
session can escape that group. Normal exits may leave background work running.
When a stream exceeds its retained tail, a released result can include a
`spillPath` with the original bytes. The host reviews the entire candidate
before publishing a file. Its raw limit is 64 MiB per stream, with a shared
64 MiB budget for the encoded overflow content presented to result policies.
If a stream exceeds either budget or a file cannot be created, its byte count
and truncated tail remain available. Shadow retirement removes its output
directory. The default CodingRuntime advertises `shell.batch`. While a command is
running, a plugin should await `result()` before reading its output. A plugin
that waits for an output marker before letting the command finish needs live
output support; that interaction is currently unavailable in the default profile.

## Optional-host failure regression

With Node on PATH, run the failure-path test from the AtomCode worktree. It
uses a fixture shipped in this repository and needs no installed DSH bundle.

```sh
cargo nextest run -p atomcode-coding --test runtime_criteria \
  -E 'test(unavailable_dsh_does_not_prevent_native_start_or_model_requests)'
```

The fixture rejects or stalls initialization, or exits, rejects, or stalls
during step selection. In each case two model requests retain native tools
and omit the fixture tool. Initialization has a ten-second deadline and step
selection has a two-second deadline. A failed optional host records its
reason in the runtime log and the `describe_self` operations topic.

## Verify published bundles with the DSH Loader

The installed-profile probe reads two independently published npm packages.
Use a disposable directory to keep their dependency graph out of AtomCode.
With Node 24 and pnpm on PATH, prepare the profile before running the Vitest
command above:

```sh
export DSH_INSTALLED_PROFILE="$(mktemp -d)"
(
  cd "$DSH_INSTALLED_PROFILE" || exit 1
  echo '{"private":true}' > package.json
  echo 'autoInstallPeers: false' > pnpm-workspace.yaml
  pnpm add --ignore-scripts --save-exact dsh-integrations-plugin@0.3.1 dsh-devkit-plugin@0.3.0
)
```

The test explicitly executes these package versions in a temporary Cordis
context. It checks that the integrations fiber becomes active, the devkit
fiber awaits missing services, and deselecting both removes their Loader
entries while retaining the host rows. Without the environment variable
Vitest skips this external-package test.

## Inspect and approve installed package content

For bundles already selected in the AtomCode DSH profile, `atomcode plugin list`
shows the current content approval. To approve local Node execution of a
selected package, use `atomcode plugin trust dsh:<npm-name>`. Revoke the
record with `atomcode plugin untrust dsh:<npm-name>`. Scoped names work,
for example `dsh:@scope/package`. These commands read the profile without
importing any plugin. The digest includes the package tree, resolved declared
dependency edges and bytes, and the user profile patch when present. Installing an unrelated package preserves existing approvals. An approval created with the earlier whole-lockfile digest needs one explicit renewal. CodingRuntime checks the digest on every sidecar launch and sends the selected,
approved bundle names to the sidecar. The sidecar reads their bundle layers,
checks DSH requirements and mounts admitted rows with Cordis. Its handshake
reports rejected bundles and the actual state of each plugin row. Profile changes retire loaded trusted sidecars. The same runtime rechecks the profile and reconnects at a subsequent step, with a bounded retry interval.

With the normal bundle built as above, verify import and prompt injection
before approval, after approval, and after modifying the installed module:

```sh
DSH_P0_DIST="$DSH_SRC/tmp/atomcode-spike/dist" cargo nextest run -p atomcode-coding \
  --test runtime_criteria --run-ignored only -E 'test(dsh_runtime_only_imports_the_approved_bundle_contents)'
```

## Approval through CodingRuntime

The approval fixture mounts a DSH pre-execute hook that asks for consent.
Its execution wrapper records each dispatch in the test's temporary product
home. The attended runtime test declines one call, approves another and checks
the number of questions, tool results and actual dispatches.

```sh
cp integrations/dsh-spike/*.ts "$DSH_SRC/tmp/atomcode-spike/"
cp -R integrations/dsh/sidecar "$DSH_SRC/tmp/atomcode-spike/"
(cd "$DSH_SRC" && node node_modules/vite/bin/vite.js build --mode approval-test --config tmp/atomcode-spike/vite.sidecar.config.ts)
DSH_APPROVAL_DIST="$DSH_SRC/tmp/atomcode-spike/dist-approval" \
  cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only \
  -E 'test(dsh_ask_routes_once_and_refusal_never_dispatches)'
```

## Install and remove a DSH npm bundle

Place the built `dist` contents in the pinned runtime directory. Installations
use the upstream DSH plugin-manager and pnpm from PATH. The manager owns a
separate Cordis context with no user Loader rows. Install selects the package
in the AtomCode profile. Content approval is a separate user action.

```sh
atomcode plugin install dsh:dsh-integrations-plugin@0.3.1
atomcode plugin list
atomcode plugin trust dsh:dsh-integrations-plugin
atomcode plugin uninstall dsh:dsh-integrations-plugin
```

The CLI accepts public npm specs and Git HTTPS sources pinned to a full commit SHA.
If a Git package needs a prepare script, the first install reports its pending build key.
After reviewing the source at that commit, repeat the install with
`--approve-build '<exact key>'`. Run `bash integrations/dsh/verify-git-install.sh`
with the same bundle and binary as the registry test to exercise both outcomes. Set
`DSH_DAEMON_BIN` as well to submit the approval key in Chrome. The browser
test installs a fresh Git revision, checks the generated file, and confirms
the package still requires separate version trust.
pnpm's DSH
profile lockfile and package manifest record the resolved dependency. A
successful uninstall revokes the bundle's saved approval.

To repeat the registry test in a temporary product home, set `DSH_P0_DIST`
and `ATOMCODE_BIN` to absolute paths, put Node 24 and pnpm on PATH, and run
`bash integrations/dsh/verify-install.sh`. The final assertions check both
the DSH profile and the absence of the previous trust record.

The TUI accepts `/plugin install dsh:<npm-spec>`. Open `/plugin` to see
installed bundles under `DSH/npm`, inspect their approval status, trust or
revoke their current content, or uninstall them. Scope is the user profile.

If a bundle shows `rejected` after it registered an approval or result-handling
policy, native tool calls covered by that policy stay blocked. The error names
the bundle. Restore a trusted, compatible version that provides the policy,
or revoke the bundle’s trust in `/plugin` if you intend to remove that protection.

To inspect a DSH format-1 index, run
`atomcode plugin marketplace dsh-index <https-url-or-file-url>`.
The TUI command `/plugin marketplace dsh-index <url>` displays exact install commands. The WebUI settings dialog accepts HTTPS indexes and lets the user select a version, review the registry or Git commit, then install.
The manager uses the pinned upstream parser and prints the validated versions,
engine ranges and npm or Git sources. Reading an index does not install its entries.

## Browser card contract

With `DSH_SRC` set to the pinned source checkout and `DSH_INSTALLED_PROFILE`
containing `dsh-devkit-plugin@0.3.0`, run `node webui/scripts/dsh-card-e2e.mjs`
after installing the WebUI dependencies. `DSH_BROWSER` selects the Chrome
executable. The probe uses the WebUI Preact host component, an opaque iframe,
DSH's React and StateDot, and the original published client module. Playwright
expands its checks card, switches to another session and call, and checks the
arguments and result again. For the published turn footer, it expands five checks,
reloads the page and verifies that the footer still identifies the original call. It supplies the module and call data locally.
The iframe provides the upstream DSH locale registry, its common and settings dictionaries, and slot translations. Changing the WebUI language rebuilds plugin views in that language; transient iframe state resets. The check switches a translated contributor between Chinese and English. To also check which browser services the original pet still needs, set `DSH_PET_PROFILE` to a profile containing `dsh-pet@0.4.9`.

Run `bash integrations/dsh/verify-remote-commands.sh "$DSH_SRC"` with Node 24
and the upstream workspace dependencies installed to check the browser command
contract. The probe generates the command descriptors from that checkout and
mounts them in its Cordis client. A test transport captures the session ID,
command line and attachments, and observes cancellation while another session
lists commands. This checks the upstream client contract independently of the
AtomCode daemon and the browser plugin host.

The authenticated daemon command catalog includes the publisher's optional
`definitionId` and `acceptsAttachments` alongside the input hint and live
instance handle. A non-interactive POST to `/live/plugin-commands` can request
`receipt: true` to receive the committed `{commandId, result}`. A handler's
error outcome carries that same ID. A stale session or instance fails the
request before dispatch. Existing text clients retain their response format.
An idle standalone chat refreshes its open command catalog with a GET to
`/live/plugin-commands` carrying `target=chat`, `session_id` and the
`menu_id` returned when it opened the menu. A successful read leaves the
menu available for execution. A foreign session, claimed menu or expired ID
returns HTTP 409. If the user dismisses and reopens the menu while its first
allocation is in flight, the browser receives and releases the old ID before
requesting the replacement for that session.
The WebUI composer can send pasted images with a command whose catalog entry
allows attachments. The authenticated API also accepts an ordered
`submittedAttachments` array of inline images and file receipt IDs. The
upstream command executor admits the batch using the configured DSH attachment
store and resolves each file receipt against the invoking agent. The default
bridge does not supply an attachment store or issue upload receipts. The
runtime fixture covers a plugin-supplied store and resolver, including denial
of a receipt from another session.

A single-package iframe uses the pinned upstream connection and API
gateway for `ctx.remote.commands.list(sessionId)` and `execute(sessionId, line,
submittedAttachments, signal)`. The parent binds the package, digest, session
and sidecar generation to the frame's message port. Rust checks current trust,
browser module membership, the visible catalog and the exact command instance.
Aborting an invocation cancels that request at the sidecar.
The gateway’s `$events` stream delivers `commands/change` to
`ctx.remote.$on` when Rust publishes a new lead command catalog. Frames in
one session can share the wait. Each reader rechecks its own package binding
before receiving a revision. A listener can then call `commands.list` to
read the current descriptors. Other forwarded events and shared multi-package iframe command calls remain pending.

The WebUI hosts session-scoped `conversation.input.overlay` contributions at
the top edge of the composer. The browser test builds the selected upstream
checkout's `PopupSelectController` and `PopupSelectView` into a test plugin
and checks filtering, selection and outside dismissal. It opens that controller
directly. Chrome can block automatic focus when a popup opens in the isolated
frame. The test enters the query directly in the popup's search field.
For a host command decorated with `commandUi.decorate` and `popupSelect`, select
the command in the native slash menu and submit the bare token. The selected
package opens the upstream popup. Successful selection consumes the original
draft. Editing the draft closes the picker. An argument following the command
continues through the host command handler. If all winning shell overlays of the command owner occupy one consecutive
group, they share one sandboxed document. The popup opens in that document
at the composer's position. Its callbacks can use the module state populated
by the mounted shell components. This frame receives no session history.
Other owners retain their original overlay stacking positions. Settings
views, tool cards, client-only commands and action decorations have separate
integration requirements.

The authenticated WebUI host can read the current lead’s DSH history through
`POST /plugins/dsh/browser/session`. A page is cut at the requested inclusive
sequence. A follower first yields a snapshot and then later events. Both
require the session, sidecar generation and trusted package digest. The host
derives the DSH session address. Only the selected command frame can follow its bound session after the parent validates the command instance. The sidecar waits for Rust to confirm pending plugin facts
before releasing a captured page or frame.

When several browser modules register the same tool card, a matching package name
and digest in the tool's presentation receipt selects its renderer. Calls without
a matching revision use the first registered renderer and withhold receipt metadata.

The `p4-web-routes` Vitest probe exercises the upstream HTTP contract on
loopback. Two isolated hosts register the same prefix. The probe checks POST
dispatch and that aborting an event stream closes the handler response.
Upstream `readResource()` returns 404 for these handler routes. AtomCode runs
the selected Node handler on a private in-memory connection.

The sidecar route adapter runs a Node HTTP handler over an in-memory stream
pair. The Cordis contract probe `p4-sidecar-routes` registers identical route
paths from two plugins and unloads one of them while the other keeps serving.
Run `node --test integrations/dsh/sidecar/*.test.mjs` with Node 24 to exercise
binary replies, cancellation, resource routes and interrupted handlers. Set
`DSH_PET_SOURCE` to a checkout of the dsh-pet repository to include the
original plugin's POST body reader and byte-range file responder.

The WebUI mounts root-scoped `shell.overlay` entries over the active shell.
Each iframe uses the viewport for fixed positioning and reports occupied DOM
rectangles so the surrounding chat remains clickable. Purely decorative
entries with pointer events disabled pass clicks through. Mixed entries use
rectangular hit regions, including transparent pixels inside those rectangles.
The native decision card and modal dialogs take precedence. The Chrome probe
exercises movement, pointer capture, window resizing, and replacement of a
same-id overlay after its owning package leaves the catalog.

In a single-package plugin view, `fetch('/plugin/path', init)` sends the
method, safe HTTP headers and optional body to that package's registered route.
The parent binds the authenticated daemon request to the displayed session,
sidecar generation, package and approved digest. Each response streams over
stdio with acknowledgments. Dropping the consumer cancels that exchange.
Views combining code from multiple packages do not currently expose route
access because they share one JavaScript realm. The adapter accepts HTTP
handlers and GET/HEAD resources. WebSockets, URL-based media elements and
the upstream Remote service have separate transport requirements.

Run `node integrations/dsh/verify-web-routes.mjs /path/to/lib/main.mjs`
against a built sidecar to exercise two installed packages with identical paths.
The TUI/WebUI command probe also exercises a plugin-originated POST through
the authenticated daemon and a streaming request during trust revocation.

## Native tool policy and WebUI management

The ignored runtime test `dsh_runtime_only_imports_the_approved_bundle_contents`
also mounts a real DSH policy over native reads and writes. It verifies the
contents seen by the model, a workspace-external write after refusal and
approval, a sidecar exit inside the result hook, and a subsequent runtime
start with an unavailable required policy.

With the WebUI and daemon built, set `DSH_DAEMON_BIN` to that daemon binary,
`DSH_P0_DIST` to the bundled runtime directory, and put Node 24 and pnpm on
PATH. Run `node webui/scripts/dsh-management-e2e.mjs` to exercise the settings
dialog against a temporary token-authenticated daemon and the public npm registry.

## P1 acceptance

The host acknowledges a newly registered required policy after updating the durable policy ledger. A prepared call is bound to its policy generation. Profile mutations stop existing trusted sidecars before writing their package files. The runtime regression exercises lazy policy and tool registration, image redaction, approval, disconnect and live trust revocation.

Run the published-package TUI flow with `python3 integrations/dsh/verify-tui.py` on Unix, using the same `ATOMCODE_BIN`, `DSH_P0_DIST` and Node PATH as `verify-install.sh`. The WebUI management test serves its own HTTPS index with a temporary certificate and verifies the selected registry and version before installation. With `DSH_RUNTIME_ARCHIVE` set to the certified archive, the same browser test moves the current cache aside and verifies recovery through the settings button after a failed digest check. It requires OpenSSL, Chrome, a built daemon with WebUI assets, and access to the public npm registry.

Run `node integrations/dsh/verify-drivers.mjs` with the same binary, runtime and Node PATH to have a loopback model call a trusted plugin tool from both headless and ACP. The probe checks the registered prompt, tool schema and the tool result on the next model request. Set `DSH_RUNTIME_ARCHIVE` to exercise the pinned release: the CLI downloads it from a disposable loopback release mirror, and both drivers must reuse that single installation. Candidate builds use `DSH_P0_DIST` to test their unpacked runtime. The Windows job runs the same pinned installation and driver checks with its native executable.

## Shadow factory contract probe

After copying the spike sources as above, export `ATOMCODE_BIN` as an absolute path to a built AtomCode CLI, then run this in the pinned DSH checkout with Node 24. The three opt-in tests use a temporary product home, a loopback HTTP model and a real ACP session. The fixture supplies the approval decision.

```sh
node node_modules/vitest/vitest.mjs run --config tmp/atomcode-spike/vitest.config.ts p2-factory-acp
```

For the P1 review regressions, set `ATOMCODE_BIN` as well as `DSH_DAEMON_BIN` when running the WebUI management E2E. It keeps a real TUI session open while Chrome installs a second package. The CLI install test also verifies that adding and removing the second bundle preserves the first approval.

To verify the pre-step classification, install `@deepseek-ai/dsh-time-context@0.2.2-rc.3` into a temporary npm prefix and pass its absolute path to `node integrations/dsh/verify-step-injector.mjs`. The test checks the published listener and an unknown same-name admission listener. The certification list in `sidecar/step-injectors.mjs` pins the package, version, entry path and digest. A host without a shadow agent rejects a bundle that registers an uncertified pre-step listener, including after startup. Its inventory identifies the row that needs step-admission support. A host with a shadow agent records the listener as required before acknowledging it and runs it before requesting the model. A refusal, exception, timeout or disconnect blocks the model request. Previously accepted policies remain required across restarts.

To exercise both host configurations with the production sidecar, put Node 24 on PATH, set `DSH_P0_DIST` to the built runtime directory and run `cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only -E 'test(step_admission)'`.

## P2 shadow agent drive test

Build the production sidecar and the upstream command fixture with the pinned
DSH checkout and Node 24. In that checkout, use the same Vite config as above
with `--mode production`, then `--mode drive-test-plugin`. The second build
puts the unchanged `@deepseek-ai/dsh-command-goal` entry in
`dist-drive-plugin`, next to `dist`. From the AtomCode worktree run

```sh
DSH_P0_DIST="$DSH_SRC/tmp/atomcode-spike/dist" cargo nextest run -p atomcode-coding \
  --test runtime_criteria --run-ignored only -E 'test(dsh_followup_waits)'
```

The fixture supplies the goal and command registries. The upstream handler
creates the followup message. The production sidecar, runtime approval broker
and event journal handle the round trip. The test driver answers approval
requests and supplies a local model. It checks denial, cancellation during a
model request, a successful followup on the same session, and withdrawal of an
unanswered approval when the sidecar exits.

## P2 journal compatibility

The lead shadow session persists plugin events through the native session lease.
A successful tool dispatch waits for its queued appends. On cold resume the
sidecar seeds the DSH session from the surviving extension facts before emitting
`agent/created` with source `resume`. Existing ordinary v15 journals retain their reader floor. New ordinary journals
use the v5.3.0 v16 format for tool image sidecars. The first extension append
reserves v17 in that session's index before writing the fact. A crash between
those writes can leave a v17 index ahead of the journal.

Run the real Node round trip with the production bundle and Node 24 on PATH:

```sh
DSH_P0_DIST="$DSH_SRC/tmp/atomcode-spike/dist" cargo nextest run -p atomcode-coding \
  --test runtime_criteria --run-ignored only -E 'test(dsh_extension_fact_survives)'
```

To test downgrade behavior, use a disposable AtomCode checkout at
`46095d285` for v15 or `ac04d5254` for v16. Each reader opens ordinary history
with its original format and refuses the extension session. The current reader
opens that session again and verifies the persisted fact.

Set `READER_SRC` to the checkout and `READER_VERSION` to its format version:

```sh
reader_dir=$(mktemp -d)
mkdir -p "$READER_SRC/crates/atomcode-capabilities/examples"
cp integrations/dsh-spike/session-reader.rs "$READER_SRC/crates/atomcode-capabilities/examples/verify_session_reader.rs"
cargo build --locked --manifest-path "$READER_SRC/Cargo.toml" --target-dir "$reader_dir" \
  -p atomcode-capabilities --features session --example verify_session_reader
env "DSH_V${READER_VERSION}_READER=$reader_dir/debug/examples/verify_session_reader" \
  cargo nextest run --locked -p atomcode-capabilities --features session --lib --run-ignored only \
    --no-tests fail -E "test(v${READER_VERSION}_reader_resumes_plain_history_and_refuses_extension_sessions)"
```


On a live conversation rewind, the lead shadow is recreated from the retained
journal. Changes a plugin made to files, network services, or its own storage
persist. The ignored runtime test
`dsh_reconnect_restores_a_committed_fact_after_losing_the_tool_reply` drops
the sidecar after Rust commits two facts delivered out of order and before Rust
receives the tool result. It checks duplicate acknowledgement, restored order,
execution count, rejection of an old-generation commit and of an unconfirmed
result watermark, and the plugin view after a live undo and a subsequent cold resume. The external tool receipt survives both operations. The sidecar test
`p2-fact-order.spec.ts` holds one call’s acknowledgement while another finishes.

A lead shadow can observe a native conversation through DSH session events.
The cold-resume test compares live and restored events for a tool turn followed
by a cancelled turn, including message IDs and tool call/result pairing.
Native journal records keep their host timestamps for replay. DSH stamps a
live append at observation time. Images currently appear as media-type labels.

A plugin can call `agent.inject(message)` with a text user message on a lead or
member. Context queued on an idle agent is consumed when its next turn runs.
Context queued by a tool reaches the next continuing model step in that same
agent's session. `agent.followup(message)` opens a separate approval in the host.
The member's approval identifies the target session and stays available when the
lead finishes its turn. `agent.whenIdle()` waits for the host's turn terminal.

With the production bundle built and `DSH_P0_DIST` set, run both member cases
with `cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only -E 'test(dsh_member_followups) | test(dsh_team_member_executes)'`.

The certified npm release of time-context contributes one text message after the
claimed input at a step boundary. The native log preserves its DSH message ID
and source so the plugin's projection can apply its refresh interval after resume.
Run the real published-package check with Node 24 and the built production sidecar:

```sh
export DSH_TIME_CONTEXT_PREFIX="$(mktemp -d)"
npm install --ignore-scripts --prefix "$DSH_TIME_CONTEXT_PREFIX" @deepseek-ai/dsh-time-context@0.2.2-rc.3
node integrations/dsh/verify-pre-step.mjs "$DSH_P0_DIST/lib/main.mjs" "$DSH_TIME_CONTEXT_PREFIX"
node integrations/dsh/verify-pre-step.mjs "$DSH_P0_DIST/lib/main.mjs" "$DSH_TIME_CONTEXT_PREFIX" --permission
cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only -E 'test(dsh_certified_time_context)'
```

The stopping listener can steer its own agent after a response. The host asks
for approval before queuing the input and holds the current turn until the
runtime has queued or refused it. The plugin's `whenIdle()` still waits for
the turn terminal. The listener timeout ends when its reply and facts arrive.
The approval can remain open longer, and cancelling the turn withdraws it.

With the production bundle and Node 24, run the lead approval, denial, and
cancellation cases and the targeted member case together:

```sh
cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only \
  -E 'test(dsh_stop_steer_waits) | test(dsh_member_followups)'
```

DSH text slash commands are available through the native agent command catalog.
Commands with a native name yield to that name. Member-local definitions are
only offered for the member, and replacing a definition invalidates its old
reference. The existing frontend feed publishes the updated descriptions.
When the session has an approved browser module, the WebUI slash menu also
watches the lead agent’s command revision while open. A changed revision
causes the menu to reread the native command list. Closing the menu or
switching sessions cancels the watch.

With Node 24 and `DSH_P0_DIST` pointing to the production sidecar, run the
journal, catalog replacement, and member isolation checks together:

```sh
cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only \
  -E 'test(dsh_scoped_command) | test(dsh_team_member_executes)'
```

To exercise the complete text command path, build the WebUI before the CLI
(which embeds the assets), then run the PTY and Chrome check on macOS.
Use the same Node 24 and production sidecar as the runtime tests.

```sh
(cd webui && npm run build)
cargo build -p atomcode --bin atomcode
PYTHONDONTWRITEBYTECODE=1 python3 integrations/dsh/verify-web-command.py
DSH_TEST_NODE_PERMISSION=1 PYTHONDONTWRITEBYTECODE=1 python3 integrations/dsh/verify-web-command.py
```

To exercise a published browser module in the same suite, set
`DSH_INSTALLED_PROFILE` to the test profile containing `dsh-devkit-plugin@0.3.0` and `dsh-integrations-plugin@0.3.1`
and build the browser kernel into `$DSH_P0_DIST/browser`. Chrome opens its
original checks card before and after refresh, verifies the arguments and
result, and checks the published turn footer for the project command approved in the synchronized session. It opens the fixture’s docked workspace panel, toggles fullscreen, invokes its bound refresh command, closes it, interacts with a second plugin inside the original Integrations settings section, and revokes the contributor while the section is open.

The fixture uses a temporary product directory and a local plugin. It enters
the command in the TUI, opens that TUI’s WebUI, and runs it again from the
synchronized session. It then starts an independent chat against a local model
fixture. While that request is held, Chrome invokes the plugin in the independent
session. The test also checks that the synchronized runtime refuses the other
session’s command instance, and that the instance expires when the turn ends.

Set `ATOMCODE_DSH_NODE_PERMISSION=1` in the environment of the AtomCode process to enable Node permissions for the plugin sidecar. Use `0` to disable it. The mode currently defaults to off. Trusted plugins can use the host RPCs for working-directory operations. Plugins that rely on direct Node project access or child processes can fail in this mode.

The sidecar and the package manager do not inherit the user's credentials from the AtomCode environment. Variables whose names contain `KEY`, `PASSWORD`, `SECRET`, `TOKEN`, `CREDENTIAL`, `ASKPASS` or `AUTH_SOCK` (in any case) are removed, as are AtomCode's own `ATOMCODE_*` settings. Paths, home, temporary, locale, proxy and CA variables pass through. Node permissions restrict files, not `process.env`, so this filter applies in both modes. A plugin that needs a secret stores it through its `credentials` provider.

Trusted Node plugins resolve `DSH_HOME` to the product's `dsh/plugin-home/` directory.
They can keep their own files there across restarts. The Node permission mode allows
reading and writing this directory and the plugin credential store.

The permission-mode run grants the plugin host read access to the pinned runtime and profile and write access to the profile's `.cordis` directory. Cordis writes its
profile-relative ESM resolver there. The fixture checks project write access is
denied and uses the host RPCs for directory listing, file reads, guarded file
creation, and domain storage. Each frontend creates a separate file and tries
to create it again. The harness reads all three files to verify their contents. These flags apply to this compatibility test.

With a persistent shadow agent, uncertified pre-step listeners are required
admission policies. If a required listener rejects, throws or times out, or its
sidecar disappears, the model receives no request. A missing required listener
can be restored by returning its approved package or explicitly revoking trust.
The older bundle-rejection behavior applies to a host without a shadow agent.

Run the real sidecar checks for startup, late registration and cold restart
with the production bundle and Node 24:

```sh
cargo nextest run -p atomcode-coding --test runtime_criteria --run-ignored only \
  -E 'test(dsh_required_step_admission) | test(dsh_late_step_guard) | test(dsh_without_a_shadow)'
```

### Host package imports and the default model

A plugin can import the runtime exports of Cordis and the DSH commands,
credentials, home-paths, llm, system-prompt and tools packages. Node resolves
installed dependencies first. For a missing platform package imported from the
profile's node_modules, the sidecar exposes the locked host module's exports.
The credential and LLM libraries expose their runtime helpers. Access to
a credential provider or a model adapter requires a separate Cordis service.

In a coding session, `ctx.agentDefaultModel.currentSelection()` reads the
provider, model and optional reasoning effort configured for this runtime.
The upstream default-model service has no profile editor.

With `DSH_PET_PROFILE` pointing to a profile containing the published
`dsh-pet@0.4.9`, the stdio route verifier also loads the original host entry
with Node permissions on and off. The original connection registry is available
to browser packages through the authenticated package route. Each package has
its own registry, so two plugins can register the same path independently.
Each trusted package gets its own upstream `credentials` provider. It stores
explicitly saved credentials under the product's `dsh/credentials/` directory
and resolves them without importing host environment variables or project dotenv
files. This separation applies to the service API. Trusted Node plugins share
the sidecar process and its filesystem permissions. To check persistence and
package isolation, run `node integrations/dsh/verify-credentials.mjs /path/to/lib/main.mjs`.
The internal runtime build runs this check against its compiled sidecar before packaging.

To load the published pet on macOS, put Node 24.9 or later from the Node 24
series and pnpm on PATH. In a DSH-enabled build, open Settings → DSH plugins,
enter `dsh-pet@0.4.9` in the npm package field, choose **Install**, then
**Trust this version**. The equivalent CLI commands are:

```sh
atomcode plugin install-dsh-runtime
atomcode plugin install dsh:dsh-pet@0.4.9
atomcode plugin trust dsh:dsh-pet
```

In the WebUI, open Settings → DSH plugins, find the trusted `dsh-pet` package,
and select **Allow model access**. The pet host row requires `llm`. In a stored coding
session, use `/pet` to open its picker. Open the workspace panel and choose
**Pet chat** to send a message from the plugin's own conversation view. The
browser host uses the pinned DSH `sidebarRightTabs` registry to match the
registered tab definition to its keyed body and resolve its localized title.
In a live session, a routed plugin view can call `ctx.sidebarRight.openTab(kind)`
to select its own registered page in the workspace panel. The host checks the
calling frame and the session's current package and panel before selecting it.
Page bodies receive the latest open parameters in `tab.navigation.params` and an incremented revision on each navigation. Collapsing and reopening the workspace preserves that navigation while the same package and session stay active. Calling the tab’s close action clears it. The docked pane deduplicates singleton page opens, including when `revealIfOpened` is false. A definition with `multiple: true` gets a fresh DSH page address and tab ID on every open, including from its workbench + button. Selecting an existing copy restores its own navigation parameters. Within an open workbench, visited tabs with `keepMounted: true` retain their document and local state when another tab is selected. The hidden body receives `tab.visible === false`. Closing that tab disposes its document. Collapsing the workbench preserves those documents and reports the sidebar as collapsed. Reopening restores the selected tab and its local state. Visited keep-mounted pages stay hidden while another session is displayed. In-flight host requests are cancelled and new requests fail while hidden by the session switch. On return, host access resumes after the catalog confirms the same package digest and runtime generation. A replacement runtime or package gets a fresh document. Ordinary tabs still unmount when hidden. Both `sidebarRight.openTab` and `tab.actions.openTab` can target the current pane by its reported ID. When the target plugin pane already has a tab, `preferNewPane` can open new content in a second docked pane, including from the composer while the workspace shows a native view. Both pages remain visible side by side and receive their own `panel.id`. Closing the last tab on either side leaves the other pane in place. Splitting that remaining pane opens a fresh pane to its right. When two panes already exist, a preferred open lands in the target pane. Reopening matching resource content reveals its existing tab. When both docked panes hold a copy, the left pane wins even if the right copy was opened first. Within a package, `tab.actions.openTab(kind, {replaceTab:true})` targets the calling tab. The sidebar service accepts the source tab ID in `replaceTab`. Opening a new page retires that source ID. Revealing an existing page preserves both IDs. Both openResource methods resolve `dsh-resource://` addresses against the registered viewers in the current session. The pinned DSH registry ranks their patterns and priority bands. A foreign viewer evaluates its own `canOpen` and computes the title in its package iframe. If it declines, navigation tries the next candidate. A foreign veto arrives asynchronously, so the caller cannot catch that veto synchronously. A docked resource has its own tab ID, title and navigation parameters. Reopening it reveals the existing tab unless the caller requests a duplicate. The docked panes share the workbench tab strip. Drag the divider to resize the panes. With the divider focused, the arrow keys adjust the left pane by five percentage points, Home sets it to 20%, and End sets it to 80%. The session’s workbench remembers the ratio. With a plugin page selected, choose **Split plugin pane to the right** to open a page chooser beside it. Choosing a page opens it in that pane; **Close pane** dismisses the chooser. The chooser receives keyboard focus when opened. Closing it returns focus to the split button. Plugins can call `sidebarRight.float(tabId, rect?)` to move an existing tab into a floating pane. Its tab ID, document and local state survive while the dock is collapsed. Calling `sidebarRight.dock(paneId)` redocks the tab and expands the workbench. Drag the floating title to move it or its lower-right handle to resize it. The arrow keys on either control adjust its position or size by ten pixels, or one pixel with Shift. An explicit `destination: "float"` opens a resource without expanding the dock. Reopening raises its existing floating copy and updates its navigation parameters. When only the other host has a copy, an explicit destination moves that tab and preserves its document. Use `destination: "sidebar"` to return it to the dock. Synchronous `sidebarRight.split()` remains unsupported. The source probe `p4-sidebar-layout.spec.ts` exercises the pinned DSH controller: the returned pane ID immediately accepts an open that replaces its guide, a rejected split adds no layout history, and the source tab keeps its ID. The same probe imports the pinned upstream resource destination tests for opening, revealing and moving tabs between the dock and floating panels. These tests describe the upstream behavior used for compatibility checks.
On macOS, focus the AtomCode composer and press **⌘⇧P** to open Pet chat.
Routed browser plugins can register application shortcuts through the pinned
DSH shortcuts service. The WebUI forwards a matching single-key combination admitted by the DSH Web profile
for the browser platform to one package in its declared page, editable or
terminal region. Password fields, conflicting chords, composition and open
dialogs are excluded. Fixed bindings reserve their constituent keys across packages.
Releasing a reservation makes an otherwise unique binding available again. A matched chord
reserves the browser event before the plugin resolves it. When a package publishes the DSH conversation stop reference (`response.stop`),
two Escape presses in the same synchronized chat region stop its current turn.
Focus changes, intervening keys and pending interactions reset the sequence.
For fixed bindings in the application group, a package can register both a
reference and an `observeFixedInput` listener. The elected package receives the
matching modified gestures in order. An intervening key, focus change or modal
invalidates the sequence. Ordinary typed characters are never forwarded. The
host reserves each admitted chord before delivery. The observer receives the
page region with a null DOM target because it runs in an isolated document.
A routed package can persist its Web bindings through the DSH shortcuts service.
The WebUI keeps a browser-local profile per package and synchronizes changes
between its documents and tabs. A write based on an older profile cannot
overwrite an intervening save. Reset-all applies to that package. Overlapping
bindings from different packages are suppressed during host dispatch.
Arbitrary unmodified sequences in the host document remain unsupported.

For a synchronized conversation, a browser client that started or steered a turn
can address that exact turn using the successful `POST /live/message` receipt.
Send its `binding_id`, `generation` and `turn_id` together with the original
`session_id` as JSON to `POST /live/stop-turn`. A stale target returns
`accepted: false`. Discard it. Retrying through `/live/stop` would target the
current turn. An older daemon can omit `binding_id` from the receipt, in which
case this gesture has no confirmed target. A newly attached tab uses
`GET /live/stop-turn?session_id=…` to resolve its target from the current runtime.
An idle session or pending interaction yields `null`.

An active package without a shell overlay keeps a hidden document so it can
register or withdraw shortcuts after startup. To exercise that path against
the TUI's authenticated WebUI, run the web command verifier with
`DSH_TEST_LATE_SHORTCUT=1`.
Set `DSH_TEST_PLAIN_HTTP=1` as well to run that test on an insecure HTTP
origin. Chrome resolves the test hostname to loopback; the daemon still listens
locally. The probe checks that secure-context APIs are absent before testing
plugin activation, cross-tab shortcuts, reload and scoped turn cancellation.

With Node 24 and `DSH_SRC` pointing to the locked checkout, run
`node webui/scripts/dsh-shortcut-scope.mjs` on macOS to check Chrome's
iframe focus and storage behavior. The probe also compares two independent
catalogs sharing the same origin with one combined catalog. Independent
catalogs accept conflicting edits, and a reset-all removes overrides belonging
to both. With both command definitions present, upstream rejects the conflict
and a single-command reset preserves the other override. A host implementing
persistent rebindings must validate edits against the combined catalog and
scope plugin-initiated resets to the owning package.
The CLI equivalent of the model grant is
`atomcode plugin allow-dsh-model dsh-pet`.
This authorizes the installed digest to make billable model requests against that
session’s model. Revoke it with `atomcode plugin deny-dsh-model dsh-pet`.
Packages without this grant cannot use the native provider. A package update
requires a new grant. The model bridge preserves text system messages and
assistant reasoning in history. An auxiliary request may carry DSH's optional
`purpose` label. For a vision provider the bridge resolves user image references via
the DSH attachment service visible to the model row and passes the bytes to
the native provider. Missing storage fails the request. Text-only routes use
DSH’s text projection without reading the image. For images already in the
AtomCode conversation, shadow history exposes a stable attachment reference.
A plugin can include it in a user message to the session model. Rust resolves
it against visible events in the bound session. Rewind invalidates references
to withdrawn images.

A plugin may pass tool schemas to the session model. The adapter returns each
completed call with its ID, name and raw JSON arguments. The plugin handles
the call and may submit its result in a subsequent model request. Registered
AtomCode tools still use the normal runtime dispatch and approval path.
The adapter publishes a tool block when the provider has assembled its arguments.

In a WebUI frame bound to one package, mounted HTML image, audio and video
elements can use a relative `src` (and video can use a relative `poster`).
AtomCode resolves these addresses from the DSH route root. It requests the asset
with the frame’s session and package revision and gives the element a local
blob URL. Replacing the address or removing the element releases that URL.
For `img[srcset]` and `picture > source[srcset]`, AtomCode loads relative
candidates and preserves their descriptors for the browser to select using
`sizes`, media queries and device pixel density. The response budget is 32 MiB
per attribute, shared by its candidates. Nested audio and video source elements
can use relative `src` addresses. Inline styles and rules in a mounted
`<style>` can reference plugin routes with CSS `url()`, including nested
media rules, dynamically inserted rules and WOFF2 sources in `@font-face`.
Each declaration has a 32 MiB response budget. Removing a style owner
cancels pending requests and releases its blob URLs.

A relative `<link rel="stylesheet">` can load a `text/css` response through
the package route. Resource paths inside the stylesheet resolve from its
directory. The bridge applies the sheet at the link’s position and follows
its media attribute and removal. When a link specifies integrity metadata, the frame uses Web Crypto to
verify the original response bytes with the strongest listed supported algorithm
(SHA-256, SHA-384 or SHA-512). Changing the metadata withdraws the previous
sheet before checking its replacement. An unverifiable digest leaves the sheet
inactive. Alternate stylesheets and nested `@import` rules are outside this loader.

Use both `DSH_TEST_PLAIN_HTTP=1` and `DSH_TEST_SESSION_IMAGE=1` to exercise
stylesheet integrity checks in a plugin frame without Web Crypto's digest API.
The test checks a matching digest, rejects a mismatched strongest digest, and
revokes the stylesheet route when the package loses trust.

Run `DSH_TEST_SPLIT_PANEL=1` with `verify-web-command.py` to exercise preferred docked placement, the two-pane limit, pointer and keyboard resizing, resource reveal, and closing either pane followed by splitting the survivor in Chrome.

Run `DSH_TEST_PARKED_PANEL=1` with `verify-web-command.py` to exercise session switching with a draft in a keep-mounted plugin page.

Run `DSH_TEST_CROSS_VIEWER=1` with `verify-web-command.py` to verify cross-package resource navigation, priority over a local fallback and fallback after a foreign veto.

Set `DSH_TEST_SESSION_IMAGE=1` when running `verify-web-command.py` to paste a
PNG into the authenticated WebUI and invoke a DSH command that selects the
picture from session history. The local model fixture checks the exact image
bytes on the plugin’s request, returns a tool call and checks the resulting
call ID and width on the second request. The command checks the cache usage
split and displays the model’s reply.

Run `DSH_TEST_PET_UI=1` with `verify-web-command.py` to install the published
pet, allow model access, decode its video in the authenticated WebUI, send a
chat request through the native provider, and check the session usage index.
With `DSH_RUNTIME_ARCHIVE` pointing to the matching release archive, this test starts with a fresh product home. The first plugin installation downloads the archive from a temporary runtime mirror. The test checks the requested path and download count. With only `DSH_P0_DIST`, it starts with the built runtime already installed.
The provider in this test is a local HTTP fixture. Add `DSH_TEST_PLAIN_HTTP=1`
to exercise the published pet on a non-secure browser origin mapped to loopback.
The test starts with an empty pet home, installs and trusts the package from
WebUI settings, and checks that its previous route is rejected after model access is revoked.
Set `DSH_TEST_ROUTE_TIMINGS=1` to compare when Chrome sends each plugin route
request, receives its first byte and finishes the transfer. Times are in milliseconds.
For an isolated sidecar protocol check, set `DSH_PET_PROFILE` and run
`node integrations/dsh/verify-pet-host.mjs /path/to/lib/main.mjs --reverse-model`.

## Internal Windows acceptance

To prepare the x64 candidate on macOS, put MinGW-w64 or the standalone LLVM-MinGW toolchain on PATH and run `ATOMCODE_WINDOWS_TARGETS=x64 bash scripts/macos-release-windows.sh`. Transfer the versioned Windows executable from `dist/v<version>/` and the pinned `dsh-runtime.tar.gz` to the Windows machine.

For a Windows test machine without a Rust checkout, package the staged x64 release on the build host. Set `DSH_RUNTIME_ARCHIVE` to the pinned `dsh-runtime.tar.gz`. With the standalone LLVM-MinGW toolchain on PATH, run `python3 integrations/dsh/package-windows-qa.py x86_64-pc-windows-gnullvm`. For GCC MinGW use `x86_64-pc-windows-gnu`. Transfer and extract the generated `dist/qa/atomcode-<version>-dsh-windows-x64.zip`. With Node 24.22.3, pnpm 11.28.5, Git Bash, Windows tar and npm registry access available, run `node run.mjs` in the extracted directory. It verifies the pinned archive, installs and trusts a real plugin, checks headless and ACP tool calls, then runs the bundled Windows cancellation and shell approval tests.

On a native Windows build machine, use the source revision that produced the
candidate executable. Put Node 24.22.3, pnpm 11.28.5, Git Bash, Rust and cargo-nextest
on PATH. From the checkout, set `ATOMCODE_BIN` to the candidate executable and
`DSH_RUNTIME_ARCHIVE` to the pinned runtime archive. From the matching checkout run:

```powershell
node integrations/dsh/verify-release.mjs
```

The runner checks the executable’s reported version against the AtomCode package in the checkout, verifies the archive against the checkout pin before unpacking it, and uses the verified contents for the native tests. Its success line includes the executable’s version output, the tested OS and architecture, and the runtime digest.

To test the npm-provided Windows `pnpm.cmd` launcher, set
`DSH_TEST_PNPM_PREFIX` to a fresh temporary directory and run
`npm install --prefix "$env:DSH_TEST_PNPM_PREFIX" --no-audit --no-fund pnpm@11.28.5`
in PowerShell before starting the install test. That test puts the generated
launcher first on its own PATH. The Windows workflow exercises this configuration.

The install check installs two published npm packages into a temporary profile
and checks trust across installation and removal. The driver check downloads the
candidate archive from a temporary mirror and exercises headless and ACP using
a fixture tool. The native Rust tests check process-tree cancellation and
shell approval and output handling in CodingRuntime. The Rust checks
build test binaries from the matching checkout.

## Release compatibility checks

The `DSH plugin compatibility` GitHub Actions workflow has three independent jobs for
the certified source commit, the npm `latest` release and the preview release.
Preview uses the `next` or `rc` npm dist-tag when it points at a prerelease,
otherwise the newest upstream release-candidate tag. Each job verifies the source
package version, installs its frozen dependencies, runs the source fixtures with
the two published plugin packages, builds the production and management sidecars, and exercises the Rust CodingRuntime with the built bundles.
Each channel exercises the published prompt listener with Node permissions on and off and checks the classification of a same-name listener. It also installs published plugins through the CLI and the TUI, checking the trust state after installation and removal.

Each channel runs the upstream KV contract against the native Rust backend and the ACP factory probe for approve, deny and cancel with the built CLI. The scheduled trigger runs at 04:27 UTC once the workflow is on the default branch.
The matrix also supports manual dispatch. Each version builds the DSH browser kernel and exercises the published devkit card in Chromium.

Each job retains `dsh-source.json` with the selection rule, resolved ref, version and full source commit. For a published candidate it also records the npm package integrity and any published `gitHead`. A conflicting `gitHead` fails the job before checkout. A null `gitHead` means npm supplied no independent commit identifier. A Git-only preview candidate can have no npm manifest.

Each job archives the diff under upstream `docs/upgrade-guide` and a JSON index
of changed English guides. The index lists possible affected bridge services by
text match. Review unclassified guides as well. A passing candidate job provides
upgrade evidence. Changing the runtime shipped by AtomCode still requires
review of the pinned combination and product-level tests.

To compare upgrade guides in a local DSH checkout containing both commits:

```sh
node integrations/dsh/upgrade-guides.mjs "$DSH_SRC" 3c8592f5417a5cb74e52832ac656260f3a3b58ee HEAD
```
