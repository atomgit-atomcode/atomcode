//! atomcode-capabilities — **L1 capabilities** layered on the neutral
//! `atomcode-kernel` (L0).
//!
//! # Layering rule (compile-enforced)
//!
//! This crate depends ONLY on `atomcode-kernel` (L0) + third-party crates. It must
//! NEVER depend on `atomcode-core` or any L2/L3 crate. That one-directional edge is
//! what keeps the kernel neutral: every *concrete* capability (a real provider, a
//! real tool, an MCP client, a skill loader) lives up here, never down in the
//! kernel. `cargo tree -p atomcode-capabilities` must not contain `atomcode-core`.
//!
//! # Capabilities are cargo-feature-gated
//!
//! A downstream embedder pulls in only what it needs, so e.g. a build that only
//! wants providers never compiles the (future) MCP/skills transitive deps:
//!   - `provider` (default): real [`LlmProvider`](atomcode_kernel::provider::LlmProvider)
//!     adapters — OpenAI-compatible (GLM / DeepSeek / …), Anthropic Messages (Claude),
//!     and Ollama native (`/api/chat`).
//!   - (future) `tools`, `mcp`, `skills`, `codeintel`.

// Redirect `ATOMCODE_HOME` to a throwaway temp dir before libtest spawns any thread,
// so the crate's own unit tests never persist sessions/config/memory into the
// developer's real `~/.atomcode`. Feature-independent (std + dev-deps only); kept at
// crate root so it is NOT inside a feature-gated module. Each `tests/*.rs` integration
// binary carries its own copy (separate binaries don't share this ctor).
#[cfg(test)]
#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

/// Reusable, provider-agnostic [`atomcode_kernel::hook::LifecycleHooks`]
/// implementations (e.g. [`hooks::WireLogHooks`]). Depends only on the kernel, so it
/// is always available regardless of which capability features are enabled.
pub mod hooks;

/// CUE — the provider-agnostic core of AI inline completion: it builds the
/// completion prompt and reads the model's answer back. Kernel-only, so it is
/// always available; the transport and the model choice belong to the driver
/// (the daemon owns the credentials).
pub mod cue;

/// Best-effort native-runtime datalog writer. It observes the final kernel request and
/// records the historical per-turn Markdown + per-round JSONL layout.
#[cfg(feature = "session")]
pub mod datalog;

/// The `<system-reminder>` convention — one constructor ([`reminder::system_reminder`]) so
/// every runtime-context injector wraps consistently and the wrapper can't be forgotten.
/// Dependency-free, so it is always available regardless of capability features.
pub mod reminder;

/// Extract user-authored text from IDE prompts with inline attachments.
pub mod attachment_prompt;

/// JSONC comment stripping shared by the hand-edited JSON configs (`.mcp.json`,
/// `.hooks.json`). Dependency-free, so it is always available.
pub mod jsonc;

/// Provider- and UI-neutral contracts shared by Team Agent orchestration and drivers.
pub mod team;

/// Which files of a project may run commands here, or waive the question before
/// one: `.hooks.json`, the shell snippets of project skills, and the allow rules
/// of project settings, each authorized by content.
#[cfg(any(feature = "skills", feature = "cc-hooks"))]
pub mod project_trust;

/// Claude-Code-compatible EXTERNAL hooks ([`cc_hooks::CCExternalHooks`]) — runs the
/// user's `hooks.json` commands on the kernel's [`LifecycleHooks`]/[`ToolMiddleware`]
/// seams (the port of core's hook engine onto the native stack). Opt-in: spawns
/// subprocesses, so it pulls `tokio/process` + `dirs`.
#[cfg(feature = "cc-hooks")]
pub mod cc_hooks;

/// Cache-friendly history compaction strategy ([`compaction::StubCompaction`]) — a
/// [`atomcode_kernel::message::CompactionStrategy`] that stubs old tool results in place.
/// Kernel-only deps, so it is always available regardless of capability features.
pub mod compaction;

/// Where the product keeps its data, handed in by the host ([`ProductDirs`]).
/// Unconditional and dependency-free: every persisting capability takes it.
pub mod product_dirs;
pub use product_dirs::ProductDirs;

pub mod process_env;
/// Shared L1 process utilities (console-window suppression, `shell_command`,
/// UTF-8 locale, `is_running_as_admin`) — used here and by the CLI/TUI drivers, so
/// `capabilities` owns them without depending on `core`. `shell_command` +
/// `is_running_as_admin` mirror core's copies until core is retired (see module doc).
pub mod process_utils;

/// Multiplexed transport for the optional Node DSH host.
#[cfg(feature = "dsh")]
pub mod dsh;

/// Bounded symbolic Git HEAD lookup for frontend display.
pub mod git_branch;

#[cfg(any(feature = "tools", feature = "session"))]
pub mod workspace_vcs;

/// ONE home for Windows path normalization (native-canonical internally,
/// forward-slash at the LLM/UI boundary). `pub` so native drivers and L2 crates
/// (`review`, `clix`, `coding`) can reuse it. Local copy of
/// `core::tool::strip_verbatim_prefix` (L1 must not depend on `core`).
pub mod pathnorm;

/// Proxy policy for outbound HTTP clients — a self-contained mirror of
/// `core::proxy` (reads the process `ATOMCODE_PROXY_MODE` env) so native clients
/// honor `no_proxy` without `capabilities` depending on `core`. Compiled
/// whenever a reqwest-using capability is enabled.
#[cfg(any(
    feature = "provider",
    feature = "web",
    feature = "atomgit",
    feature = "grape",
    feature = "mcp"
))]
pub(crate) mod proxy;

/// Ungated path helpers (leading-`~` expansion, home dir) shared by the `tools` and
/// `codeintel` families so model-supplied paths resolve identically across both — see
/// [`pathutil`]. Free of any feature `cfg` because `codeintel` is independent of `tools`.
pub(crate) mod pathutil;

/// Example skills that ship inside the binary, for a host with no setup wizard.
///
/// The same `assets/setup-seeds/skills/` files the desktop wizard installs, embedded
/// directly (no tarball, so no `zstd`/`tar` in a phone build) and seeded only when the
/// directory is absent — an edited or deleted example stays that way.
pub mod example_skills;

/// A worked MCP server that ships inside the binary (stdlib-only Python over stdio),
/// seeded with its `mcp.json` entry so a fresh install has a callable server instead
/// of an empty `/mcp/status`. Opt-in `mcp` feature — it writes through the same merge
/// the CLI's `mcp add` uses.
#[cfg(feature = "mcp")]
pub mod example_mcp;

/// Cross-platform atomic file write (tempfile → fsync → persist → parent-dir fsync).
/// Ported from `atomcode-core`'s `fs_atomic` for the `plugin` feature (trust store).
/// Opt-in behind `feature = "plugin"` or `feature = "mcp"` (the mcp trust store
/// uses `atomic_write` for the security-sensitive `mcp_trust.json`).
#[cfg(any(feature = "plugin", feature = "mcp"))]
pub mod fs;

#[cfg(any(feature = "setup", feature = "tools", feature = "memory"))]
mod create_once;

/// The shared "drop a wildcard `.gitignore` into a machine-local dir" helper.
/// Its callers sit behind `setup`, `tools` and `memory` respectively, so it is
/// compiled whenever any of those is on. Uses `tempfile`, which all three of
/// those features already pull — no new feature dependency.
#[cfg(any(feature = "setup", feature = "tools", feature = "memory"))]
pub mod gitignore_sentinel;

/// The execution world: the seam every world-touching tool goes through, so
/// "read-only" or "in a sandbox" is a property of the world rather than a rule
/// each tool is asked to respect. See [`world`] for what deliberately does not
/// route through it.
pub mod world;

/// A [`world::FileSystem`] over Android's Storage Access Framework — the world a
/// Play-distributable build uses instead of all-files access. The platform half
/// is a trait ([`saf::SafBackend`]) the host installs, so containment and error
/// mapping are tested on the build machine and nothing here names Android.
pub mod saf;

/// What the person's own checkout looks like right now, as git sees it — the
/// other half of `/diff`. Distinct from [`session::rewind`]'s shadow repository
/// in every way that matters: this one reads the repository the person works
/// in.
pub mod worktree_status;

/// Plugin subsystem: loader / installer / marketplace / manifest / trust store.
/// Faithful port of `core::plugin` as a v2 migration target for the front-ends.
/// Synchronous (shells out to `git` via `std::process` — no async runtime).
/// Opt-in behind `feature = "plugin"`.
#[cfg(feature = "plugin")]
pub mod plugin;

#[cfg(feature = "provider")]
pub mod provider;

/// Askpass: a Unix-domain-socket server + wrapper script that redirect the password
/// prompts of `sudo`/`ssh` children (spawned by the [`tools`] `bash` capability) to the
/// host UI instead of the tty. Unix-only — `sudo`/`ssh`'s `*_ASKPASS` mechanism does not
/// exist on Windows. The host (TUI/daemon) drives [`askpass::server::start`] +
/// [`askpass::set_env`]; the `bash` tool reads [`askpass::current_env`] to inject the env.
#[cfg(unix)]
pub mod askpass;

/// Desktop / terminal notifications: fires an OS-native or terminal-protocol notification
/// (kitty OSC 99, OSC 777, iTerm2 OSC 9, `notify-send`, `terminal-notifier`/`osascript`)
/// when a turn finishes or an approval is pending. A host (TUI/cli) feeds terminal-focus
/// state via [`notify::set_terminal_focus_state`] and maps its turn-stop reason
/// into [`notify::NotifyStopReason`] before calling [`notify::notify`]. Reads
/// `NotificationConfig` from the config leaf; carries no dependency on any engine crate.
#[cfg(feature = "notify")]
pub mod notify;

/// One-time project setup/install: scan → seed config → atomic writes (file-locked).
/// Reads i18n + Config from the config leaf. Opt-in (NOT default).
#[cfg(feature = "setup")]
pub mod setup;

/// Real, NEUTRAL coding [`Tool`](atomcode_kernel::tool::Tool)s — fs `read`/`write`/
/// `edit`/`list` + `bash` + `grep`/`glob` — plus a generic
/// [`ApprovalMiddleware`](tools::ApprovalMiddleware). Each runs against the kernel's
/// minimal `ToolContext` with NO coding enrichments; see [`tools`] for the trust model.
#[cfg(feature = "tools")]
pub mod tools;

/// Downscale + re-encode oversized user images (read_file attachments + clipboard
/// paste) before they enter the conversation, so a huge screenshot can't blow the
/// per-request body and get re-sent every turn. `mcp` uses its encoders for a
/// tool's oversized screenshot, which keeps its size in pixels.
#[cfg(any(feature = "tools", feature = "mcp", feature = "clipboard-image"))]
pub mod image_normalize;

/// `@`-mention infrastructure: token detection + a gitignore-aware project file
/// index with cross-level substring matching. Shared by the TUI popup and the
/// daemon `/fs/search` endpoint so the webui picker matches CLI behavior.
#[cfg(feature = "tools")]
pub mod file_index;

/// External-agent subagent drivers: drive Claude Code / Codex as named subagent
/// tools. Backend-neutral contract + CLI adapters. See
/// `docs/plans/2026-08-21-external-agent-subagent-drivers-spec.md`.
#[cfg(feature = "tools")]
pub mod subagent;

/// AtomGit REST tools (repo / pull-request / issue). Opt-in `atomgit` feature.
#[cfg(feature = "atomgit")]
pub mod atomgit;

/// Code-intelligence capability: tree-sitter `list_symbols` / `read_symbol` over 12
/// languages. Single-file + stateless (no shared index, no ctx coupling). Opt-in
/// `codeintel` feature (heavy grammar compilation). See [`codeintel`].
#[cfg(feature = "codeintel")]
pub mod codeintel;

/// Skills capability: a markdown/frontmatter skill loader + `use_skill` / `list_skills`
/// tools (Claude-Code-compatible). Opt-in `skills` feature. See [`skills`].
#[cfg(feature = "skills")]
pub mod skills;

/// MCP (Model Context Protocol) capability: connect external MCP servers over
/// stdio / HTTP(SSE) (with OAuth), discover their tools, and surface them as kernel
/// [`Tool`](atomcode_kernel::tool::Tool)s (`mcp__{server}__{tool}`). Ported from
/// `atomcode-core::mcp` with zero core dependency. Opt-in `mcp` feature. See [`mcp`].
#[cfg(feature = "mcp")]
pub mod mcp;

/// Session persistence + cross-session recall: a session is its append-only event log
/// (`<id>.events`) beside a metadata index, with RESUME replaying the log and RECALL
/// folding per-turn records out of it; per-turn statistics ride the kernel's
/// `turn_complete` seam ([`SnapshotHook`](session::SnapshotHook)), `recall` is a tool.
/// Wall-clock lives only here (the kernel is clock-free). Opt-in `session` feature. See
/// [`session`].
/// The three-tier project-instructions loader (`AGENTS.md` / `CLAUDE.md` /
/// `.atomcode.md`, global + project + user). Pure — paths in, string out, no
/// dependencies beyond `std::path` — so it is its own feature: a consumer that
/// wants a repository's standing instructions should not have to take a whole
/// session-persistence subsystem to get them.
#[cfg(feature = "instructions")]
pub mod instructions;

/// Keyword ranking (CJK-bigram aware) shared by anything searchable. Pure and
/// dependency-free, so a store with its own record shape can rank the same way
/// `recall` does without adopting `recall`'s records.
#[cfg(feature = "search")]
pub mod search;

#[cfg(feature = "session")]
pub mod session;

/// User-driven persistent memory: the production `memory.md` store (global
/// `$ATOMCODE_HOME/memory.md` + per-project `<root>/.atomcode/memory.md` + the
/// machine-local `<root>/.atomcode/local/memory.md` — the SAME files production
/// reads/writes, so the two stacks share one memory) + a
/// [`MemoryHook`](memory::MemoryHook) that injects the merged entries as a system
/// message at `session_start` (fresh sessions only — a resumed snapshot already
/// carries it). v1 has NO model-facing remember/forget tools: the store is written by
/// the user via driver slash-commands. Opt-in `memory` feature. See [`memory`].
#[cfg(feature = "memory")]
pub mod memory;

/// Shared offline model evaluation data and explicit identity matching.
pub mod model_cards;

/// Scan the assets other AI coding agents left behind, and report what we
/// already read natively, what can be brought over, and what is blocked.
///
/// Opt-in `migration` feature. Read-only: the provider-account draft this
/// produces is written by the host, not here. See
/// `docs/plans/2026-11-17-external-agent-asset-migration-design.md`.
#[cfg(feature = "migration")]
pub mod migration;
