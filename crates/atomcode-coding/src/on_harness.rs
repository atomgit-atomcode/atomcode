//! Coding, as a row list.
//!
//! This is the product's assembly: the capabilities named as rows in a config
//! tree, mounted as a plexus app. It replaced a hand-written chain — the same
//! capabilities wired into a kernel `Agent` in a fixed order, decided at compile
//! time — and the reason for the change is what a list can do that Rust cannot:
//! a chain is changed by editing Rust and rebuilding, a list by editing the list.
//! That is what "one engine, several products" needs.
//!
//! Nothing above it changed in the swap. `CodingRuntimeHandle` talks to its engine
//! through exactly one channel pair (8 `AgentCommand`s in, 25 `AgentEvent`s out),
//! and the harness's `agent-handle` row hands out the very same
//! [`atomcode_kernel::agent::AgentHandle`] `Agent::spawn()` did.
//!
//! What the chain did in each scenario is kept: `tests/golden/differential/*.json`
//! records its event streams, and `tests/differential.rs` runs this tree against
//! that record under a ratchet. `tests/runtime_criteria.rs` holds the promises
//! measured across turns, each one falsified once before it was kept.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_kernel::agent::AgentHandle;
use atomcode_kernel::provider::LlmProvider;
use atomcode_plexus::{App, ConfigTree, Context, Entry, Layer, Plugin};

/// Whether a person is at this agent.
///
/// One rule, two places it shows up. A call that reaches outside the workspace is
/// a question when someone can answer it and a refusal when nobody can — so the
/// same assembly fences by root in one mode and leaves the boundary to approval
/// in the other. Getting this backwards is how a headless run quietly
/// auto-approves itself, and how an attended one quietly loses the ability to
/// touch a file next door.
///
/// It is not a new mechanism: `world.rs` already says "no root, no fence", and
/// the `approval` row already ships in a never-asks flavour. This names WHICH to
/// pick, in one place, instead of leaving it to whoever writes the next overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// A person is here (a UI, a terminal, a driver that answers). Work outside
    /// the workspace is ASKED about: no fence, `approval` left to the front end.
    Attended,
    /// Nobody is here — a subagent, a team child, a headless run. Work outside
    /// the workspace is REFUSED, by fencing the fs world to the working dir.
    ///
    /// The fence is the part this overlay owns. "Never ask" is the front end's:
    /// mounting `ui-handle` means a driver is present by definition, so a truly
    /// unattended assembly picks a different front end and keeps base's
    /// `deny-risky` row. A prompt nobody answers is an auto-approval wearing a
    /// question mark, and the front end is where that is decided.
    Headless,
}

/// What this agent can DO, said by this product instead of inherited.
///
/// The harness ships its own answer (`bundle::DEFAULTS`) and until now this
/// assembly took it and patched the disagreements. That reads fine and is wrong
/// in one specific way: the harness is generic, so every row it cannot be sure
/// about ships OFF — no ast-grep toolchain assumed, no whole-repo graph paid
/// for, no network reached. Abstention is the right default THERE and the wrong
/// one here, because a product does not experience an inherited abstention as a
/// question. It experiences it as a capability that used to work, and finds out
/// one support question at a time — which is exactly how `ast_grep`, the code
/// graph and `open_file` were found missing, each by a person, none by a test.
///
/// So this is not a diff against base. It is the whole answer, and a row added
/// to `bundle::DEFAULTS` tomorrow does not silently arrive here.
/// [`atomcode_harness::bundle::INFRA`] — the registries, the session log, the
/// loop, the recovery policies — is still taken whole, because none of that is
/// a product decision: there is no version of a coding agent that wants a
/// different `tool-args-repair`.
///
/// Read it against `parts::PrepareOptions`, which is where the hand-written
/// chain says the same things in Rust.
///
/// Public because this is the product decision, stated once. [`mount_swappable`]
/// stacks it for a host that drives the agent through `ui-handle`; a host that
/// brings its own front end (the full-screen TUI) stacks the same const rather
/// than keeping a second copy of this list, which is how two products come to
/// disagree about what a coding agent can do.
pub const CODING_DEFAULTS: &str = r#"
# --- how long a turn may run ----------------------------------------------
#
# `infra` ships `round-cap` at `max_rounds = 24`, so every tree that says
# nothing inherits a 24-round turn. The engine this assembly stands in for does
# not cap turns at all: its equivalent knob defaults to `0`, documented as
# "`0` = unbounded" (`atomcode-coding/src/config.rs`,
# `default_turn_max_rounds`), and honored by
# `if cfg.max_rounds != 0 { builder.max_rounds(…) }` in `parts.rs` and
# `assemble.rs` alike.
#
# So the mapping is not "pick a number" — it is stating the same policy the
# engine states, in the unit this row counts. Leaving `infra`'s 24 in place made
# this assembly a *different agent* from the one the same codebase runs
# everywhere else, and the difference was invisible: a row can be reconfigured
# by the **absence** of a patch.
#
# Here rather than in a host's own bundle, because both hosts stack this list —
# `product.rs` (the full-screen TUI) and `mount_swappable` (a driver holding an
# `AgentHandle`). Putting it in one of them is how the two came to disagree:
# round 1 of this fix did exactly that, and the harness-side host kept stopping
# at 24.
#
# `0` is written literally, so a deployment that wants a fuse sets it in a layer
# of its own (`--patch`, or `harness.patch.toml`) — both land after this one.
# `RoundCap::call` guards with `max_rounds > 0` so `0` means "no limit" rather
# than "stop before the first request".
#
# NOT stated here, and worth knowing: `[coding].max_rounds` /
# `ATOMCODE_TURN_MAX_ROUNDS` do not reach this const. Nothing in a config *layer*
# can read them — a layer is data, and the environment is not in it. The bridge
# is one row down the stack: `config_rows` is built in Rust from the resolved
# `CodingAgentConfig` (which is where `config.rs` already merged the env), and it
# patches this row back to the configured budget when that budget is not `0`.
# So in the shipped runtime this `0` is the default, not the last word.
#
# The product disables the separate agent-loop fuse (0 = unlimited).
# `round-cap` is the configurable budget; reaching it allows one text-only
# closing request. Repeat guards, deadlines and cancellation remain independent.
[[patch]]
id = "round-cap"
config = { max_rounds = 0 }

# --- where a session's log goes ---------------------------------------------
# Into the session store, under the lease of the session the runtime opened:
# the host inserts `session-store` for that (see `session_store`). The harness's
# own JSONL row would write a second copy beside the store under no lease, and a
# tree with no session binding keeps nothing. The host swaps `session-store`
# into this row's place, which is ahead of the agent that resumes from it.
[[patch]]
id = "session-persistence-jsonl"
disabled = true

# --- what the model can do to the repository ------------------------------
# All routed through the execution world (`fs`/`shell`), so the fence and the
# approval seam apply to every one of them rather than to whoever remembered.
[[insert]]
name = "tool-fs-world"

[[insert]]
name = "tool-search-world"

# Structural search. Base leaves it off because a generic harness cannot assume
# an ast-grep toolchain; a coding agent assumes one.
[[insert]]
name = "tool-ast-grep"

[[insert]]
name = "tool-bash-world"

# The local implementations of the same three, mounted dormant. They claim the
# same tool names as the world-routed rows above, so enabling one means
# disabling its twin — the catalog refuses a duplicate rather than silently
# picking. Kept in the list so a host that wants the unrouted ones has a row to
# patch instead of a crate to fork.
[[insert]]
name = "tool-fs"
disabled = true

[[insert]]
name = "tool-search"
disabled = true

[[insert]]
name = "tool-bash"
disabled = true

# --- what the model can do that is not the repository ----------------------
[[insert]]
name = "skills"

# The generic one-sentence advertisement. `CODING_ROWS` removes it, because this
# product lists the whole catalog instead — see `skill-catalog-inline`. A tree
# built from these defaults alone keeps it.
[[insert]]
name = "skills-advert"

# Experimental architecture evidence is absent until explicitly enabled.
# Enabling only mounts a tool; it never starts a repository scan.
[[insert]]
name = "architecture-topology"
disabled = true

[[insert]]
name = "codeintel"

# The graph layer builds and caches a whole-repo index. Base leaves it off
# because a generic run should not pay for one; this product's whole job is
# cross-file reasoning, so it pays.
[[insert]]
name = "code-graph"

# Reaches the public internet. Off in base as a deliberate choice; on here,
# because the chain has had `web: true` in `PrepareOptions::default()` since
# before this tree existed and every shipped driver leaves it on.
#
# No `provider` set, which means the `ATOMCODE_WEB_SEARCH_PROVIDER` env knob and
# then the tool's default — the same order the chain resolves, minus
# `config.toml`'s `web_search_provider`, which this row cannot see. In offline
# mode the row mounts nothing, so the catalog matches what the persona says.
[[insert]]
name = "tool-web"

# The model catalog, and the two rows that only make sense with one.
#
# Off in the list and switched on by `mount_swappable` when the host actually
# hands one over — a tree mounted without a catalog (the differential's plain
# `mount`, an embedder that only has one provider) would otherwise wait forever
# for a seam nobody fills. They are here rather than inserted from Rust because
# this list is meant to be the whole answer: a reader should see that this
# product has a catalog, and that the side-call model comes out of it.
[[insert]]
name = "models-host"
disabled = true

# The side-call model: titles, summaries, the `simple` team roles. Unset picks
# the weakest model on offer, which is what a side call wants by definition.
[[insert]]
name = "llm-utility-selected"
disabled = true

# One line telling the model that `task` and `team` take a `model` id, and where
# to look. It says nothing countable on purpose — see the row's own docs.
# Harmless without a catalog: it reads the seam rather than waiting on it.
[[insert]]
name = "model-catalog"

# Reviewing the current changes in-session. On, because the chain has had
# `review: true` in `PrepareOptions::default()` from the start and every shipped
# driver leaves it on — `/review` is a product feature, not an extra.
#
# `model` is patched by `swap_provider` beside the persona: this row holds the
# provider it was given at mount, and `App::patch` remounts only rows whose own
# entry changed. Without that patch the reviewer would keep talking to the model
# the person just switched away from.
[[insert]]
name = "tool-code-review"

[[insert]]
name = "memory"

# Searching the log the harness already writes. Separate from `memory`: memory
# is what the user chose to state, recall is everything that was said.
[[insert]]
name = "recall"

[[insert]]
name = "tool-session-reference"

[[insert]]
name = "task-specifications"

[[insert]]
name = "tool-todo"

# Off here, on purpose: coding's `TodoHook` (host-mounted beside `tool-todo`, under
# the same switch) already puts the list at the tail of every request and names a
# stretch of silence once. Two voices on one list is what made the model answer
# the list instead of doing the work — and this row's notes are committed to the
# log, so each one stays in every request after it. The row is listed so a patch
# can still turn it on.
[[insert]]
name = "todo-reminder"
disabled = true

# Asking is a capability, not a manner. Without a tool for it the agent has two
# moves when a decision is the person's — guess, or stop — and it guesses,
# because guessing looks like progress.
[[insert]]
name = "tool-ask"

# Delegation, both halves of it. Every shipped driver passes
# `SubagentPolicy::Enabled`, so the chain has always mounted `task` and `team`;
# base leaves them off because a generic tree should opt into multiplying model
# calls. A person asked why this engine had no subagent, and the answer was
# that it inherited an abstention — which is this whole list's reason to exist.
#
# `task` runs a child in its own realm with a reduced tool set and hands back
# only the answer. `team` is the other shape: named members with roles that
# stay, report back, and can be told more.
[[insert]]
name = "subagent-in-process"

[[insert]]
name = "team-in-process"

# External MCP servers are other people's processes. On in the chain
# (`mcp: true`), off here for the same reason the rig patches it off on both
# sides: connecting them is a side effect, and this row has not been driven
# through a real server on this engine yet.
[[insert]]
name = "mcp"
disabled = true

# --- who the agent is, and what it may do without asking -------------------
# `persona-coding`, the harness's generic identity row, is deliberately absent:
# `persona-atomcode` in `CODING_ROWS` fills that slot in this product's own
# words, and two personas in one system prompt is worse than either.

# What a delegated agent (a team member, a `task` child) may never do, refused
# ahead of every rule and question: nobody is watching it call tools.
[[insert]]
name = "delegation-bounds"

# Temporary skill grants, inside the static deny rules and ahead of approval.
[[insert]]
name = "skill-permissions"

# No static rules by default, so this row is inert until a user writes some.
[[insert]]
name = "permissions"

# A read-only tool never asks, so it could read ~/.ssh or .env unasked. This
# row asks the approval seam as if such a call were risky.
[[insert]]
name = "sensitive-paths"
config = { allow = [], deny = [] }

# Base's never-asks policy row, off in both presences. `ui-handle` claims the
# `approval` seam and round-trips the question to the driver; one provider per
# seam, so leaving this enabled would make the tree fail to start. It stays in
# the list, disabled, because an assembly with no front end wants exactly this
# row back — and then it is a patch, not a fork.
[[insert]]
name = "approval"
config = { mode = "deny-risky" }
disabled = true

# The interactive alternative to the row above: same seam, but it asks the
# terminal directly. This product asks through its driver instead.
[[insert]]
name = "approval-interactive"
disabled = true

# Read-only exploration. Off by default; `--plan` turns it on.
[[insert]]
name = "plan-mode"
disabled = true

# The person's own `hooks.json`. Here, disabled, only to hold its place: after
# the hard boundaries, ahead of the gates that auto-approve — so a PreToolUse
# hook sees a write before a convenience gate waves it through, the position
# the chain gives it. Mounting it is enabling it (it runs the person's
# commands), so a host that found hooks patches it on.
[[insert]]
name = "cc-hooks"
disabled = true

# On in base because the harness binary has no other front end. Off here, and
# not as a nicety: with a driver rendering, this row printed every assistant
# token a SECOND time, and a headless run answered "pongpong".
[[insert]]
name = "trace"
config = { stream = true, tools = true, summary = true }
disabled = true

# Names the session as soon as the first prompt lands, in the background.
[[insert]]
name = "session-title-on-first-prompt"

# Dormant, and must stay so: `ui-handle` claims `user-questions` when it mounts,
# and an incumbent here makes the tree fail to start. A tree with no front end
# at all wants this row back, the same way it wants `approval` back.
[[insert]]
name = "user-questions-unattended"
disabled = true

[[insert]]
name = "telemetry"
disabled = true
"#;

/// The product leaves the separate loop fuse disabled. The round-cap policy
/// owns configured budgets; repetition guards and cancellation remain active.
/// Every agent-loop patch carries this value because patches replace config.
pub const RUNAWAY_FUSE_ROUNDS: u32 = 0;

// ---- the shapes this product patches rows with ------------------------------
//
// One struct per config this crate computes, serialized by the layer builder
// rather than formatted into TOML. Two things that used to be a matter of
// remembering are now the compiler's:
//
//   - a value the person wrote reaches the tree as a value, not as text that
//     has to survive `{:?}` and come back as legal TOML (a path with a control
//     character, a `NaN` temperature);
//   - a patch that means to carry a field has a field to carry, so dropping one
//     is a missing initializer rather than a missing substring.
//
// They are deliberately NOT the harness's own row structs: those are private,
// and making them public would turn every row's schema into an API this crate
// pins. These say what THIS product sends, which is the thing worth typing.

#[derive(serde::Serialize)]
struct AgentLoopPatch<'a> {
    working_dir: &'a std::path::Path,
    /// Carried, not left to the row's default — see [`RUNAWAY_FUSE_ROUNDS`].
    max_rounds: u32,
}

#[derive(serde::Serialize)]
struct LlmInjectedRow<'a> {
    provider_id: &'a str,
}

#[derive(serde::Serialize)]
struct FsWorldPatch<'a> {
    /// `None` is the attended world: no fence, because there is someone to ask.
    #[serde(skip_serializing_if = "Option::is_none")]
    root: Option<&'a std::path::Path>,
    /// Fence mutations to `root` and leave reads alone.
    #[serde(skip_serializing_if = "is_false")]
    writes_only: bool,
    /// Places outside `root` a mutation may still land.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    also_writable: Vec<&'a std::path::Path>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    also_readable: Vec<&'a std::path::Path>,
}

/// The config shape the `fs-saf` row reads.
///
/// It is deliberately **not** [`FsWorldPatch`]: that is the fenced shape, and a
/// row that reads two fields cannot be handed four. Naming the shape here is
/// what makes the mismatch visible at the point where it happens — the swap
/// that hands this row a config written for another one.
#[derive(serde::Serialize)]
struct SafWorldPatch<'a> {
    /// The path the world reports as its root. Synthetic: SAF has no paths.
    root: Option<&'a str>,
    /// Refuse every mutation. The granted tree is read-only unless something
    /// says otherwise.
    #[serde(skip_serializing_if = "is_false")]
    read_only: bool,
}

/// For `skip_serializing_if`, which hands the field over by reference.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Whether `dir` is a **linked worktree** — a checkout git added beside the tree
/// it belongs to.
///
/// `.git` being a file is what such a checkout has (the main one has a
/// directory), but that alone is not enough to conclude it: a **submodule** has
/// a `.git` file too, and a submodule is a nested repository somebody chose to
/// have, not a checkout they just stepped into. Fencing it would silently
/// forbid a legitimate layout.
///
/// The file is a `gitdir:` pointer either way, and the pointer's own location
/// separates them: a worktree's lives under `<common>/worktrees/<name>`, a
/// submodule's under `<super>/.git/modules/<name>`. Read the pointer rather
/// than the shape.
fn is_a_linked_worktree(dir: &std::path::Path) -> bool {
    let Ok(pointer) = std::fs::read_to_string(dir.join(".git")) else {
        return false;
    };
    let Some(target) = pointer.trim().strip_prefix("gitdir:") else {
        return false;
    };
    target
        .split(['/', '\\'])
        .any(|component| component == "worktrees")
}

/// The `product-dirs` row, said from the runtime's own [`ProductDirs`]: the one
/// place the harness rows learn where this product keeps its data. Carried
/// whole — a field left to the row's default would be that row reading
/// `$ATOMCODE_HOME` on its own, which is what an embedder cannot see or stop.
///
/// [`ProductDirs`]: atomcode_capabilities::ProductDirs
#[derive(serde::Serialize)]
struct ProductDirsPatch<'a> {
    user: &'a std::path::Path,
    project_dir_name: &'a str,
    home_dir_name: &'a str,
    /// The host's override for the sessions root, when it set one.
    #[serde(skip_serializing_if = "Option::is_none")]
    sessions_root: Option<&'a std::path::Path>,
}

#[derive(serde::Serialize)]
struct DatalogPatch<'a> {
    working_dir: &'a std::path::Path,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<&'a str>,
}

/// The machine plus this product's answer, as one layer.
///
/// What `atomcode_harness::bundle::base()` used to be, said by the crate that
/// owns the answer. That one was `INFRA + bundle::DEFAULTS`, and
/// `bundle::DEFAULTS` was a second copy of "a coding agent" kept in the
/// mechanism crate — 29 of its 30 rows are in [`CODING_DEFAULTS`] already, so
/// the copy could only ever drift from the original.
pub fn base_layer() -> atomcode_plexus::Layer {
    // A persona, because an agent without one is not an agent. This product's
    // own is `persona-atomcode`, and it arrives with [`CODING_ROWS`] — which
    // also brings `ui-handle`, i.e. a front end. A tree built from this
    // function has none, so it takes the mechanism's generic coding persona
    // instead: the same row `bundle::DEFAULTS` mounted, for the same reason.
    let persona = "\n[[insert]]\nname = \"persona-coding\"\n";
    atomcode_plexus::Layer::from_toml(&format!(
        "{}\n{CODING_DEFAULTS}{persona}",
        atomcode_harness::bundle::INFRA
    ))
    .expect("the machine and this product's answer both parse")
}

/// The rows a tree with **no front end and no host** takes back.
///
/// [`CODING_DEFAULTS`] keeps `approval` and `user-questions-unattended` dormant
/// because `ui-handle` claims both seams when a front end mounts, and a seam has
/// one provider. With nobody in front they come back — as a patch, not a fork —
/// or a question nobody can answer is not refused at all.
///
/// A separate layer because a patch can only target a row an *earlier* layer
/// inserted.
pub fn headless_patch() -> atomcode_plexus::Layer {
    atomcode_plexus::Layer::from_toml(
        "[[patch]]\nid = \"approval\"\nconfig = { mode = \"deny-risky\" }\ndisabled = false\n\n\
         [[patch]]\nid = \"user-questions-unattended\"\nconfig = {}\ndisabled = false\n\n\
         [[patch]]\nid = \"session-persistence-jsonl\"\ndisabled = false",
    )
    .expect("taking the two seams back parses")
}

/// The rows that are this product, on top of [`CODING_DEFAULTS`].
///
/// The split between the two lists is: `CODING_DEFAULTS` answers the same
/// questions the harness answers for itself (which tools, which stance), so it
/// reads as a list of decisions. This one is what no generic harness has a
/// version of — the approval gates the chain expresses as kernel middleware,
/// coding's persona, its verify cadence, its skill steering, and the driver
/// protocol the runtime talks to.
///
/// Deliberately not a profile in `atomcode-harness`: that crate's `PROFILES`
/// table says product specializations stay out of it, "what stops this crate
/// from being the place four products quietly fork". A coding assembly is a
/// product, so the list lives with the product.
///
/// `{working_dir}`, `{artifacts}` and `{force_verify}` are substituted by
/// [`coding_overlay`].
///
/// Public for the same reason [`CODING_DEFAULTS`] is: a host with its own front
/// end stacks this list instead of restating it.
pub const CODING_ROWS: &str = r#"
[[insert]]
name = "tool-git-index-review"

# Approval gates that the chain mounted as kernel `ToolMiddleware`s.
# Same judgements — each row calls the same L1 function the middleware does —
# reached through the `approval` seam instead of a private `PermissionStore`.
[[insert]]
name = "tool-open-file-workspace"
config = { working_dir = {working_dir} }

[[insert]]
name = "tool-credential-shell"

[[insert]]
name = "tool-write-approval"
config = { working_dir = {working_dir} }

[[insert]]
name = "tool-bash-workspace"
config = { working_dir = {working_dir} }

# An oversized tool result is stored whole and shown head + tail.
[[insert]]
name = "tool-output-artifact"
config = { dir = {artifacts} }

# User-supplied patches stay outside model output and shell arguments.
[[insert]]
name = "tool-patch"

# How the model is told about skills. The generic `skills-advert` row offers a
# count and a pointer; coding lists the catalog, because every other piece of
# its skill steering refers to that catalog by name. The generic row goes
# rather than being overwritten: two rows writing one fragment id is a lifetime
# they do not share (`docs/adr/0019`). `[[remove]]` is tolerant, so this is a
# no-op in a tree that never inserted it.
[[remove]]
id = "skills-advert"

[[insert]]
name = "skill-catalog-inline"

# …and a weak model is told to read it before doing anything else.
[[insert]]
name = "skill-first"

# The per-turn execution boundary the person states in prose ("do not run any
# command"). Registered outermost on tools/execute, above every approval gate:
# an Allow short-circuits everything downstream, and this must survive that.
[[insert]]
name = "execution-policy"

# `open_file` and the thing that can open one. `opener-local` rides in the repl
# and tui bundles rather than `base`, because a harness with nobody at a display
# has nowhere to open anything — but this assembly is driven through `ui-handle`,
# which means a person IS there.
[[insert]]
name = "opener-local"

[[insert]]
name = "tool-open-file"

# Coding's own persona, in place of the harness's generic one. "In place of" is
# this removal, not a shared fragment id: a tree that mounts both rows and lets
# one overwrite the other has two personas whose text depends on mount order,
# and whichever row leaves first takes the other's identity with it
# (`docs/adr/0019`). `[[remove]]` is tolerant, so this is a no-op in a tree that
# never inserted the generic row — which is every tree the runtime builds.
[[remove]]
id = "persona-coding"

# `{model}` is rewritten by a `/model` patch so this row remounts with it; the
# patch keeps the rest of this config, so the product's identity stays.
[[insert]]
name = "persona-atomcode"
config = { model = {model}, product = {product}, provider = {provider} }

# The self-correction loop: an in-workspace code edit the model walked away
# from without checking gets one nudge. `force` follows presence, the same rule
# `CodingAgentConfig::is_attended` applies to `VerifyCadenceHook`: a person who
# is watching can ask for the check themselves.
[[insert]]
name = "verify-cadence"
config = { working_dir = {working_dir}, force = {force_verify} }

# Request options the person configured (max tokens, temperature, reasoning
# effort), on every request that does not state its own. Empty config says
# nothing, so a default config sends what it always sent.
[[insert]]
name = "chat-options"

# Every tool call states why it is being made, in one line the person reads on
# the call's own row. It rides in the call's arguments — which is what makes it
# need no protocol change — and is stripped back off at `tools/execute-batch`
# before any gate reads those arguments (`tool_intent` explains why that is not
# optional).
[[insert]]
name = "tool-intent"

[[insert]]
name = "context-maintenance"

# The driver protocol: this is what `CodingRuntimeHandle` drives.
[[insert]]
name = "ui-handle"
"#;

/// What a `CodingAgentConfig` has to say to the rows.
///
/// The chain reads the person's `config.toml` straight off that struct, field by
/// field, at the point each capability is built. The tree reads its knobs from
/// row config instead, so somebody has to carry the values across — and this is
/// that somebody, in one place, rather than a field remembered at one call site
/// and forgotten at the next.
///
/// Deliberately short, and deliberately not a mapping of the whole struct: a
/// field belongs here once its row exists and can use it. `web_search_provider`
/// is the first, and it is here because turning `tool-web` on is what revealed
/// that the row had no way to be told which backend to use — the person's
/// `[web_search] provider = "duckduckgo"` would have been read by the chain and
/// silently dropped by the tree.
/// The `persona-atomcode` row's config as it stands in `app`, with `model`
/// changed and nothing else.
///
/// A patch replaces a row's config whole, and this row carries more than the
/// model: the product's identity, and whatever a host's persona swapped onto it
/// was configured with. Writing `{ model }` alone would hand the next mount the
/// default identity — the agent would introduce itself as AtomCode again after
/// the first `/model`. A tree with no such row gets `{ model }`, and the patch
/// fails the way it always has.
fn persona_patch(
    app: &App,
    model: &str,
    cfg: Option<&crate::CodingAgentConfig>,
) -> serde_json::Value {
    let mut config = app
        .tree()
        .entries
        .iter()
        .find(|entry| entry.id == "persona-atomcode")
        .and_then(|entry| entry.config.as_object().cloned())
        .unwrap_or_default();
    config.insert("model".into(), serde_json::Value::from(model));
    if let Some(cfg) = cfg {
        config.insert("system_prompt".into(), serde_json::json!(cfg.system_prompt));
    }
    serde_json::Value::Object(config)
}

fn chat_options_patch(cfg: &crate::CodingAgentConfig, provider_effort: bool) -> ChatOptionsPatch {
    ChatOptionsPatch {
        provider_effort,
        reasoning_loop_guard: cfg.chat_options.reasoning_loop_guard.clone(),
        reasoning_effort: cfg.chat_options.reasoning_effort,
        max_tokens: cfg.chat_options.max_tokens,
        // A non-finite temperature is dropped HERE, on purpose and where
        // it can be read. `nan` is legal in `config.toml` and has no JSON
        // number to become: left alone it serializes as `null`, which the
        // row reads as "not set" anyway — but as an accident of serde
        // rather than a decision. Saying it here means the next person
        // sees a rule instead of a surprise.
        temperature: cfg.chat_options.temperature.filter(|t| t.is_finite()),
    }
}

/// Rows whose config follows the running model — patched at mount and again on
/// every model switch, because each one is a fact about the model.
/// What `llm-retry` carries in `bundle::INFRA`, restated here because a swap to
/// a provider with no opinion has to actively put it back.
const DEFAULT_RETRY_ATTEMPTS: u32 = 6;

#[derive(serde::Serialize)]
struct CodeReviewModelPatch<'a> {
    model: &'a str,
}

#[derive(serde::Serialize)]
struct FsVisionPatch {
    vision: bool,
}

#[derive(serde::Serialize)]
struct RateLimitPatch<'a> {
    base_url: &'a str,
    // Carried, not omitted: `Op::Patch` replaces a row's config wholesale, so a
    // field this struct does not have is a field the row loses. Naming them here
    // is what keeps `bundle::INFRA`'s values. `no_row_silently_loses_a_configured_field`
    // fails if base grows one this struct lacks; a base that changes one of these
    // VALUES is the gap no test closes — keep them in step by hand.
    max_waits: u32,
    max_wait_secs: u64,
    fallback_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_attempts: Option<u32>,
}

#[derive(serde::Serialize)]
struct ChatOptionsPatch {
    provider_effort: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_loop_guard: Option<atomcode_kernel::reasoning_loop::ReasoningLoopConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<atomcode_kernel::provider::ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

#[derive(serde::Serialize)]
struct RetryPatch {
    attempts: u32,
    backoff_ms: u64,
    cap_ms: u64,
    recovery_wait_secs: u64,
}

/// Rows whose config follows the running model — patched at mount and again on
/// every model switch, because each one is a fact about the model.
fn model_rows(cfg: &crate::CodingAgentConfig, provider_effort: bool) -> Result<Layer, String> {
    // Retries. An explicit upstream budget is the visible tier and wins; an
    // explicit provider budget becomes the shared total. Budgeted native calls
    // delegate adapter retries to this row, so the tiers cannot multiply.
    // Attempts count the first request.
    //
    // Always emitted, never conditional: a swap TO a provider that says nothing
    // has to put the default back, and a patch that is simply absent leaves the
    // previous provider's budget in place. Criterion:
    // `the_retry_budget_follows_a_model_switch`.
    let attempts = match (cfg.upstream_retry_max_attempts, cfg.retry_max_attempts) {
        (Some(n), _) => n.saturating_add(1),
        (None, Some(n)) => n.max(1),
        (None, None) => DEFAULT_RETRY_ATTEMPTS,
    };
    Layer::new()
        .patch(
            "tool-fs-world",
            FsVisionPatch {
                vision: cfg.supports_vision,
            },
        )
        .map_err(|e| e.to_string())?
        // A 429 is judged against the endpoint the request went to: whether it
        // is the CodingPlan gateway (whose windows say when to come back)
        // follows the model.
        .swap("llm-rate-limit", "rate-limit-coding")
        .patch(
            "llm-rate-limit",
            RateLimitPatch {
                base_url: &cfg.base_url,
                max_waits: 5,
                max_wait_secs: 120,
                fallback_secs: 5,
                max_attempts: Some(attempts),
            },
        )
        .map_err(|e| e.to_string())?
        .patch("chat-options", chat_options_patch(cfg, provider_effort))
        .map_err(|e| e.to_string())?
        // Retries belong HERE rather than in `config_rows` because
        // `retry_max_attempts` is the PROVIDER's (`ProviderConfig`): a `/model`
        // that moves the conversation to another provider moves whatever that
        // one said about retrying, exactly as the 429 judgement above does.
        .patch(
            "llm-retry",
            RetryPatch {
                attempts,
                backoff_ms: 3000,
                cap_ms: 30000,
                recovery_wait_secs: 300,
            },
        )
        .map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
struct TruncationPatch {
    max_continuations: u32,
    checkpoint: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_reasoning_stop_continuations: Option<u32>,
}

#[derive(serde::Serialize)]
struct RoundCapPatch {
    max_rounds: u32,
    max_seconds: u64,
    checkpoint: bool,
}

#[derive(serde::Serialize)]
struct LoopGuardPatch {
    warn_after: u32,
    stop_after: u32,
}

/// The whole of `repeat-fuse`'s config — a patch replaces a row's config, so a
/// field left out is a field reset to its default, not one left alone.
#[derive(serde::Serialize)]
struct RepeatFusePatch {
    nudge_at: u32,
    stop_at: u32,
    poll_after_secs: u64,
}

#[derive(serde::Serialize)]
struct CompactionTailPatch {
    threshold: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stub_recent_budget: Option<u32>,
    /// Carried because a patch replaces the whole config and base sets it. Only
    /// the model-free row reads it: `compaction-coding`, which the product swaps
    /// in, keeps recent turns by token budget.
    keep_turns: u32,
    /// `[compaction].resume_policy`, carried to both compaction rows so the
    /// resumed-session check behaves the same whichever strategy stands.
    /// Omitted when unset; the rows then keep their default (`"prompt"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_policy: Option<String>,
}

#[derive(serde::Serialize)]
struct HandlePatch {
    ask_timeout_secs: u64,
    opening_inputs: bool,
}

#[derive(serde::Serialize)]
struct CredentialShellPatch<'a> {
    policy: &'a str,
}

/// Never an `api_key`: row config is printable data. The key reaches the row as
/// a plugin instance instead — see `HostState::web_search_api_key`.
#[derive(serde::Serialize)]
struct WebProviderPatch<'a> {
    provider: &'a str,
}

/// Everything in `config.toml` that a row can carry, as a layer.
///
/// Empty for a default config, so the tree reads the same as if this were not
/// here at all.
/// 这套配置要不要让模型给会话起名字。
///
/// 读的是运行时手里的那份配置;没有(装配时没人给)就回到磁盘上那份,和别的
/// 「人写在 config.toml 里」的问题同一条路。
pub fn names_sessions_with_a_model(cfg: &crate::CodingAgentConfig) -> bool {
    match cfg.subagent_config.as_deref() {
        Some(config) => atomcode_config::config::ai_session_naming_enabled(config),
        None => atomcode_config::config::Config::load(&cfg.dirs.user().join("config.toml"))
            .map(|config| atomcode_config::config::ai_session_naming_enabled(&config))
            .unwrap_or(false),
    }
}

pub fn config_rows(cfg: &crate::CodingAgentConfig) -> Result<Layer, String> {
    config_rows_for(cfg, false)
}

pub(crate) fn runtime_config_rows(cfg: &crate::CodingAgentConfig) -> Result<Layer, String> {
    config_rows_for(cfg, true)
}

/// `[tools.search]` as this project's own file leaves it.
pub(crate) fn search_defaults(
    cfg: &crate::CodingAgentConfig,
) -> Result<atomcode_config::config::SearchToolConfig, String> {
    cfg.tool_search
        .with_project_file(&cfg.dirs.project(&cfg.working_dir).join("search.toml"))
        .map_err(|e| e.to_string())
}

fn config_rows_for(cfg: &crate::CodingAgentConfig, runtime: bool) -> Result<Layer, String> {
    use atomcode_capabilities::tools::CredentialShellPolicy;

    let search = search_defaults(cfg)?;
    let mut out = model_rows(cfg, runtime)?
        .patch(
            "tool-code-review",
            serde_json::json!({"auto_review": cfg.auto_review}),
        )
        .map_err(|e| e.to_string())?
        .patch(
            "host-tools",
            serde_json::json!({"auto_review": cfg.auto_review}),
        )
        .map_err(|e| e.to_string())?
        .patch(
            "builtin-tool-search",
            serde_json::json!({"enabled": cfg.atomgit_tool_search}),
        )
        .map_err(|e| e.to_string())?
        .patch("tool-search-world", search)
        .map_err(|e| e.to_string())?
        .patch(
            "mcp",
            serde_json::json!({"tool_search": cfg.mcp_tool_search}),
        )
        .map_err(|e| e.to_string())?;
    out = out.insert(
        Entry::named("dsh-host")
            .with(serde_json::json!({
                "provider": cfg.provider_name,
                "model": cfg.model,
                "reasoningEffort": cfg.chat_options.reasoning_effort.map(|effort| effort.as_str()),
            }))
            .map_err(|e| e.to_string())?,
    );
    if cfg.architecture_topology {
        out = out.enable("architecture-topology");
    }
    // `[ui] ai_session_naming`(或 `ATOMCODE_AI_SESSION_NAMING`)选的是**哪一个
    // 命名器**填 `session-title` 这条缝:默认那个读第一句话、不问模型;开了之后
    // 换成问工具模型的那个。两者都把答案作为一条 `Titled` 事实提交,所以会话
    // 目录、`/resume` 列表和屏上的窗口标题读到的是同一个名字。
    //
    // **在这里而不是在运行时自己再起一个命名器。** 那正是此前的做法:回合末另
    // 起一次模型请求,答案走 `SessionNameSuggested` 事件——而默认屏幕根本没接
    // 那条事件。于是这个开关的全部效果就是每个会话白烧一次模型请求,屏幕上一
    // 个字都不会变。一件事一个 owner,这里是那个 owner。
    if names_sessions_with_a_model(cfg) {
        out = out.swap("session-title-first-prompt", "session-title-model");
    }
    // A build that has a granted folder works in that folder instead of the disk.
    //
    // The Android app cannot hold all-files access in a Play-distributable build,
    // and outside the app's own directory there are then no paths at all — only
    // `content://` documents. What makes this a swap rather than a second mode is
    // the world seam: `fs` is the only row that knows where files live, so
    // everything above it (tools, gates, the walk) follows without knowing.
    //
    // Desktop never installs a backend, so this is a no-op there.
    if atomcode_capabilities::saf::installed_backend().is_some() {
        tracing::debug!("SAF: swapping the `fs` row to `fs-saf`");
        out = out.swap("fs", "fs-saf");
        // `swap` keeps the row's config, and the config the `fs` row was
        // patched with is in the **fenced** shape (`FsWorldPatch`) — the
        // `fs-saf` row knows only `root` and `read_only`. Left alone, the fence
        // fields would be dropped in silence, and in the headless case the
        // `root` would still be the real working directory: the SAF world's
        // root would become the app's private directory instead of `/saf`, and
        // the daemon's `/fs/*` routes (which work on real paths) and the file
        // tools (which work on the granted tree) would be looking at two
        // different namespaces.
        //
        // So the shape is made explicit here: the SAF world is the granted
        // tree, and whether it is read-only is the fence's own question, asked
        // of the row rather than inherited from a shape it cannot read.
        out = out
            .patch(
                "fs",
                SafWorldPatch {
                    root: Some(atomcode_capabilities::saf::SAF_ROOT),
                    read_only: false,
                },
            )
            .map_err(|e| e.to_string())?;
    } else {
        tracing::debug!("SAF: no backend installed, keeping the local world");
    }
    // With the checkpoint, a front end that draws the question is asked before a
    // turn is cut off by its budget or ends with its answer cut off.
    out = out
        .patch(
            "llm-stream-recovery",
            serde_json::json!({"max_recoveries": 3}),
        )
        .map_err(|e| e.to_string())?;
    if cfg.round_cap_checkpoint || cfg.max_reasoning_continuations.is_some() {
        out = out
            .patch(
                "truncation-recovery",
                TruncationPatch {
                    max_continuations: 4,
                    checkpoint: cfg.round_cap_checkpoint,
                    max_reasoning_stop_continuations: cfg.max_reasoning_continuations,
                },
            )
            .map_err(|e| e.to_string())?;
    }
    // A turn's own round budget; `0` is unbounded, which `CODING_DEFAULTS` states.
    if cfg.max_rounds != 0 {
        out = out
            .patch(
                "round-cap",
                RoundCapPatch {
                    max_rounds: cfg.max_rounds,
                    max_seconds: 0,
                    checkpoint: cfg.round_cap_checkpoint,
                },
            )
            .map_err(|e| e.to_string())?;
    }
    // The coarse repetition fuse, where `[coding] repeat_stop_rounds` says when it
    // stops: `0` removes it, a number moves the stop (the nudge comes before it,
    // at the third round or the one before the stop). Unset keeps the row's own.
    match cfg.repeat_stop_rounds {
        None => {}
        Some(0) => out = out.disable("repeat-fuse"),
        Some(stop) => {
            let stop_at = stop.max(2);
            out = out
                .patch(
                    "repeat-fuse",
                    RepeatFusePatch {
                        nudge_at: 3.min(stop_at - 1),
                        stop_at,
                        poll_after_secs: 60,
                    },
                )
                .map_err(|e| e.to_string())?;
        }
    }
    // The exact-repeat guard. `None` is the person turning it off.
    out = match cfg.tool_loop_policy {
        Some(policy) => out
            .patch(
                "tool-loop-guard",
                LoopGuardPatch {
                    warn_after: policy.warning_threshold(),
                    stop_after: policy.stop_threshold(),
                },
            )
            .map_err(|e| e.to_string())?,
        None => out.disable("tool-loop-guard"),
    };
    out = out
        .patch(
            "compaction-tail",
            CompactionTailPatch {
                threshold: cfg.compact_threshold,
                token_limit: cfg.compact_token_limit,
                stub_recent_budget: cfg.compact_stub_recent_budget,
                keep_turns: 2,
                resume_policy: cfg.compact_resume_policy.clone(),
            },
        )
        .map_err(|e| e.to_string())?
        // How long a question to the person waits. `0` parks until answered.
        .patch(
            "ui-handle",
            HandlePatch {
                ask_timeout_secs: cfg.request_timeout.map(|d| d.as_secs().max(1)).unwrap_or(0),
                opening_inputs: runtime,
            },
        )
        .map_err(|e| e.to_string())?;
    // `[coding] shell_guard_policy`. The row's own default is `prompt`, the same
    // as the L1 default, so only a person who chose otherwise changes the tree.
    let policy = match cfg.credential_shell_policy {
        CredentialShellPolicy::Off => Some("off"),
        CredentialShellPolicy::Prompt => None,
        CredentialShellPolicy::Strict => Some("strict"),
    };
    if let Some(policy) = policy {
        out = out
            .patch("tool-credential-shell", CredentialShellPatch { policy })
            .map_err(|e| e.to_string())?;
    }
    if let Some(provider) = cfg
        .web_search_provider
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        out = out
            .patch("tool-web", WebProviderPatch { provider })
            .map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// The `tools-host` row, for a host assembling this product's tree itself.
///
/// The runtime fills it from `HostState.tool_switches`; anyone building the
/// tree by hand needs a way to name the same row.
pub fn tools_host_row(
    switches: std::sync::Arc<atomcode_harness::seams::ToolSwitches>,
) -> impl atomcode_plexus::Plugin {
    crate::host_rows::ToolsHostPlugin {
        switches,
        slot: None,
        permissions: None,
    }
}

/// The coding overlay with this working directory substituted in, for this
/// product: AtomCode, by AtomGit. [`coding_overlay_for`] names another.
pub fn coding_overlay(
    working_dir: &Path,
    artifacts: &Path,
    presence: Presence,
    model: &str,
) -> String {
    coding_overlay_for(
        working_dir,
        artifacts,
        presence,
        model,
        &crate::persona::ProductIdentity::default(),
    )
}

/// [`coding_overlay`] for a product that goes by `identity`: the persona row is
/// configured with it, and introduces the agent by it.
pub fn coding_overlay_for(
    working_dir: &Path,
    artifacts: &Path,
    presence: Presence,
    model: &str,
    identity: &crate::persona::ProductIdentity,
) -> String {
    // Each placeholder stands **where its value goes**, not inside quotes of its
    // own — so what is substituted is [`toml_string`]'s whole output, quotes and
    // all.
    //
    // This was wrong once, in a way worth remembering: the placeholders used to
    // sit inside `"…"` and the substitution trimmed `toml_string`'s quotes to
    // fit. That works only by accident, because the serializer does not always
    // choose double quotes — for a value containing `"` or a backslash and no
    // `'`, it emits a **literal** string (`'/tmp/we"ird'`), and trimming that
    // leaves raw text to be spliced into `"…"`, which is to say no escaping at
    // all. The awkward paths stayed broken; only the values the serializer
    // happens to double-quote were fixed. Hence: whole output, placeholder
    // unquoted.
    //
    // `{force_verify}` below is the exception, and it is not a string: it is a
    // TOML **boolean** (`true`/`false`), so it goes in bare.
    CODING_ROWS
        .replace(
            "{working_dir}",
            &atomcode_harness::bundle::toml_string(&working_dir.to_string_lossy()),
        )
        .replace(
            "{artifacts}",
            &atomcode_harness::bundle::toml_string(&artifacts.to_string_lossy()),
        )
        .replace("{model}", &atomcode_harness::bundle::toml_string(model))
        .replace(
            "{product}",
            &atomcode_harness::bundle::toml_string(identity.name()),
        )
        .replace(
            "{provider}",
            &atomcode_harness::bundle::toml_string(identity.provider()),
        )
        .replace(
            "{force_verify}",
            // Same rule as the fence above, read the other way round: with
            // nobody watching, the agent has to be its own reviewer.
            match presence {
                Presence::Attended => "false",
                Presence::Headless => "true",
            },
        )
}

/// Providers the host has built, addressable from a config row by id.
///
/// The indirection is what makes `/model` an ordinary config change. Building a
/// provider is the host's business — it needs auth, the CodingPlan account,
/// subagent tiers, vision detection — so the row must not do it. But a row that
/// CAPTURES one can never be given another: the plugin instance holds it, and
/// patching the row's config would remount the same captured value.
///
/// So the host keeps the table and the row keeps an id. Putting a different
/// provider behind the `llm` seam is then: add it to the table, patch the row's
/// `provider_id`. `App::patch` unloads and remounts a row whose config changed,
/// the row looks up the new id, and the next turn resolves it — `agent-loop`
/// reads `LlmSvc` per turn, so nothing has to be told.
///
/// The agent survives that remount. Rows are sibling fibers under
/// `ROOT_FIBER`, and `Fibers::unload` cascades to CHILDREN, not to consumers —
/// so unloading `llm` leaves `agent-loop` and `ui-handle` running. That is the
/// whole reason a model swap here does not have to rebuild anything.
pub struct ProviderSlots {
    slots: std::sync::RwLock<std::collections::HashMap<String, Arc<MountedProvider>>>,
    next: std::sync::atomic::AtomicU64,
}

impl ProviderSlots {
    /// A table holding one provider, and the id the `llm` row should name.
    pub fn new(initial: Arc<dyn LlmProvider>) -> (Arc<Self>, String) {
        let table = Arc::new(Self {
            slots: std::sync::RwLock::new(std::collections::HashMap::new()),
            next: std::sync::atomic::AtomicU64::new(0),
        });
        let id = table.insert(initial);
        (table, id)
    }

    /// Add a provider and return the id a row can name it by.
    ///
    /// Ids are never reused: a patch only remounts a row whose config CHANGED,
    /// so reusing an id would make a swap a no-op.
    ///
    /// **The table holds exactly one provider — the current one.** It started
    /// out accumulating every provider it was ever handed, which reads
    /// harmlessly (ids are small, and nothing looks up an old one) and was a
    /// hole: after `/logout` the credentialled provider was unreachable through
    /// the seam and still ALIVE in this map, which is precisely the thing a
    /// logout is supposed to end. Dropping the old entry here is what makes
    /// [`deactivate_provider`]'s claim true rather than nearly true.
    ///
    /// Safe because nobody resolves an old id: `llm-injected` looks its id up
    /// once at mount and then holds the `Arc` itself, and a row retried out of
    /// `App::pending` re-reads the tree, which by then names the new id.
    pub fn insert(&self, provider: Arc<dyn LlmProvider>) -> String {
        self.insert_mounted(Arc::new(MountedProvider::new(provider, None)))
    }

    fn insert_mounted(&self, provider: Arc<MountedProvider>) -> String {
        let n = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let id = format!("gen-{n}");
        let mut slots = self.slots.write().unwrap_or_else(|e| e.into_inner());
        slots.clear();
        slots.insert(id.clone(), provider);
        id
    }

    /// The one provider this table holds: what the `llm` row is serving now.
    ///
    /// Well-defined precisely because [`Self::insert`] keeps exactly one entry.
    pub fn current(&self) -> Option<Arc<dyn LlmProvider>> {
        self.mounted()
            .map(|provider| provider as Arc<dyn LlmProvider>)
    }

    fn mounted(&self) -> Option<Arc<MountedProvider>> {
        self.slots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .next()
            .cloned()
    }

    fn get(&self, id: &str) -> Option<Arc<dyn LlmProvider>> {
        self.slots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .map(|provider| provider as Arc<dyn LlmProvider>)
    }
}

type RequestProvider = (
    Arc<dyn LlmProvider>,
    Option<atomcode_kernel::provider::ReasoningEffort>,
);

/// The entry of the person's configuration a mounted provider was built from.
#[derive(Clone)]
struct Selection {
    id: String,
    config: Option<Arc<atomcode_config::config::Config>>,
}

struct MountedProvider {
    model: String,
    request: std::sync::RwLock<RequestProvider>,
    /// `None` for a provider that came without a configuration: the one mounted first,
    /// which [`HostModels`] speaks for, and what a logout leaves.
    selection: Option<Selection>,
}

impl MountedProvider {
    fn new(
        provider: Arc<dyn LlmProvider>,
        effort: Option<atomcode_kernel::provider::ReasoningEffort>,
    ) -> Self {
        Self {
            model: provider.model_name().into(),
            request: std::sync::RwLock::new((provider, effort)),
            selection: None,
        }
    }

    fn chosen_by(mut self, config: Option<&crate::CodingAgentConfig>) -> Self {
        self.selection = config.map(|config| Selection {
            id: config.provider_name.clone(),
            config: config.subagent_config.clone(),
        });
        self
    }

    fn snapshot(&self) -> RequestProvider {
        self.request
            .read()
            .expect("mounted provider poisoned")
            .clone()
    }
}

#[async_trait]
impl LlmProvider for MountedProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn context_window(&self) -> u32 {
        self.snapshot().0.context_window()
    }
    fn default_max_output_tokens(&self) -> Option<u32> {
        self.snapshot().0.default_max_output_tokens()
    }

    fn compaction_window(&self) -> u32 {
        self.snapshot().0.compaction_window()
    }

    fn supports_vision(&self) -> bool {
        self.snapshot().0.supports_vision()
    }

    fn effort_levels(&self) -> Vec<String> {
        self.snapshot().0.effort_levels()
    }

    fn replays_reasoning(&self) -> bool {
        self.snapshot().0.replays_reasoning()
    }

    fn bind_session_id(&self, id: &str) {
        self.snapshot().0.bind_session_id(id);
    }

    fn request_snapshot(&self) -> Option<RequestProvider> {
        Some(self.snapshot())
    }

    async fn chat_stream(
        &self,
        messages: &[atomcode_kernel::message::Message],
        tools: &[atomcode_kernel::tool::ToolDef],
        options: &atomcode_kernel::provider::ChatOptions,
    ) -> Result<
        futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
        atomcode_kernel::stream::ProviderError,
    > {
        let (provider, effort) = self.snapshot();
        let mut options = options.clone();
        if !options.prefer_no_thinking {
            options.reasoning_effort = options.reasoning_effort.or(effort);
        }
        provider.chat_stream(messages, tools, &options).await
    }
}

pub(crate) async fn update_provider_effort(
    app: &mut App,
    slots: &ProviderSlots,
    provider: Arc<dyn LlmProvider>,
    config: &crate::CodingAgentConfig,
) -> Result<(), String> {
    let mounted = slots.mounted().ok_or("no mounted provider")?;
    if mounted.model_name() != provider.model_name() {
        return Err("effort update resolved a different model".into());
    }
    let layer = Layer::new()
        .patch("chat-options", chat_options_patch(config, true))
        .map_err(|error| error.to_string())?;
    app.patch(&layer).await.map_err(|error| error.to_string())?;
    *mounted.request.write().expect("mounted provider poisoned") =
        (provider, config.chat_options.reasoning_effort);
    Ok(())
}

/// What the host knows about models, handed to the tree at mount.
///
/// Three things the tree cannot work out for itself: which models exist (the
/// person's `config.toml` plus whatever the gateway wrote there at login), how
/// to BUILD one (auth, account, signing — the host's provider factory), and
/// which one this conversation is on.
///
/// Deliberately the ingredients rather than a finished `Models`: the catalog
/// also needs the live `ProviderSlots`, which does not exist until the mount is
/// under way.
pub struct HostModels {
    pub config: Arc<atomcode_config::config::Config>,
    pub providers: Arc<crate::SubagentModelProviders>,
    /// The selection id this conversation starts on. After `/model` the provider table
    /// knows better.
    pub current: String,
    /// The conversation's own model for the agents it delegates to, their spend recorded.
    pub delegated: Option<atomcode_review::SharedReviewProvider>,
}

/// The `models` seam, answered from what the host already had.
///
/// Note how little is new here: `logical_models()` is the catalog the settings
/// UI and `/model` already read, and `SubagentModelProviders` is the lazily
/// building, telemetry-wrapping resolver the chain used for
/// `task` since before this tree existed — including being reset on `/model` by
/// `refresh_subagent_tiers`. **Both engines resolve a model selection through
/// the same code**, which is the only way the two stay honest about it.
struct CodingModels {
    host: HostModels,
    slots: Arc<ProviderSlots>,
}

impl CodingModels {
    /// The id the conversation is on, together with the provider that serves it: read at
    /// once, so a `/model` in between cannot pair one model's id with the other.
    fn conversation(&self) -> (String, Option<Arc<MountedProvider>>) {
        let mounted = self.slots.mounted();
        let id = mounted
            .as_ref()
            .and_then(|mounted| mounted.selection.as_ref())
            .map_or_else(|| self.host.current.clone(), |chosen| chosen.id.clone());
        (id, mounted)
    }
}

#[async_trait]
impl atomcode_harness::seams::Models for CodingModels {
    fn list(&self) -> Vec<atomcode_harness::seams::ModelInfo> {
        self.slots
            .mounted()
            .and_then(|mounted| mounted.selection.as_ref()?.config.clone())
            .unwrap_or_else(|| self.host.config.clone())
            .logical_models()
            .into_iter()
            .map(|(id, m)| atomcode_harness::seams::ModelInfo {
                display_name: m.display_name.clone().unwrap_or_else(|| m.model.clone()),
                context_window: m.context_window,
                // Same rule `ProviderConfig::accepts_images` applies: an explicit
                // value wins, else the name heuristic. Reading it any other way
                // here would make the catalog disagree with what the provider
                // actually does.
                supports_vision: m
                    .supports_vision
                    .unwrap_or_else(|| atomcode_config::util::model_name_suggests_vision(&m.model)),
                capable_rank: m.capable_model,
                effort_levels: m.reasoning_effort_levels.clone().unwrap_or_default(),
                note: m.note.clone(),
                account: m.account.clone(),
                id,
            })
            .collect()
    }

    fn current(&self) -> Option<String> {
        Some(self.conversation().0)
    }

    async fn provider(&self, id: &str) -> Result<Arc<dyn LlmProvider>, String> {
        // `get` answers `Ok(None)` for "that is the host's own model" — the
        // collapse path the chain uses too. Serving the live slot rather than
        // building a second provider for the same endpoint keeps one set of
        // credentials in the process, which is what `/logout` relies on.
        //
        // The conversation's own as of now. The one it started on used to be asked for
        // here, so after `/model` a task told to use that one ran on the new model.
        let (current, mounted) = self.conversation();
        if id != current {
            if let Some(built) = self.host.providers.get(id)? {
                return Ok(built);
            }
        }
        if let Some(slot) = &self.host.delegated {
            return Ok(crate::parts::SlotProvider::of(slot.clone()));
        }
        mounted
            .map(|provider| provider as Arc<dyn LlmProvider>)
            .ok_or_else(|| "no provider is behind the `llm` seam".to_string())
    }
}

/// Hands the tree the host's catalog.
struct InjectModels(Arc<dyn atomcode_harness::seams::Models>);

#[async_trait]
impl Plugin for InjectModels {
    fn name(&self) -> &'static str {
        "models-host"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["models"]
    }
    fn description(&self) -> &'static str {
        "the models this host can build a provider for"
    }
    async fn apply(&self, ctx: &Context, _config: &serde_json::Value) -> Result<(), String> {
        let _ = ctx
            .provide::<atomcode_harness::seams::ModelsSvc>(self.0.clone())
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Put a newly built provider behind the `llm` seam.
///
/// Returns once the row has remounted, so the caller can rely on the next turn
/// using it. Between the unload and the remount `llm` is absent; a turn started
/// in that window would fail with "no llm provider", which is why the runtime
/// does this only while no turn is active.
/// `model` is the name the CONFIG asked for, not `next.model_name()`. A provider
/// factory may hand back something whose self-reported name does not match what
/// was requested — the test factories do exactly that — and the persona's
/// identity line should say what the person chose.
pub async fn swap_provider(
    app: &mut App,
    slots: &ProviderSlots,
    next: Arc<dyn LlmProvider>,
    model: &str,
) -> Result<(), String> {
    swap_provider_for(app, slots, next, model, None).await
}

/// As [`swap_provider`], carrying everything else that follows the model: the
/// persona's language, whether `read_file` may return pictures, and the request
/// options (reasoning effort, max tokens, temperature) the chain reads off the
/// new config when it reassembles.
pub async fn swap_provider_for(
    app: &mut App,
    slots: &ProviderSlots,
    next: Arc<dyn LlmProvider>,
    model: &str,
    config: Option<&crate::CodingAgentConfig>,
) -> Result<(), String> {
    // What the slot holds now, so a patch that does not land can be undone.
    // The slot is not bookkeeping: `CodingModels::provider` serves it to the
    // `models` seam, which is where a delegated child (`task`, `team`,
    // `code_review`) gets "the model this conversation is on". Swapping it
    // before the patch and leaving it there on failure puts the conversation on
    // one provider and its own children on another — with the model NAME still
    // reading as the old one, because that comes from the config the tree
    // mounted with.
    let previous = slots.mounted();
    let effort = config.and_then(|config| config.chat_options.reasoning_effort);
    let id = slots.insert_mounted(Arc::new(
        MountedProvider::new(next, effort).chosen_by(config),
    ));
    // Three rows, one patch, and the two extras are there for the same reason:
    // `App::patch` remounts only rows whose OWN entry changed, so a row that
    // captured something from the `llm` seam keeps what it captured.
    //
    //   persona-atomcode  bakes the model into its identity line — a swap that
    //                     moved only `llm` leaves the model reading a first line
    //                     that names the model it used to be. Only the model
    //                     changes; the identity it also carries stays.
    //   tool-code-review  holds the provider it hands the child reviewer — so
    //                     `/model` would move the conversation and leave the
    //                     reviewer on the old model, and `/logout` would leave
    //                     it holding the credentials. The logout criterion in
    //                     the differential fails the moment this line is gone.
    let restore = |error: String| {
        if let Some(previous) = previous.clone() {
            slots.insert_mounted(previous);
        }
        error
    };
    let mut layer = Layer::new()
        .patch("llm", LlmInjectedRow { provider_id: &id })
        .and_then(|layer| layer.patch("persona-atomcode", persona_patch(app, model, config)))
        .and_then(|layer| layer.patch("tool-code-review", CodeReviewModelPatch { model }))
        .map_err(|e| restore(e.to_string()))?;
    if let Some(entry) = app
        .tree()
        .entries
        .iter()
        .find(|entry| entry.id == "dsh-host")
    {
        let mut settings = entry.config.clone();
        settings["providerInstance"] = serde_json::json!(id);
        settings["model"] = serde_json::json!(model);
        settings["providerAvailable"] = serde_json::json!(model != NoProvider.model_name());
        if let Some(config) = config {
            settings["provider"] = serde_json::json!(config.provider_name);
            settings["reasoningEffort"] =
                serde_json::json!(config.chat_options.reasoning_effort.map(|e| e.as_str()));
        }
        layer = layer
            .patch("dsh-host", settings)
            .map_err(|e| restore(e.to_string()))?;
    }
    if let Some(config) = config {
        layer = layer.then(model_rows(config, true).map_err(&restore)?);
    }
    app.patch(&layer).await.map_err(|e| restore(e.to_string()))
}

/// What fills the `llm` seam after a logout.
///
/// Deactivating a provider is a SECURITY act — the credentials must stop living
/// in this process — and on the chain that means tearing the agent down, because
/// the provider is baked into the assembled chain. Here it does not: the
/// credentials live in the provider object, and the provider lives behind a
/// seam, so removing them is swapping what is behind it.
///
/// The seam cannot simply be emptied: rows that `inject` `llm` would be
/// unloaded with it. So it is filled with something that holds nothing and
/// refuses everything. In practice nothing calls it — the runtime marks itself
/// unavailable and rejects a turn before it reaches the agent — but a
/// placeholder that silently succeeded would be a much worse thing to be wrong
/// about than one that says why.
struct NoProvider;

#[async_trait]
impl LlmProvider for NoProvider {
    fn model_name(&self) -> &str {
        "(signed out)"
    }
    async fn chat_stream(
        &self,
        _messages: &[atomcode_kernel::message::Message],
        _tools: &[atomcode_kernel::tool::ToolDef],
        _options: &atomcode_kernel::provider::ChatOptions,
    ) -> Result<
        futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
        atomcode_kernel::stream::ProviderError,
    > {
        Err(atomcode_kernel::stream::ProviderError {
            retryable: false,
            message: "signed out: no provider is configured".into(),
            http_status: None,
            code: None,
            retry_after_secs: None,
        })
    }
}

/// Take the credentials out of the tree without taking the agent with them.
///
/// The counterpart of [`swap_provider`], and the reason a logout does not have
/// to end a session on this engine: the agent, its conversation and its handle
/// all survive, and a later login is another swap.
/// A provider holding nothing and refusing everything: what stands in any slot a
/// logout empties.
pub(crate) fn signed_out_provider() -> Arc<dyn LlmProvider> {
    Arc::new(NoProvider)
}

pub async fn deactivate_provider(app: &mut App, slots: &ProviderSlots) -> Result<(), String> {
    swap_provider(app, slots, Arc::new(NoProvider), "(signed out)").await
}

/// Hands the tree whichever provider its config names.
/// The row that serves a provider the host already built, by id.
///
/// Public for a host composing its own tree — its own front end, its own layer
/// order — that still builds the provider itself, because building one takes
/// credentials, gateway signing and subagent tiers a tree must not handle.
/// Register one per [`ProviderSlots`] table and lay [`provider_layer`]; from
/// then on [`swap_provider`] and [`deactivate_provider`] work on that tree as
/// they do on a mounted one, provided coding's `persona-atomcode` and
/// `tool-code-review` rows are in it (disabled is fine) — a swap re-points those
/// two as well, and a patch cannot address a row no layer inserted.
pub struct InjectProvider(Arc<ProviderSlots>);

impl InjectProvider {
    pub fn new(slots: Arc<ProviderSlots>) -> Self {
        Self(slots)
    }
}

/// The layer that puts [`InjectProvider`] behind the `llm` seam, serving
/// `provider_id`. What [`mount_hosted`] lays for itself, for a host laying its
/// own.
pub fn provider_layer(provider_id: &str) -> Result<Layer, String> {
    Layer::new()
        .swap("llm", "llm-injected")
        .patch("llm", LlmInjectedRow { provider_id })
        .map_err(|e| e.to_string())
}

#[derive(serde::Deserialize)]
struct LlmRow {
    provider_id: String,
}

#[async_trait]
impl Plugin for InjectProvider {
    fn name(&self) -> &'static str {
        "llm-injected"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["llm"]
    }
    fn description(&self) -> &'static str {
        "the provider the host built, named by id so a patch can change it"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let row: LlmRow =
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?;
        let provider = self
            .0
            .get(&row.provider_id)
            .ok_or_else(|| format!("no provider registered as `{}`", row.provider_id))?;
        // What replacing a row costs: the generic `llm` rows describe how a
        // model gets switched in THEIR product (an env var and a restart, or a
        // `--patch` file). This row displaced them and said nothing, so
        // `describe_self` had no entry for the one question people actually ask
        // — and the agent filled the gap by repeating the harness binary's
        // story, telling a user to edit config and restart when `/model` was
        // right there. Same failure as the persona: displacing a row means
        // inheriting what it was responsible for.
        let model = provider.model_name().to_string();
        atomcode_harness::plugins::self_knowledge::describes(
            ctx,
            "model",
            5,
            format!(
                "MODEL — this conversation runs `{model}`. The person switches it with \
                 `/model` (or `--model` at launch); it takes effect on the next turn and \
                 does NOT restart the session or lose the conversation. You cannot switch \
                 it yourself. To run delegated work on another model, a delegation tool \
                 that takes a `model` id (its description says whether it does) can \
                 name one; \
                 `describe_self(aspect=\"models\")` lists what is available."
            ),
        );
        let _ = ctx
            .provide::<atomcode_harness::seams::LlmSvc>(provider)
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Every row this crate owns, for a host that is assembling a coding product.
///
/// Separate from [`mount_swappable`] because the two hosts differ in exactly
/// two ways and this is neither of them: which front end drives the agent, and
/// where the provider comes from. Both mount `CODING_DEFAULTS` and `CODING_ROWS`
/// and both need these five rows to instantiate them — a row list naming a
/// plugin nobody registered fails to mount, which is the failure this function
/// exists to keep out of a second host's assembly.
///
/// The two rows at the end are registered and NOT in [`CODING_ROWS`], which is
/// deliberate and documented there: for them, mounting is enabling. `datalog`
/// writes a full transcript of every request to the user's disk; `cc-hooks`
/// runs the person's own external commands. Both are inert until a host inserts
/// the row.
///
/// `InjectProvider` and `InjectModels` are absent on purpose: they carry
/// per-mount state (the provider table one host built), so they belong to
/// whoever mounts rather than to the catalog.
pub fn plugins() -> Vec<Arc<dyn Plugin>> {
    plugins_for_session(Default::default())
}

fn plugins_for_session(auto_project: crate::policy_rows::AutoProject) -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(VerifyCadencePlugin),
        Arc::new(CodingPersonaPlugin),
        Arc::new(ExecutionPolicyPlugin),
        Arc::new(SkillCatalogPlugin),
        Arc::new(SkillFirstPlugin),
        Arc::new(DatalogPlugin),
        Arc::new(CcHooksPlugin),
        Arc::new(ChatOptionsPlugin),
        Arc::new(crate::session_reference::SessionReferencePlugin),
        // This product's own gate rows. They used to live in the harness's
        // `plugins/policy.rs` while only this assembly ever mounted them —
        // judging what counts as out of bounds is the product's call, and the
        // mechanism's job is the waterfall and the approval seam they hang
        // from. Here rather than in `mount` because an external assembler takes
        // this list and expects it to be everything this crate brings.
        Arc::new(crate::policy_rows::CredentialShellPlugin),
        Arc::new(crate::policy_rows::WriteApprovalPlugin(auto_project)),
        Arc::new(crate::policy_rows::BashWorkspacePlugin),
        Arc::new(crate::git_index_policy::GitIndexPlugin),
        // Every tool call states its reason in one line, for the person reading
        // the transcript. This product's call, not the mechanism's: what a tool
        // call should say about itself is a presentation decision
        // (`docs/adr/0024`, and `tool_intent`'s own module doc).
        Arc::new(crate::tool_intent::ToolIntentPlugin),
        Arc::new(crate::context_maintenance::ContextMaintenancePlugin),
        // The review specialization's rows. Here, not in the harness: which
        // reviewer and which reviewer prompt is this product's answer, and the
        // mechanism must not depend on a specialization to offer `/review`.
        Arc::new(crate::review_rows::ReviewToolPlugin),
        Arc::new(crate::review_rows::ReviewPersonaPlugin),
    ]
}

/// The harness catalog with this crate's rows added — every row a coding tree
/// can name. [`plugins`] alone is what this crate brings; a tree built from
/// [`CODING_DEFAULTS`] also names rows the harness provides, and the review
/// rows it inserts (`tool-code-review`) are this crate's, not the harness's.
pub fn catalog() -> atomcode_plexus::PluginRegistry {
    catalog_with_dsh(crate::dsh::DshHost(None), Default::default())
}

fn catalog_with_dsh(
    dsh: crate::dsh::DshHost,
    auto_project: crate::policy_rows::AutoProject,
) -> atomcode_plexus::PluginRegistry {
    let mut registry = atomcode_harness::plugins::catalog();
    registry.register(Arc::new(dsh));
    for row in plugins_for_session(auto_project) {
        registry.register(row);
    }
    registry
}

/// Mount a coding assembly on the harness and take its driver handle.
///
/// Returns the handle AND the `App`, because the tree must outlive the handle:
/// dropping the `App` unloads every row, and the next command would reach a
/// conversation whose services are gone.
pub async fn mount(
    working_dir: &Path,
    dirs: &atomcode_capabilities::ProductDirs,
    presence: Presence,
    provider: Arc<dyn LlmProvider>,
    extra_layers: &[Layer],
) -> Result<(AgentHandle, App), String> {
    let (handle, app, _) =
        mount_swappable(working_dir, dirs, presence, provider, None, extra_layers).await?;
    Ok((handle, app))
}

/// As [`mount`], but the caller keeps the provider table.
///
/// Holding it is what makes a later `/model` a patch rather than a rebuild —
/// see [`ProviderSlots`] and [`swap_provider`]. A caller that never switches
/// models can use [`mount`] and ignore it.
pub async fn mount_swappable(
    working_dir: &Path,
    dirs: &atomcode_capabilities::ProductDirs,
    presence: Presence,
    provider: Arc<dyn LlmProvider>,
    models: Option<HostModels>,
    extra_layers: &[Layer],
) -> Result<(AgentHandle, App, Arc<ProviderSlots>), String> {
    mount_hosted(
        working_dir,
        dirs,
        presence,
        provider,
        models,
        HostState::default(),
        extra_layers,
    )
    .await
}

/// The primary adapter and its metered summary wrapper are updated together.
#[derive(Clone)]
pub struct CompactionProviders {
    pub primary: Arc<dyn LlmProvider>,
    pub summary: Arc<dyn LlmProvider>,
}

pub type SharedCompactionProviders = Arc<std::sync::RwLock<Option<CompactionProviders>>>;

/// What the coding runtime hands a tree beyond its provider: the session it
/// continues, and the lifecycle hooks it already built against that session.
///
/// See [`crate::host_rows`] for how each becomes a row.
#[derive(Default)]
pub struct HostState {
    pub(crate) quality: Option<Arc<crate::quality::QualityControl>>,
    pub session: crate::host_rows::SessionSeed,
    pub hooks: Option<Arc<crate::host_rows::HostHooks>>,
    /// The person's live switches, and the session grants plan mode keeps for
    /// MCP tools. Absent for a host with no switches: the tree keeps the
    /// harness's mount-time rows.
    pub modes: Option<HostModes>,
    /// The person's on/off over individual tools, held here so it survives the
    /// tree being rebuilt (`tools-host`). Absent means the catalog's switches
    /// live and die with the tree, which is right for a tree nobody rebuilds.
    pub tool_switches: Option<Arc<atomcode_harness::seams::ToolSwitches>>,
    /// The runtime's per-mount permission projection, shared by the catalog and gate.
    pub permission_settings: Option<crate::permission_settings::PermissionSettings>,
    /// Where `tools-host` publishes the catalog it built, for a host that has
    /// to answer a front end about what the model can call.
    pub tool_catalog_slot: Arc<std::sync::RwLock<Option<Arc<atomcode_harness::seams::ToolBox>>>>,
    /// Tool middleware the host built (telemetry, the AtomGit push label).
    pub middleware: Option<Arc<crate::host_rows::HostMiddleware>>,
    /// The person's `hooks.json` engine, as the host loaded it — plugin hooks,
    /// session id and transcript path included. `None` when there are no hooks.
    pub cc_hooks: Option<Arc<atomcode_capabilities::cc_hooks::CCExternalHooks>>,
    /// Where the datalog writes, when the person turned it on.
    pub datalog: Option<atomcode_config::config::DatalogConfig>,
    /// The session context block, and the system prompt a continued session
    /// was stored with (its git section is kept).
    pub session_context: Option<HostContext>,
    /// Tools the runtime built around its own controllers.
    pub tools: Vec<Arc<dyn atomcode_kernel::tool::Tool>>,
    /// The skill registry the runtime loaded, its prompt catalog, and where it
    /// looked.
    pub skills: Option<crate::host_rows::LoadedSkills>,
    /// The runtime's own capabilities — goal, loop, the local-context queue,
    /// the policy intervention — offered as commands a person runs
    /// (`docs/adr/0021` §3, §10).
    pub(crate) runtime_commands: Option<Arc<dyn crate::runtime::RuntimeCommands>>,
    /// `Some` when the driver shows the turn a background completion starts
    /// ([`crate::CodingAgentConfig::background_wakeups`]): the jobs the runtime
    /// will wake the model for. Decides what the `capability-commands` row
    /// tells the model about waiting, and lets it remind a model still polling.
    pub(crate) background_waits: Option<crate::background_jobs::BackgroundWaits>,
    /// [`crate::CodingAgentConfig::bash_timeout_action`] is `background`.
    pub(crate) keep_timed_out_commands: bool,
    /// Row edits the runtime's own options call for (a capability switched off,
    /// a directory to resolve against).
    pub rows: Layer,
    /// The runtime's MCP registry, published into the tree by `mcp-host`.
    pub(crate) mcp: Option<crate::host_rows::McpPublication>,
    /// The same registry's connection events, metered by `mcp-telemetry`.
    /// `Some` only when the host has both MCP and a telemetry sink.
    pub(crate) mcp_telemetry: Option<crate::host_rows::McpConnectMeter>,
    /// What the person chose this conversation to run, when the host knows it.
    ///
    /// Not `provider.model_name()`: a provider may report something other than
    /// what was asked for — a gateway alias, a test double — and the identity
    /// line, the model catalog entry and `describe_self` should say what the
    /// person picked. `swap_provider_for` has always passed the configured name
    /// for the same reason; this is the other half of it, at mount.
    pub model: Option<String>,
    pub(crate) reasoning_effort: Option<atomcode_kernel::provider::ReasoningEffort>,
    /// The provider a requested compaction's summary is written with.
    pub summary_provider: Option<SharedCompactionProviders>,
    /// `[compaction].summary_model` — the model selection id the compaction
    /// summary is written with, so the drain bill can land on a cheap account.
    /// `None` keeps the side-provider default.
    pub compaction_summary_model: Option<String>,
    /// The host-injected `SubagentModelProviders` the selection id builds
    /// through — signing, product dirs, usage recording and telemetry handled
    /// once, not re-resolved in the row. `None` when the host built no subagent
    /// chain.
    pub compaction_summary_providers: Option<Arc<crate::config::SubagentModelProviders>>,
    /// The native snapshot writer a committed compaction is stored through.
    pub compaction_checkpoint: Option<Arc<atomcode_capabilities::session::SnapshotHook>>,
    /// Where CodingPlan usage windows come from, when this host has an account.
    pub rate_limit_source: Option<Arc<dyn crate::rate_limit::RateLimitWindowSource>>,
    /// The settings file this runtime was configured from, when it was.
    pub config_file: Option<std::path::PathBuf>,
    /// Who the agent says it is. The default is this product's own.
    pub identity: crate::persona::ProductIdentity,
    /// The language this runtime was configured to speak — `[language]`, as the
    /// host resolved it. A row that writes words the model reads (the `/worklog`
    /// template) asks for it here, so it never reaches for the process-wide i18n
    /// cache: a command is registered by a row, and a row answers from what it was
    /// configured with. `None` is the ordinary "no preference" — replies follow
    /// the conversation.
    pub language: Option<atomcode_config::locale::Locale>,
    /// Rows the host wrote, registered alongside coding's own.
    ///
    /// What `extra_layers` may name. Without this a host could reorder, patch
    /// and disable coding's rows but never add one of its own: a layer naming a
    /// plugin nobody registered fails to mount, and the registry is built in
    /// here, out of the caller's reach. That was the whole of what kept this
    /// entry closed to a product outside this workspace.
    ///
    /// A name already taken — by the harness's catalog, by [`plugins`], by the
    /// rows above, or by another of these — is refused rather than registered.
    /// Replacing one of coding's rows is a patch pointing that row at a
    /// differently named plugin (`[[patch]]` `id = "persona-atomcode"`
    /// `name = "my-persona"`), which keeps the row's id, its place in the tree,
    /// and every patch aimed at it.
    ///
    /// A host running [`crate::CodingRuntime`] rather than calling this itself
    /// fills it through `PrepareOptions.host_plugins` ([`crate::HostPlugins`]):
    /// the runtime puts those plugins here and their layers last in
    /// `extra_layers`, on every tree it builds, so they survive undo, restore,
    /// reprepare and `/model`. For example, a persona of the host's own and a
    /// narrower catalog:
    ///
    /// ```ignore
    /// let host = HostPlugins::new()
    ///     .with_plugin(Arc::new(HostPersona)) // name() == "host-persona"
    ///     .with_layer(
    ///         Layer::new()
    ///             .swap("persona-atomcode", "host-persona")
    ///             .disable("code-graph")
    ///             .patch("tools", json!({ "exclude": ["schedule_wakeup", "mcp__github__*"] }))?,
    ///     );
    /// let prepare = PrepareOptions { host_plugins: host, ..PrepareOptions::default() };
    /// ```
    ///
    /// Which of coding's rows stay put for a host is [`crate::host`]'s to say;
    /// `docs/tool-catalog-policy.md` has the whole of it.
    pub plugins: Vec<Arc<dyn atomcode_plexus::Plugin>>,
    /// `[web_search] api_key`. Handed to `tool-web` as a plugin instance, never
    /// as row config — a config tree is printed verbatim, a credential must not be.
    pub web_search_api_key: Option<String>,
    /// A front end outside the App, fed by the `front-end-feed` row.
    pub front_end: Option<Arc<crate::front_end::FrontEnd>>,
    /// See [`PrepareOptions::restrict_undecided_projects`](crate::parts::PrepareOptions).
    pub restrict_undecided_projects: bool,
    /// The provider a delegated agent inheriting the conversation's model runs
    /// on, billed to the session apart from it.
    pub delegated_llm: Option<Arc<dyn LlmProvider>>,
    /// Where delegated agents' turns go as `Team` events, for the shipped panel.
    pub(crate) team_events: Option<crate::team_progress::TeamSink>,
}

/// See [`crate::host_rows::SessionContextPlugin`].
pub struct HostContext {
    pub hook: Arc<atomcode_capabilities::session::SessionContextHook>,
    pub stored: Option<String>,
}

/// The switches `set_mode` writes, handed to the rows that obey them.
pub struct HostModes {
    pub(crate) auto_project: crate::policy_rows::AutoProject,
    pub modes: atomcode_harness::seams::Modes,
    pub plan_mcp_grants: Arc<dyn atomcode_capabilities::tools::PermissionStore>,
    /// Every other "always allow", in the store the approval seam remembers into.
    pub approval_grants: Arc<dyn atomcode_capabilities::tools::PermissionStore>,
    pub project_rules: Option<Arc<dyn atomcode_capabilities::tools::approval::ProjectRuleStore>>,
}

impl HostState {
    /// What a host outside this workspace fills: the rows it wrote, and nothing
    /// else. The other fields are this runtime's own wiring — its session store,
    /// its MCP publication, the switches `set_mode` writes — and three of them
    /// are crate-private, so `..Default::default()` is not available out there.
    pub fn with_plugins(plugins: Vec<Arc<dyn atomcode_plexus::Plugin>>) -> Self {
        Self {
            plugins,
            ..Default::default()
        }
    }
}

/// Where a session in `working_dir` keeps the tool outputs it spilled — the
/// `tool-output-artifact` row's `dir`, named once for the template and for the
/// runtime's patch of that row: `<project dir>/artifacts`.
pub(crate) fn artifacts_dir(
    working_dir: &Path,
    dirs: &atomcode_capabilities::ProductDirs,
) -> std::path::PathBuf {
    dirs.project(working_dir).join("artifacts")
}

/// As [`mount_swappable`], carrying the runtime's own state into the tree.
///
/// `dirs` is where the product keeps its data. It is said to the tree once, as
/// the `product-dirs` row, and every row that persists or guards anything reads
/// it from there — this is the only place a coding tree learns it.
pub async fn mount_hosted(
    working_dir: &Path,
    dirs: &atomcode_capabilities::ProductDirs,
    presence: Presence,
    provider: Arc<dyn LlmProvider>,
    models: Option<HostModels>,
    host: HostState,
    extra_layers: &[Layer],
) -> Result<(AgentHandle, App, Arc<ProviderSlots>), String> {
    let compose_started = std::time::Instant::now();
    let (registry, tree, providers) = compose_hosted(
        working_dir,
        dirs,
        presence,
        provider,
        models,
        host,
        extra_layers,
    )?;
    crate::runtime::record_startup_phase("compose", compose_started.elapsed(), None);
    atomcode_capabilities::tools::output_artifact::ArtifactStore::new(artifacts_dir(
        working_dir,
        dirs,
    ))
    .prune_in_background();
    let mut app = App::new(registry, tree);
    let mount_started = std::time::Instant::now();
    let mounted = app.start().await;
    crate::runtime::record_startup_phase(
        "app_start",
        mount_started.elapsed(),
        Some(mounted.is_ok()),
    );
    mounted.map_err(|e| e.to_string())?;
    let handle = app
        .context()
        .service::<atomcode_harness::seams::AgentHandleSvc>()
        .ok_or("the `ui-handle` row must provide a handle")?
        .take()
        .ok_or("the handle, once")?;
    Ok((handle, app, providers))
}

/// Whether the tree [`mount_hosted`] would build composes, without mounting a
/// single row.
///
/// For a runtime that starts with no provider to mount on: the rows a host
/// brought (`HostState.plugins`, `extra_layers`) are still checked when it
/// starts, rather than the first time a provider arrives. The three refusals
/// are the ones a mount would give, in its words — a name already taken, a row
/// naming a plugin nobody registered, a patch aimed at a row nobody inserted —
/// because they come from the same composition.
pub(crate) fn check_hosted(
    working_dir: &Path,
    dirs: &atomcode_capabilities::ProductDirs,
    presence: Presence,
    models: Option<HostModels>,
    host: HostState,
    extra_layers: &[Layer],
) -> Result<(), String> {
    let (registry, tree, _) = compose_hosted(
        working_dir,
        dirs,
        presence,
        signed_out_provider(),
        models,
        host,
        extra_layers,
    )?;
    // `App::start` asks the same question first, before it mounts anything.
    for entry in tree.active() {
        if registry.get(&entry.name).is_none() {
            return Err(atomcode_plexus::PlexusError::UnknownPlugin {
                entry: entry.id.clone(),
                plugin: entry.name.clone(),
            }
            .to_string());
        }
    }
    Ok(())
}

/// The registry and the tree [`mount_hosted`] starts: everything up to the
/// mount itself, which is what [`check_hosted`] shares with it.
fn compose_hosted(
    working_dir: &Path,
    dirs: &atomcode_capabilities::ProductDirs,
    presence: Presence,
    provider: Arc<dyn LlmProvider>,
    models: Option<HostModels>,
    host: HostState,
    extra_layers: &[Layer],
) -> Result<
    (
        atomcode_plexus::PluginRegistry,
        ConfigTree,
        Arc<ProviderSlots>,
    ),
    String,
> {
    let model = host
        .model
        .clone()
        .unwrap_or_else(|| provider.model_name().to_string());
    let (providers, provider_id) = ProviderSlots::new(provider);
    if let Some(mounted) = providers.mounted() {
        mounted
            .request
            .write()
            .expect("mounted provider poisoned")
            .1 = host.reasoning_effort;
    }
    let artifacts = artifacts_dir(working_dir, dirs);
    // The two halves of one rule. Attended: no `root`, so the fs world is not
    // fenced and a target next door reaches `tool-write-approval`, which asks.
    // Headless: fenced, and the `approval` row stays the `deny-risky` one that
    // refuses without asking — there is nobody to ask.
    //
    // Only the fence. Which row answers `approval` is not presence-dependent and
    // is settled once, in `CODING_DEFAULTS`: base's never-asks row is off in both
    // modes because `ui-handle` claims that seam and round-trips the driver, and
    // mounting `ui-handle` at all means a driver is present.
    //
    // A checkout a person stepped into is the third case, and the reason this
    // is not `match presence` alone: `/worktree` is already a deliberate step
    // into a tree of one's own, so **mutations** stop at that tree whether or
    // not somebody is there to ask. Reads stay open, which is what makes the
    // boundary livable — a dependency cache, a sibling repository and `~` are
    // still readable, and the only thing a person can notice is a refused
    // change. The toolchain's scratch space is not a change to the checkout, so
    // the machine's temp directory stays writable.
    //
    // Which checkout that is, is [`is_a_linked_worktree`]'s question, and it is
    // asked about the directory rather than of the person: the runtime rebuilds
    // a tree on every reprepare, including the `/cd` that follows `/worktree`,
    // so the rule has to hold for the directory it is handed and not for an
    // event that has already been and gone.
    // Rebuilt from the effective registry on every mount, so disabled or
    // replaced skills do not leave stale grants in the next execution world.
    let skill_reads: Vec<std::path::PathBuf> = host
        .skills
        .as_ref()
        .map(|loaded| {
            loaded
                .registry
                .all()
                .iter()
                .filter_map(|skill| {
                    let path = &skill.source_path;
                    if path.file_name().is_some_and(|name| name == "SKILL.md") {
                        path.parent().map(std::path::Path::to_path_buf)
                    } else {
                        Some(path.clone())
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let readable: Vec<&std::path::Path> = skill_reads.iter().map(|p| p.as_path()).collect();
    let boundary = if is_a_linked_worktree(working_dir) {
        let mut writable = vec![std::env::temp_dir()];
        // Windows spells the same place twice, and a build that picked the
        // other spelling would find its scratch pad refused.
        for var in ["TEMP", "TMP"] {
            if let Some(dir) = std::env::var_os(var) {
                let dir = std::path::PathBuf::from(dir);
                if !writable.iter().any(|known| known == &dir) {
                    writable.push(dir);
                }
            }
        }
        let extra: Vec<&std::path::Path> = writable.iter().map(|dir| dir.as_path()).collect();
        Layer::new()
            .patch(
                "fs",
                FsWorldPatch {
                    root: Some(working_dir),
                    writes_only: true,
                    also_writable: extra,
                    also_readable: readable.clone(),
                },
            )
            .map_err(|e| e.to_string())?
    } else {
        match presence {
            Presence::Attended => Layer::new()
                .patch(
                    "fs",
                    FsWorldPatch {
                        root: None,
                        writes_only: false,
                        also_writable: Vec::new(),
                        also_readable: readable.clone(),
                    },
                )
                .map_err(|e| e.to_string())?,
            Presence::Headless => Layer::new()
                .patch(
                    "fs",
                    FsWorldPatch {
                        root: Some(working_dir),
                        writes_only: false,
                        also_writable: Vec::new(),
                        also_readable: readable.clone(),
                    },
                )
                .map_err(|e| e.to_string())?,
        }
    };
    // Built, not formatted. A working directory is whatever the person made, and
    // a `{:?}` of it writes a control character as `\u{7f}` — which is not TOML,
    // and the layer then fails to parse a long way from whoever set the path.
    // `toml_string` exists to dodge that; serializing the row's own shape means
    // there is nothing to dodge.
    let scoped = Layer::new()
        .patch(
            "product-dirs",
            ProductDirsPatch {
                user: dirs.user(),
                project_dir_name: dirs.project_dir_name(),
                home_dir_name: dirs.home_dir_name(),
                // The host's *choice* about where sessions live, not the
                // resolved path: without it the rows fall back to
                // `<user>/sessions` and the catalogue and the session contents
                // end up in two different trees.
                sessions_root: dirs.sessions_root_override(),
            },
        )
        .map_err(|e| e.to_string())?
        .when(models.is_some(), |layer| {
            // With a catalog, the two rows that need one come on; without, they
            // stay down and `task`/`team` run on the conversation's model, which
            // is what they did before the seam existed.
            layer.enable("models-host").enable("llm-utility-selected")
        })
        .then(boundary)
        .patch(
            "agent-loop",
            AgentLoopPatch {
                working_dir,
                max_rounds: RUNAWAY_FUSE_ROUNDS,
            },
        )
        .map_err(|e| e.to_string())?
        .swap("llm", "llm-injected")
        .patch(
            "llm",
            LlmInjectedRow {
                provider_id: &provider_id,
            },
        )
        .map_err(|e| e.to_string())?;
    // `infra`, not `base`: the machine is the harness's, the product decisions
    // are this crate's. See [`CODING_DEFAULTS`] for why that is not the same as
    // taking base and patching it.
    let mut layers = vec![atomcode_harness::bundle::infra().map_err(|e| e.to_string())?];
    layers.push(Layer::from_toml(CODING_DEFAULTS).map_err(|e| e.to_string())?);
    layers.push(scoped);
    layers.push(
        Layer::from_toml(&coding_overlay_for(
            working_dir,
            &artifacts,
            presence,
            &model,
            &host.identity,
        ))
        .map_err(|e| e.to_string())?,
    );
    // The session is the runtime's: its id, and its log in the session store,
    // appended by `session-store` under the runtime's lease and replayed by
    // `session-native`. The harness's own `session` row would mint an id.
    // With live switches, plan mode is the product's and is always mounted — it
    // decides per call whether it is on. Patched in place so it keeps
    // `plan-mode`'s position, ahead of the approval gates: a write plan mode
    // refuses must not first be asked about.
    let mut hosted = Layer::new()
        .swap("session", "session-native")
        // In the persistence row's place, ahead of the agent that resumes from
        // it: a row inserted at the end would mount after `ui-handle` had
        // already created the agent.
        .when(host.session.stored.is_some(), |layer| {
            layer
                .swap("session-persistence-jsonl", "session-store")
                .enable("session-persistence-jsonl")
        })
        // With live switches, plan mode is the product's and is always mounted
        // — it decides per call whether it is on.
        .when(host.modes.is_some(), |layer| {
            layer
                .swap("plan-mode", "plan-mode-live")
                .enable("plan-mode")
                .insert(Entry::named("modes-host"))
                .insert(Entry::named("grants-host"))
        })
        .when(host.cc_hooks.is_some(), |layer| {
            layer.swap("cc-hooks", "cc-hooks-host").enable("cc-hooks")
        })
        .when(host.session_context.is_some(), |layer| {
            layer.swap("project-instructions", "session-context")
        })
        // config_rows patches this row even for a model-only host. Mounting
        // an empty list is valid; omitting the row made that assembly fail.
        .insert(Entry::named("host-tools"))
        .when(host.skills.is_some(), |layer| {
            layer
                .swap("skills", "skills-host")
                .disable("skill-catalog-inline")
        })
        .when(host.tool_switches.is_some(), |layer| {
            layer.swap("tools", "tools-host")
        })
        .when(host.runtime_commands.is_some(), |layer| {
            layer.insert(Entry::named("capability-commands"))
        })
        // Only where sessions are kept: the recap reads the store, so a runtime
        // with none has nothing for it to say (`WorklogPlugin`).
        .when(host.session.stored.is_some(), |layer| {
            layer.insert(Entry::named("worklog"))
        })
        // Unconditional, unlike the recap: writing the instruction file needs a
        // repository and a model, which any assembly that gets this far has.
        .insert(Entry::named("init"))
        .insert(Entry::named("builtin-tool-search"))
        .when(host.mcp.is_some(), |layer| {
            layer.swap("mcp", "mcp-host").enable("mcp")
        })
        .when(host.mcp_telemetry.is_some(), |layer| {
            layer.insert(Entry::named("mcp-telemetry"))
        })
        .when(host.delegated_llm.is_some(), |layer| {
            layer.insert(Entry::named("llm-delegated-host"))
        })
        .when(host.team_events.is_some(), |layer| {
            layer.insert(Entry::named("team-progress"))
        })
        .when(host.compaction_checkpoint.is_some(), |layer| {
            layer.insert(Entry::named("native-compaction-checkpoint"))
        })
        .when(host.summary_provider.is_some(), |layer| {
            layer.swap("compaction-tail", "compaction-coding")
        })
        .when(host.config_file.is_some(), |layer| {
            layer.insert(Entry::named("config-file"))
        })
        .when(host.web_search_api_key.is_some(), |layer| {
            layer.swap("tool-web", "tool-web-keyed")
        })
        .when(host.front_end.is_some(), |layer| {
            layer.insert(Entry::named("front-end-feed"))
        });
    // The terminal can ask on first open. A subsequent /cd or resume into
    // an undecided project must not inherit the previous project's trust.
    // Not read off `front_end`: an editor has one too, and no such question.
    if host.restrict_undecided_projects {
        hosted = hosted
            .patch(
                "tool-write-approval",
                serde_json::json!({
                    "working_dir": working_dir.to_string_lossy(),
                    "restrict_undecided": true,
                }),
            )
            .map_err(|e| e.to_string())?;
    }
    if let Some(datalog) = host.datalog.as_ref() {
        hosted = hosted
            .insert(
                Entry::named("datalog")
                    .with(DatalogPatch {
                        working_dir,
                        model: &model,
                        dir: datalog.dir.as_deref(),
                    })
                    .map_err(|e| e.to_string())?,
            )
            .clone();
    }
    if let Some(hooks) = host.hooks.as_ref() {
        hosted = hosted.then(hooks.rows());
    }
    if let Some(middleware) = host.middleware.as_ref() {
        hosted = hosted.then(middleware.rows());
    }
    if host.quality.is_some() {
        hosted = hosted.insert(atomcode_plexus::Entry::named("quality-host"));
    }
    layers.push(hosted.then(host.rows.clone()));
    for layer in extra_layers {
        layers.push(layer.clone());
    }
    let tree = ConfigTree::from_layers(layers).map_err(|e| e.to_string())?;

    // The five approval gates now come from `plugins::catalog()` with everything
    // else: they ask through the `approval` seam and call the same L1 decision
    // functions the kernel middleware calls, so nothing about them is specific
    // to this product. Registering them here would have kept the harness binary
    // and every other assembly from ever mounting them.
    //
    // What IS registered here is what this crate owns: the coding discipline.
    let mut registry = catalog_with_dsh(
        crate::dsh::DshHost(
            host.session
                .id
                .clone()
                .zip(host.runtime_commands.clone())
                .map(|(session, commands)| crate::dsh::SessionMount {
                    session,
                    commands,
                    resume: host.session.resume,
                    stored: host
                        .session
                        .stored
                        .as_ref()
                        .map(|stored| (stored.store.clone(), stored.status.clone())),
                    cwd: working_dir.to_path_buf(),
                    background_start: host.front_end.is_some(),
                }),
        ),
        host.modes
            .as_ref()
            .map(|m| m.auto_project.clone())
            .unwrap_or_default(),
    );
    registry.register(Arc::new(InjectProvider(providers.clone())));
    if let Some(control) = host.quality.clone() {
        registry.register(Arc::new(crate::quality::QualityPlugin {
            control,
            cwd: working_dir.to_path_buf(),
            evidence_root: dirs.user().join("quality-evidence"),
        }));
    }
    if let Some(stored) = host.session.stored.clone() {
        registry.register(Arc::new(crate::session_store::SessionStorePlugin(stored)));
    }
    // Only where a runtime keeps a session store: a day recap is *about* the
    // store, and one with nothing to read would say "no work" over a history it
    // never looked at. Read before `host.session` moves below, and the same
    // condition `session-store` is mounted under, one line away.
    let keeps_sessions = host.session.stored.is_some();
    registry.register(Arc::new(crate::host_rows::SessionNativePlugin(
        Arc::new(host.session),
        host.identity.clone(),
    )));
    if keeps_sessions {
        registry.register(Arc::new(crate::host_rows::WorklogPlugin {
            language: host.language,
            identity: host.identity.clone(),
        }));
    }
    // Unconditional, unlike `/worklog`: writing the instruction file needs a
    // repository and a model, both of which any assembly that gets this far
    // has, and nothing it reads is kept by this runtime.
    registry.register(Arc::new(crate::host_rows::InitPlugin {
        language: host.language,
        config_file: host.config_file.clone(),
    }));
    if let Some(switches) = host.tool_switches.clone() {
        registry.register(Arc::new(crate::host_rows::ToolsHostPlugin {
            switches,
            slot: Some(host.tool_catalog_slot.clone()),
            permissions: host.permission_settings.clone(),
        }));
    }
    registry.register(Arc::new(crate::host_rows::KernelHooksPlugin(
        host.hooks.unwrap_or_default(),
    )));
    registry.register(Arc::new(crate::host_rows::RateLimitCodingPlugin(
        host.rate_limit_source.clone(),
    )));
    registry.register(Arc::new(crate::host_rows::KernelMiddlewarePlugin(
        host.middleware.unwrap_or_default(),
    )));
    if let Some(slot) = host.summary_provider {
        registry.register(Arc::new(crate::host_rows::CompactionCodingPlugin {
            providers: slot,
            summary_model: host.compaction_summary_model.clone(),
            summary_providers: host.compaction_summary_providers.clone(),
        }));
    }
    if let Some(front_end) = host.front_end {
        registry.register(Arc::new(crate::front_end::FrontEndFeedPlugin(front_end)));
    }
    if let Some(provider) = host.delegated_llm {
        registry.register(Arc::new(DelegatedLlmPlugin(provider)));
    }
    if let Some(sink) = host.team_events {
        registry.register(Arc::new(crate::team_progress::TeamProgressPlugin(sink)));
    }
    if let Some(hook) = host.compaction_checkpoint {
        registry.register(Arc::new(
            crate::host_rows::NativeCompactionCheckpointPlugin(hook),
        ));
    }
    registry.register(Arc::new(crate::mcp_tool_search::BuiltinSearchPlugin));
    if let Some(publication) = host.mcp {
        registry.register(Arc::new(crate::host_rows::McpHostPlugin::new(publication)));
    }
    if let Some(meter) = host.mcp_telemetry {
        registry.register(Arc::new(crate::host_rows::McpTelemetryPlugin(
            std::sync::Mutex::new(Some(meter)),
        )));
    }
    if let Some(skills) = host.skills {
        registry.register(Arc::new(crate::host_rows::SkillsHostPlugin(skills)));
    }
    if let Some(commands) = host.runtime_commands {
        registry.register(Arc::new(crate::host_rows::CapabilityCommandsPlugin(
            commands,
            working_dir.to_path_buf(),
            host.background_waits,
            host.keep_timed_out_commands,
        )));
    }
    if let Some(file) = host.config_file {
        registry.register(Arc::new(crate::host_rows::ConfigFilePlugin(
            file,
            host.identity.clone(),
        )));
    }
    if let Some(key) = host.web_search_api_key {
        registry.register(Arc::new(
            atomcode_harness::plugins::capabilities::WebPlugin::with_api_key(key),
        ));
    }
    registry.register(Arc::new(crate::host_rows::HostToolsPlugin(host.tools)));
    if let Some(engine) = host.cc_hooks {
        registry.register(Arc::new(crate::host_rows::CcHooksHostPlugin(engine)));
    }
    if let Some(context) = host.session_context {
        registry.register(Arc::new(crate::host_rows::SessionContextPlugin {
            hook: context.hook,
            stored: context.stored,
        }));
    }
    if let Some(modes) = host.modes {
        registry.register(Arc::new(crate::host_rows::ModesHostPlugin(modes.modes)));
        registry.register(Arc::new(crate::host_rows::PlanModeLivePlugin(
            modes.plan_mcp_grants,
        )));
        registry.register(Arc::new(crate::host_rows::GrantsHostPlugin(
            modes.approval_grants,
            modes.project_rules,
        )));
    }
    if let Some(host) = models {
        registry.register(Arc::new(InjectModels(Arc::new(CodingModels {
            host,
            slots: providers.clone(),
        }))));
    }
    let mut brought: Vec<&'static str> = Vec::new();
    for plugin in host.plugins {
        let name = plugin.name();
        // Refused rather than registered: the registry panics on a second
        // `name`, and the list is the caller's input.
        if brought.contains(&name) {
            return Err(format!(
                "host plugin `{name}` is registered twice; each plugin name is registered once \
                 and mounted on as many rows as the layers insert"
            ));
        }
        if registry.get(name).is_some() {
            return Err(format!(
                "host plugin `{name}` is already in the coding catalog; to replace that row, \
                 patch it to a plugin with a different name rather than registering a second \
                 `{name}`"
            ));
        }
        brought.push(name);
        registry.register(plugin);
    }
    Ok((registry, tree, providers))
}

// ---- the verify cadence, as a row ---------------------------------------
//
// One of the three things this crate says it owns (lib.rs: assembly, persona,
// discipline). In the chain it was `VerifyCadenceHook`, sitting on
// the kernel's `offer_continuation`. The harness has no such hook — but it has
// the two halves the discipline actually needs, and they are already how the
// `truncation-recovery` row keeps a turn alive:
//
//   1. `agent/request` to see the round that just finished, and
//   2. the agent's inbox, whose `has_waking_input()` is exactly what the loop
//      re-reads before deciding the turn is over.
//
// A message queued with `MessageOrigin::Harness` is logged as
// `InjectionOrigin::Continuation` and rendered as a SYNTHETIC user message —
// the same thing `offer_continuation` produces, which is why
// `verify_reminder_already_present` and `current_real_user_start` keep working
// against it unchanged.
//
// The differential found this: the chain ran a third model call after an
// unverified edit and the row list stopped at two. Nothing else in the scenario
// list edits a file and then walks away, so it was invisible until asked.

fn can_run_verification(ctx: &Context) -> bool {
    ctx.service::<atomcode_harness::seams::ToolsSvc>()
        .is_some_and(|tools| {
            tools.get("bash").is_some()
                || (tools.get("bash_start").is_some() && tools.get("bash_poll").is_some())
        })
}

fn member_verification_note(
    member: &atomcode_harness::agent::Agent,
    lead: &atomcode_harness::agent::Agent,
    workspace: &Path,
) -> Option<atomcode_harness::seams::MemberReportNote> {
    if can_run_verification(member.ctx())
        || member
            .ctx()
            .service::<crate::quality::QualitySvc>()
            .is_some_and(|q| q.enabled())
    {
        return None;
    }
    let log = member.session();
    let (_, start) = log.current_turn_start()?;
    let messages = atomcode_kernel::session::derive_messages(&log.since(start.saturating_sub(1)));
    let cwd = member.cwd().map(|p| p.as_path()).unwrap_or(workspace);
    let edit = crate::discipline::unverified_edit(&messages, cwd)?;
    if crate::execution_policy::execution_policy_for_messages(&lead.session().derive_messages())
        .skips_verification()
    {
        return None;
    }
    let mut text = String::from("Verification pending for this member's code changes");
    if let Some(path) = edit.path {
        text.push_str(&format!(" (latest edit: {path})"));
    }
    if let Some(tree) = log
        .header()
        .member
        .as_ref()
        .and_then(|m| m.worktree.as_ref())
    {
        text.push_str(&format!(" in checkout {tree}"));
    }
    text.push_str(if can_run_verification(lead.ctx()) {
        ". Run the relevant check on the changed code before reporting it verified."
    } else {
        ". Report the outstanding check; this session cannot run it."
    });
    Some(atomcode_harness::seams::MemberReportNote {
        key: edit.edit_id,
        text,
    })
}

/// Asks the model to check code it edited and did not verify.
struct VerifyCadence {
    ctx: Context,
    workspace: std::path::PathBuf,
    /// The edit already nudged for, so one edit is asked about once.
    nudged: std::sync::Mutex<Option<crate::discipline::NudgedEdit>>,
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest> for VerifyCadence {
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        let response = next.run(req).await?;
        if self
            .ctx
            .service::<crate::quality::QualitySvc>()
            .is_some_and(|quality| quality.enabled())
        {
            return Ok(response);
        }
        // A round that asked for tools is not finished, and the loop will carry
        // on by itself. The cadence is about the round where the model says it
        // is done.
        if !response.tool_calls.is_empty() || response.truncated {
            return Ok(response);
        }
        // Use the member's live catalog. A text-only closing request hides all
        // tools for that round, even when the agent itself still owns a shell.
        let realm = atomcode_harness::agent::scoped(&self.ctx);
        if realm
            .service::<atomcode_harness::seams::SessionSvc>()
            .is_some_and(|s| s.header().member.is_some())
            && !can_run_verification(&realm)
        {
            return Ok(response);
        }
        // A user who said "don't run tests" is not asking to be nudged into
        // running them. The hook consults the same policy; a row that skipped
        // this would override the person it is supposed to be standing in for.
        if crate::execution_policy::execution_policy_for_messages(&req.messages)
            .skips_verification()
        {
            return Ok(response);
        }
        // `req.messages` is what the model was shown: the edit and its result
        // are both in there, which is the whole history the judgement needs.
        let Some(edit) = crate::discipline::unverified_edit(&req.messages, &self.workspace) else {
            return Ok(response);
        };
        {
            let mut nudged = self.nudged.lock().unwrap_or_else(|e| e.into_inner());
            if nudged.as_ref() == Some(&edit) {
                // Already asked about this exact edit. Asking again would spend
                // the budget on the same answer; let the turn stop.
                return Ok(response);
            }
            *nudged = Some(edit);
        }
        let Some(agent) = atomcode_harness::agent::scoped(&self.ctx)
            .service::<atomcode_harness::seams::SessionSvc>()
            .and_then(|session| {
                let id = session.id().to_string();
                self.ctx
                    .service::<atomcode_harness::seams::AgentsSvc>()
                    .and_then(|agents| agents.by_session(&id))
            })
        else {
            return Ok(response);
        };
        // A message, not an injection: an injection is context that rides along
        // with the next message and never wakes anything, which is precisely
        // the difference between a note and a continuation.
        agent.inbox().send_from(
            crate::discipline::NUDGE,
            atomcode_harness::agent::MessageOrigin::Internal,
        );
        Ok(response)
    }
}

/// Mounts the verify cadence.
pub struct VerifyCadencePlugin;

#[derive(serde::Deserialize)]
struct VerifyCadenceRow {
    #[serde(default)]
    working_dir: String,
    /// Whether to FORCE the check. Off when a person is attending: they see the
    /// edit and can ask for the check themselves, which is the same rule
    /// `CodingAgentConfig::is_attended` applies to the hook.
    #[serde(default)]
    force: bool,
}

#[async_trait]
impl Plugin for VerifyCadencePlugin {
    fn name(&self) -> &'static str {
        "verify-cadence"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["member-report-note"]
    }
    fn description(&self) -> &'static str {
        "ask the model to check code it edited and walked away from"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let row: VerifyCadenceRow = if config.is_null() {
            VerifyCadenceRow {
                working_dir: String::new(),
                force: false,
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let workspace = std::path::PathBuf::from(&row.working_dir);
        let _ = ctx
            .provide::<atomcode_harness::seams::MemberReportNoteSvc>(Arc::new(
                move |member, lead| {
                    if row.force {
                        member_verification_note(member, lead, &workspace)
                    } else {
                        None
                    }
                },
            ))
            .map_err(|e| e.to_string())?;
        if !row.force {
            return Ok(());
        }
        // Outermost, so the round it judges is the SETTLED one: a rate-limit
        // wait, a retry, an overflow trim and a truncation resume all happen
        // inside this, and a cadence that fired on an intermediate response
        // would nudge about an answer the model never finished giving.
        let _ = ctx.on_waterfall::<atomcode_harness::events::AgentRequest>(
            Arc::new(VerifyCadence {
                ctx: ctx.clone(),
                workspace: std::path::PathBuf::from(row.working_dir),
                nudged: std::sync::Mutex::new(None),
            }),
            true,
        );
        Ok(())
    }
}

// ---- the per-turn execution boundary, as a row --------------------------
//
// The production chain registers `TurnExecutionPolicy` BEFORE every middleware
// that can `Allow`, and the comment there says why: an `Allow` short-circuits
// everything downstream, so a boundary the person set must not be something an
// approval gate can wave through. The row keeps that property by sitting
// outermost on `tools/execute` — a later gate's `Allow` never reaches it,
// because it never delegates.
//
// The differential found this one too, and starkly: the chain refused the call
// before the tool started, while the row list ran the command.
//
// Two halves, one shared handle, because the halves learn and enforce at
// different moments:
//   - `agent/request`, before delegating: re-read the restriction from the
//     messages. It is stated in prose mid-conversation, so nothing in the tree
//     configuration can express it and every round has to look again.
//   - `tools/execute`, outermost: refuse what the restriction forbids.

struct ExecutionBoundary {
    ctx: Context,
    policy: Arc<crate::execution_policy::TurnExecutionPolicy>,
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest> for ExecutionBoundary {
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        // BEFORE delegating: the calls this round produces are gated on what
        // the person said, and they are gated by the other half below, which
        // has no messages of its own to read.
        //
        // The person talks to the lead. A delegated agent's request carries the
        // lead's task, not the person's restriction, so it must not rewrite it:
        // members work under whatever the lead is held to (`docs/adr/0023`,
        // addendum).
        if restates_the_persons_restriction(&self.ctx) {
            self.policy.update_from_messages(&req.messages);
        }
        next.run(req).await
    }
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::ToolsExecuteBatch> for ExecutionBoundary {
    async fn handle(
        &self,
        batch: &mut atomcode_harness::events::ToolBatch,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::ToolsExecuteBatch>,
    ) -> Vec<atomcode_kernel::tool::ToolResult> {
        // The BATCH seam, not `tools/execute`, for the same reason
        // `RefuseTruncatedCalls` uses it: a call that must not run should be
        // held back before a scheduler picks it up, not refused once it is
        // already in flight.
        //
        // It does NOT close the `ToolStarted` gap — that was this row's first
        // theory and it is wrong. `ui-handle` announces every MOUNTED tool as
        // started the moment the assistant message is logged, which is earlier
        // than either tool seam, so a refused call still reads as "started" to a
        // driver. That is a general property of the two engines rather than
        // anything this row does: the plain approval path shows it too. See
        // `a_refused_call_still_reads_as_started_on_the_harness` in the
        // differential, which owns the finding.
        //
        // Deliberately NOT consulting `authorization`. Every other gate does,
        // because approval is something a person can grant; this is the
        // person's own restriction, and "already approved" is precisely the
        // short-circuit it exists to survive.
        let policy = self.policy.current();
        let blocked: Vec<usize> = batch
            .calls
            .iter()
            .enumerate()
            .filter(|(_, call)| {
                crate::execution_policy::blocks_call(policy, &call.name, &call.arguments)
            })
            .map(|(i, _)| i)
            .collect();
        if blocked.is_empty() {
            return next.run(batch).await;
        }

        // Hold back the forbidden ones and let the rest through: a round that
        // also contained allowed calls should not lose them.
        //
        // Denying is returning a result, not raising: the model must see why
        // its call did not run, and the history has to stay pairable.
        let refused: Vec<(usize, atomcode_kernel::tool::ToolResult)> = blocked
            .iter()
            .map(|&i| {
                (
                    i,
                    atomcode_kernel::tool::ToolResult {
                        call_id: batch.calls[i].id.clone(),
                        content: crate::execution_policy::BLOCKED.to_string(),
                        is_error: true,
                        images: vec![],
                    },
                )
            })
            .collect();
        batch.calls = batch
            .calls
            .iter()
            .enumerate()
            .filter(|(i, _)| !blocked.contains(i))
            .map(|(_, call)| call.clone())
            .collect();
        let mut results = if batch.calls.is_empty() {
            Vec::new()
        } else {
            next.run(batch).await
        };
        // Back where the model expects them, so results still line up with the
        // calls it emitted.
        for (index, result) in refused {
            let at = index.min(results.len());
            results.insert(at, result);
        }
        results
    }
}

/// Whether the request being made is one whose messages say what the person
/// restricted: the conversation's own, not a delegated agent's.
fn restates_the_persons_restriction(ctx: &Context) -> bool {
    atomcode_harness::agent::scoped(ctx)
        .service::<atomcode_harness::seams::DelegationLaneSvc>()
        .is_none()
}

/// Mounts the per-turn execution boundary.
pub struct ExecutionPolicyPlugin;

#[async_trait]
impl Plugin for ExecutionPolicyPlugin {
    fn name(&self) -> &'static str {
        "execution-policy"
    }
    fn description(&self) -> &'static str {
        "refuse what the person forbade for this turn, above any approval"
    }
    async fn apply(&self, ctx: &Context, _config: &serde_json::Value) -> Result<(), String> {
        let boundary = Arc::new(ExecutionBoundary {
            ctx: ctx.clone(),
            policy: Arc::new(crate::execution_policy::TurnExecutionPolicy::new()),
        });
        let _ = ctx.on_waterfall::<atomcode_harness::events::AgentRequest>(boundary.clone(), true);
        // Outermost, which is this row's whole point: a gate that returns
        // `Allow` never delegates further, so anything registered inside it
        // would be skipped by the very short-circuit the boundary must survive.
        let _ = ctx.on_waterfall::<atomcode_harness::events::ToolsExecuteBatch>(boundary, true);
        Ok(())
    }
}

// ---- how the model is told about skills ---------------------------------
//
// The bigger of the two findings here, and it is not a hook at all. The generic
// harness `skills` row advertises a POINTER — "1 skill(s) are available. Call
// `list_skills` to see them" — which is the right default for a harness that
// cannot know how many skills a deployment installs: a catalog costs tokens on
// every single request.
//
// Coding inlines the whole catalog, names and descriptions, and has a reason on
// the record: registering `use_skill` without telling the model what exists made
// skills "basically never fire" (see `skills::catalog_hook`). Every other piece
// of coding's skill steering — the persona line, the `use_skill` description,
// and the skill-first nudge below — refers to "the `=== AVAILABLE SKILLS ===`
// catalog above". Without it they point at nothing.
//
// So this row is a product overriding a harness default, which is what a product
// row is for. It contributes under the SAME fragment id the generic row uses,
// replacing rather than appending: two descriptions of the same thing in one
// system prompt is worse than either alone.

/// Fragment id and rank of the generic `skills` advertisement, which this
/// replaces. Same id is the mechanism (`PromptRegistry::contribute` retains by
/// id), and it is deliberate rather than incidental.
pub(crate) const SKILLS_FRAGMENT: (&str, i32) = ("skills-catalog", 60);

/// Puts the full skill catalog in the system prompt.
pub struct SkillCatalogPlugin;

#[async_trait]
impl Plugin for SkillCatalogPlugin {
    fn name(&self) -> &'static str {
        "skill-catalog-inline"
    }
    fn description(&self) -> &'static str {
        "list the installed skills in the system prompt, not just their count"
    }
    async fn apply(&self, ctx: &Context, _config: &serde_json::Value) -> Result<(), String> {
        let Some(skills) = ctx.service::<atomcode_harness::seams::SkillsSvc>() else {
            return Ok(());
        };
        // No skills → leave the generic row's judgement alone. It already says
        // nothing when the count is zero, and a catalog header over an empty
        // list is worse than silence.
        let Some(catalog) = skills.render_catalog() else {
            return Ok(());
        };
        let (id, rank) = SKILLS_FRAGMENT;
        atomcode_harness::plugins::tools::contribute_prompt(ctx, id, rank, &catalog);
        Ok(())
    }
}

/// Tells a weak model to check the catalog before it does anything else.
struct SkillFirst {
    ctx: Context,
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest> for SkillFirst {
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        // Opening turn only, and round 1 of it: the reminder has to land before
        // the model's first action, not after it has already gone exploring.
        let opening = req.round == 1
            && atomcode_harness::agent::scoped(&self.ctx)
                .service::<atomcode_harness::seams::SessionSvc>()
                .map_or(req.turn == 1, |session| !session.begun_before(req.turn));
        if !opening {
            return next.run(req).await;
        }
        let enabled = self
            .ctx
            .service::<atomcode_harness::seams::LlmSvc>()
            .is_some_and(|llm| crate::persona::model_needs_firm_execution(llm.model_name()))
            && self
                .ctx
                .service::<atomcode_harness::seams::SkillsSvc>()
                .is_some_and(|skills| !skills.is_empty());
        if !enabled {
            return next.run(req).await;
        }
        // Appended to the REQUEST, not committed to the log: it is ephemeral
        // steering for one round, and a log full of nudges is a log nobody can
        // read. The loop's "model-visible content is logged" invariant is
        // checked on the assembled messages before the request is built, so a
        // tail added here is outside it by construction. Taken off again after,
        // so a request sent again carries it once.
        let reminder = atomcode_capabilities::reminder::synthetic_system_reminder(
            crate::skill_first::SKILL_FIRST_BODY,
        );
        atomcode_harness::tail::with_tail(req, vec![reminder], next).await
    }
}

/// Mounts the opening-turn skill-first reminder.
pub struct SkillFirstPlugin;

#[async_trait]
impl Plugin for SkillFirstPlugin {
    fn name(&self) -> &'static str {
        "skill-first"
    }
    fn description(&self) -> &'static str {
        "make a weak model check the skill catalog before it starts exploring"
    }
    async fn apply(&self, ctx: &Context, _config: &serde_json::Value) -> Result<(), String> {
        // Innermost (`prepend = false`): the tail should be the last thing added
        // before the provider sees the request, so recency — the whole point of
        // putting it at the tail — is not spent by something appending after it.
        let _ = ctx.on_waterfall::<atomcode_harness::events::AgentRequest>(
            Arc::new(SkillFirst { ctx: ctx.clone() }),
            false,
        );
        Ok(())
    }
}

// ---- the datalog --------------------------------------------------------
//
// Not a session-log listener, which is the first thing to try and the wrong
// answer. The session log holds FACTS — a user message, an assistant message, a
// tool result — and the datalog's JSONL record is the ASSEMBLED REQUEST: the
// system prompt exactly as sent, every message, the tools, the options, the
// cache epoch. That is what a prompt-cache or a "did the model actually see it"
// investigation reads, and it exists nowhere else in the system.
//
// So it needs `agent/request`, plus three cheap listeners for the turn's shape.
// Four seams here against six kernel hook methods there, and the sink between
// them is the same object.

struct Datalog {
    sink: Arc<atomcode_capabilities::datalog::DatalogHook>,
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest> for Datalog {
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        // Innermost by registration, so the record is the request the PROVIDER
        // saw: a retry, an overflow trim or a skill-first tail all happen
        // outside this, and a record taken before them would describe a request
        // that was never sent. Being wrong in that direction is worse than
        // useless — it is a log that lies while looking authoritative.
        let ctx = atomcode_kernel::hook::TurnCtx {
            turn_id: req.turn,
            round: req.round,
            request_id: req.round as u64,
            ..Default::default()
        };
        let mut timing =
            atomcode_harness::diagnostics::PhaseTiming::start("datalog_record_request");
        self.sink
            .record_request(&req.messages, &req.tools, &req.options, &ctx)
            .await;
        timing.returned();
        drop(timing);
        let answered = next.run(req).await;
        match &answered {
            Ok(response) => {
                let mut message = atomcode_kernel::message::Message::assistant(
                    response.text.clone(),
                    response.tool_calls.clone(),
                );
                if !response.reasoning.is_empty() {
                    message.reasoning = Some(response.reasoning.clone());
                }
                self.sink.record_response(&message);
            }
            Err(error) => self.sink.record_error(&error.message),
        }
        answered
    }
}

/// Writes a per-turn markdown transcript and one JSONL record per round.
pub struct DatalogPlugin;

#[derive(serde::Deserialize, Default)]
struct DatalogRow {
    #[serde(default)]
    working_dir: String,
    /// Root the per-project directory is created under. Same meaning as
    /// `datalog.dir` in config.toml, including `~` and the relative form.
    #[serde(default)]
    dir: Option<String>,
    /// What to record this session's rounds under. Empty asks the provider,
    /// which may answer with something other than what the person chose.
    #[serde(default)]
    model: String,
}

#[async_trait]
impl Plugin for DatalogPlugin {
    fn name(&self) -> &'static str {
        "datalog"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs"]
    }
    fn description(&self) -> &'static str {
        "write every request, response and tool result to a per-turn transcript"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let row: DatalogRow = if config.is_null() {
            DatalogRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        // Mounting the row IS enabling it — there is no `enabled = false` here,
        // because a row you do not want is a row you do not insert. The config
        // flag exists in `config.toml` for a chain that is always assembled.
        let cfg = atomcode_config::config::DatalogConfig {
            enabled: true,
            dir: row.dir,
        };
        let llm = ctx.service::<atomcode_harness::seams::LlmSvc>();
        // The name the person chose when the host knows it: a record of what ran
        // is worth little if it says "canned" because that is what the adapter
        // calls itself.
        let model = if row.model.is_empty() {
            llm.as_ref()
                .map(|l| l.model_name().to_string())
                .unwrap_or_default()
        } else {
            row.model.clone()
        };
        let context_window = llm.as_ref().map(|l| l.context_window()).unwrap_or(0);
        let Some(sink) = atomcode_capabilities::datalog::DatalogHook::new(
            std::path::PathBuf::from(row.working_dir),
            atomcode_harness::product_dirs(ctx)?.user(),
            &cfg,
            model,
            context_window,
        ) else {
            return Ok(());
        };
        let sink = Arc::new(sink);

        // A turn opened, and with what. `TurnStarted` carries the prompt, which
        // is the one thing `user_prompt_submit` was for.
        let opened = sink.clone();
        let _ = ctx.on_emit::<atomcode_harness::events::TurnStart>(
            move |started: &atomcode_harness::events::TurnStarted| {
                opened.begin_turn(&started.prompt);
            },
        );
        // Tool results, in the order they land. These listeners are SYNC, which
        // is why `record_tool_result` was made sync: spawning a task per result
        // would interleave the markdown and produce a transcript in an order
        // nothing actually happened in.
        let tooled = sink.clone();
        let _ = ctx.on_emit::<atomcode_harness::events::ToolResultEvent>(
            move |result: &atomcode_kernel::tool::ToolResult| {
                tooled.record_tool_result(result);
            },
        );
        let ended = sink.clone();
        let _ = ctx.on_emit::<atomcode_harness::events::TurnEnd>(
            move |outcome: &atomcode_harness::seams::TurnOutcome| {
                if let Some(error) = &outcome.error {
                    ended.record_error(error);
                }
                ended.finish_turn_named(&format!("{:?}", outcome.stop));
                // The stats are written by the line above; only the WAIT is
                // spawned. `emit` dispatches sync listeners, so there is nowhere
                // here to await — and what would be awaited is a flush, not a
                // write, so nothing is lost but the timing of the fsync.
                let flushing = ended.clone();
                tokio::spawn(async move { flushing.flush().await });
            },
        );
        // And once more when the tree comes down, this time waited for. The
        // line above spawns the wait, so in a process that ends right after a
        // turn — `-p`, a criterion reading the file it just asked for — nothing
        // had made sure the last turn was on disk.
        let closing = sink.clone();
        let _ = ctx.effect(move || closing.flush_blocking());
        let _ = ctx.on_waterfall::<atomcode_harness::events::AgentRequest>(
            Arc::new(Datalog { sink }),
            false,
        );
        Ok(())
    }
}

// ---- the user's own hooks -----------------------------------------------
//
// `hooks.json`: external commands the PERSON configured, run at CC-compatible
// moments. Inert unless they wrote one — `CCExternalHooks::load_with_extra`
// returns an empty engine and the chain does not mount it.
//
// Most of it needed no extraction at all. `user_prompt_submit`, `session_start`
// and `turn_complete` are already neutral — they take a `&mut String`, a
// `&mut Conversation`, a `&StopReason` — so the row calls the trait methods
// directly. Only the PreToolUse fold had to be split, and for exactly one
// reason: resolving a hook's `ask` into a real prompt goes through `RequestCtx`
// in the chain and through the `approval` seam here.
//
// The seam map, four against six:
//   agent/pre-step  → session_start (once) + user_prompt_submit
//   tools/execute   → pre_tool_gate → [ask] → post_tool
//   turn/end        → turn_complete   (observation only, so spawning is faithful)
//   (session_end has no harness moment yet; see the row's doc comment)

/// Forces an approval prompt for one call, and refuses to remember the answer.
///
/// A hook-forced `ask` is deliberately NOT grantable: "always" would turn the
/// person's explicit "stop and ask me about this" into a one-time question. The
/// chain says the same thing by having no grant store on that path.
struct CcAsk(Arc<dyn atomcode_kernel::tool::Tool>);

#[async_trait]
impl atomcode_kernel::tool::Tool for CcAsk {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    fn parameters_schema(&self) -> serde_json::Value {
        self.0.parameters_schema()
    }
    fn risk(&self, _args: &str) -> atomcode_kernel::tool::RiskLevel {
        // Risky whatever the tool normally is: the hook asked for a prompt, and
        // a Safe tool would skip straight past one.
        atomcode_kernel::tool::RiskLevel::Risky
    }
    fn always_grant_scope(&self, _args: &str) -> String {
        atomcode_harness::seams::NEVER_GRANT.to_string()
    }
    async fn execute(
        &self,
        args: &str,
        ctx: &atomcode_kernel::tool::ToolContext,
    ) -> atomcode_kernel::tool::ToolResult {
        self.0.execute(args, ctx).await
    }
}

struct CcHooks {
    ctx: Context,
    engine: Arc<atomcode_capabilities::cc_hooks::CCExternalHooks>,
    /// SessionStart runs once, lazily, on the first step.
    ///
    /// Not on `AgentCreated`: that listener is sync, so the hooks would have to
    /// be spawned, and a spawned SessionStart can land AFTER the first request —
    /// which is the one thing its context must precede. Here it is awaited
    /// inside the step that is about to run. One a stop cut short has not run:
    /// the next message starts it again.
    started: std::sync::atomic::AtomicBool,
}

impl CcHooks {
    /// Show the person what hooks asked to tell them (`systemMessage`). A display
    /// notice, not a fact: it reaches neither the model nor the session's log.
    fn show_notices(&self) {
        let notices = self.engine.take_notices();
        if notices.is_empty() {
            return;
        }
        if let Some(sink) = self
            .ctx
            .service::<atomcode_harness::seams::AgentNoticeSinkSvc>()
        {
            for notice in notices {
                sink.hint(self.engine.session_id(), notice);
            }
        }
    }
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::PreStep> for CcHooks {
    async fn handle(
        &self,
        decision: &mut atomcode_harness::events::StepDecision,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::PreStep>,
    ) -> atomcode_harness::events::StepDecision {
        use atomcode_kernel::hook::LifecycleHooks;
        if !self.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let mut convo = atomcode_kernel::message::Conversation::new();
            let mut timing =
                atomcode_harness::diagnostics::PhaseTiming::start("hook_session_start");
            let ran = tokio::select! {
                biased;
                _ = decision.cancel.cancelled() => false,
                _ = self.engine.session_start(&mut convo, false) => true,
            };
            self.show_notices();
            if ran {
                timing.returned();
            } else {
                self.started
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
            drop(timing);
            for message in convo.messages {
                decision.injections.push((
                    message.text,
                    atomcode_harness::session::InjectionOrigin::Reminder,
                ));
            }
        }
        if let Some(text) = &mut decision.message {
            let mut timing =
                atomcode_harness::diagnostics::PhaseTiming::start("hook_user_prompt_submit");
            // A hook may take its whole time limit, and a stop does not wait for
            // it. The stop is looked at first, so a hook is not started for
            // words already being taken back; and without the hook's answer they
            // are not let into the conversation either.
            let submitted = tokio::select! {
                biased;
                _ = decision.cancel.cancelled() => None,
                submitted = self.engine.user_prompt_submit(text) => Some(submitted),
            };
            self.show_notices();
            let Some(submitted) = submitted else {
                decision.withdrawn = true;
                return decision.clone();
            };
            timing.returned();
            drop(timing);
            if let Err(reason) = submitted {
                // The person's hook said no. `rejected` ends the turn without a
                // step, which is what "block this prompt" means here.
                decision.rejected = Some(reason);
                return decision.clone();
            }
        }
        next.run(decision).await
    }
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::ToolsExecute> for CcHooks {
    async fn handle(
        &self,
        exec: &mut atomcode_harness::events::ToolExec,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::ToolsExecute>,
    ) -> atomcode_kernel::tool::ToolResult {
        use atomcode_kernel::middleware::{AfterOutcome, BeforeOutcome};
        let call_id = exec.call.id.clone();
        let refuse = move |reason: String| atomcode_kernel::tool::ToolResult {
            call_id,
            content: reason,
            is_error: true,
            images: vec![],
        };
        // The fold may REWRITE the arguments (CC `updatedInput`), so it works on
        // the live call rather than a copy.
        let mut gate = self.engine.pre_tool_gate(&mut exec.call).await;
        self.show_notices();
        if matches!(gate, BeforeOutcome::Ask { .. }) {
            gate = match (
                self.ctx.service::<atomcode_harness::seams::ApprovalSvc>(),
                self.ctx
                    .service::<atomcode_harness::seams::ToolsSvc>()
                    .and_then(|t| t.get(&exec.call.name)),
            ) {
                (Some(policy), Some(tool)) => {
                    let asking: Arc<dyn atomcode_kernel::tool::Tool> = Arc::new(CcAsk(tool));
                    match policy.decide(&exec.call, &asking).await {
                        atomcode_harness::seams::Decision::Allow => {
                            BeforeOutcome::Allow { reason: None }
                        }
                        atomcode_harness::seams::Decision::Deny(reason) => {
                            BeforeOutcome::Deny { reason }
                        }
                    }
                }
                // Nobody to ask. The chain fails CLOSED here for the same reason:
                // a forced ask that silently becomes a yes is worse than a
                // refusal, because the person asked to be stopped.
                _ => BeforeOutcome::Deny {
                    reason: format!("hook asked for approval, nobody to ask: {}", exec.call.name),
                },
            };
        }
        self.engine.note_call_for_post(&exec.call, &gate);
        match gate {
            BeforeOutcome::Deny { reason } | BeforeOutcome::DenyTurn { reason } => {
                return refuse(reason)
            }
            // An explicit hook `allow` short-circuits the downstream CONVENIENCE
            // gates, which is the point of saying it. Presumed, not the person:
            // a hook is code installed once, so installing one must not quietly
            // turn off a boundary the person switched on.
            BeforeOutcome::Allow { .. } => {
                exec.authorization = atomcode_harness::events::Authorization::Presumed
            }
            _ => {}
        }
        let mut result = next.run(exec).await;
        let after = self.engine.post_tool(&mut result).await;
        self.show_notices();
        if let AfterOutcome::Block { reason } = after {
            // PostToolUse `block` speaks TO THE MODEL after the fact; the call
            // already ran, so this appends rather than replacing the result.
            result.content.push_str("\n\n");
            result.content.push_str(&reason);
            result.is_error = true;
        }
        result
    }
}

/// Runs the user's `hooks.json` at the CC-compatible moments.
pub struct CcHooksPlugin;

#[derive(serde::Deserialize, Default)]
struct CcHooksRow {
    #[serde(default)]
    working_dir: String,
    /// Stamped into every CC payload as `session_id`, so a hook can correlate.
    #[serde(default)]
    session_id: String,
}

#[async_trait]
impl Plugin for CcHooksPlugin {
    fn name(&self) -> &'static str {
        "cc-hooks"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs"]
    }
    fn description(&self) -> &'static str {
        "run the user's hooks.json at the Claude-Code-compatible moments"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let row: CcHooksRow = if config.is_null() {
            CcHooksRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let working_dir = std::path::PathBuf::from(&row.working_dir);
        let mut engine = atomcode_capabilities::cc_hooks::CCExternalHooks::load_with_extra(
            &working_dir,
            atomcode_harness::product_dirs(ctx)?.user(),
            Vec::new(),
        );
        if !row.session_id.is_empty() {
            engine = engine.with_session_id(&row.session_id);
        }
        // No hooks configured → register nothing at all, so the no-hooks path
        // costs exactly what it costs in the chain: nothing.
        if engine.is_empty() {
            return Ok(());
        }
        mount_cc_hooks(ctx, Arc::new(engine));
        Ok(())
    }
}

/// Mount a loaded `hooks.json` engine at the Claude-Code-compatible moments.
///
/// Shared by `cc-hooks` (which loads the file itself) and `cc-hooks-host` (which
/// mounts the engine the runtime loaded, plugin hooks included), so the two
/// cannot disagree about when a person's hook runs.
pub(crate) fn mount_cc_hooks(
    ctx: &Context,
    engine: Arc<atomcode_capabilities::cc_hooks::CCExternalHooks>,
) {
    let hooks = Arc::new(CcHooks {
        ctx: ctx.clone(),
        engine,
        started: std::sync::atomic::AtomicBool::new(false),
    });
    let _ = ctx.on_waterfall::<atomcode_harness::events::PreStep>(hooks.clone(), false);
    // Prepended: the person's own hook decides before any built-in gate gets
    // to auto-approve the call out from under it. The chain registers it in
    // the same position, ahead of the workspace and approval gates.
    let _ = ctx.on_waterfall::<atomcode_harness::events::ToolsExecute>(hooks.clone(), true);
    let asked = hooks.clone();
    let _ = ctx.on_emit::<atomcode_harness::events::ApprovalRequested>(
        move |request: &atomcode_capabilities::tools::ApprovalRequest| {
            let hooks = asked.clone();
            let request = request.clone();
            // Spawned: the prompt is already up, and a slow hook must not hold
            // back the person's answer to it.
            tokio::spawn(async move {
                hooks.engine.permission_request(&request).await;
                hooks.show_notices();
            });
        },
    );
    let ended = hooks.clone();
    let _ = ctx.on_emit::<atomcode_harness::events::TurnEnd>(
        move |outcome: &atomcode_harness::seams::TurnOutcome| {
            use atomcode_harness::seams::StopReason as Harness;
            // The end of the conversation's turn. A delegated agent's is a step of it,
            // and a person told "done" for each one is told so too early.
            if atomcode_harness::agent::current_member_name(&ended.ctx).is_some() {
                return;
            }
            // CC observes Stop versus StopFailure. Preserve provider and task
            // failures instead of reducing them to a successful completion.
            let reason = match outcome.stop {
                Harness::ProviderError | Harness::InternalError | Harness::Timeout => outcome.stop,
                _ => atomcode_kernel::event::StopReason::Stopped,
            };
            let hooks = ended.clone();
            // Spawned, and faithfully so: `turn_complete` is documented
            // "observation only — fire all matching hooks and ignore output",
            // so nothing downstream is waiting on the answer.
            tokio::spawn(async move {
                use atomcode_kernel::hook::LifecycleHooks;
                hooks
                    .engine
                    .turn_complete(
                        &atomcode_kernel::message::Conversation::new(),
                        &reason,
                        &atomcode_kernel::hook::TurnCtx::default(),
                    )
                    .await;
                hooks.show_notices();
            });
        },
    );
}

// ---- the persona --------------------------------------------------------
//
// `lib.rs` says this crate owns three things: assembly, PERSONA, discipline.
// The discipline came across as `verify-cadence`; the persona had not, and
// nothing noticed — the harness's own `persona-coding` row was filling the slot
// with entirely different words:
//
//   coding   "You are AtomCode, an AI coding agent by AtomGit running the {model} model…"
//   harness  "You are a coding agent working in a real repository…"
//
// The differential could not see it: `normalise` records a `Snapshot` as the
// LIST OF ROLES, never the text, so two engines can send the model completely
// different instructions and compare equal. It surfaced only when `/model`
// stopped falling back to the chain — the test that asserts the persona had
// been passing because the fallback rebuilt a chain agent, persona and all.

/// Contributes coding's own persona, displacing the generic one.
///
/// Same fragment id as the harness row on purpose: two personas in one system
/// prompt is worse than either.
pub struct CodingPersonaPlugin;

// The row's config is `crate::host::PersonaConfig`: published, because a
// host's persona swapped onto this row receives the same config. The model is
// carried there rather than read from the `llm` seam so that a `/model` patch,
// which rewrites it, also remounts the row — a persona still naming the old
// model would be a quiet lie in the first line the model reads.

#[async_trait]
impl Plugin for CodingPersonaPlugin {
    fn name(&self) -> &'static str {
        "persona-atomcode"
    }
    fn inject(&self) -> &'static [&'static str] {
        // The persona names the product's own directories.
        &["product-dirs"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // `system-prompt` is what it writes; `tools` and `llm` are what it reads
        // to decide what to write. It used to read the tool catalog to decide
        // whether to describe `todowrite` / `ask_user` — those decisions now
        // belong to the rows that mount them, which is what makes the
        // description leave when the tool does — but `has("memory")` still asks
        // the catalog, and `model = ""` (the default here) asks the `llm` seam
        // for the running model. Undeclared reads are invisible: `/audit` cannot
        // report a row that is absent when the consumer never said it wanted it.
        &["system-prompt", "tools", "llm"]
    }
    fn description(&self) -> &'static str {
        "coding's own persona, in place of the harness's generic one"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let row = crate::host::PersonaConfig::from_config(config)?;
        let tools = ctx.service::<atomcode_harness::seams::ToolsSvc>();
        let has = |name: &str| tools.as_ref().is_some_and(|t| t.get(name).is_some());
        // Empty means "ask the running tree". A host whose provider is built by
        // a config row rather than by the host itself (`llm-atomcode-config`)
        // cannot know the model name before the tree is up, which is when the
        // row config is written — and it can be changed afterwards with
        // `--model`. Reading the seam is what the row's own documentation
        // already said it was protecting: a persona naming the previous model
        // is a quiet lie in the first line the model reads.
        let model = if row.model.is_empty() {
            ctx.service::<atomcode_harness::seams::LlmSvc>()
                .map(|llm| llm.model_name().to_string())
                .unwrap_or_default()
        } else {
            row.model.clone()
        };
        // Three kinds of thing used to be decided here and are not any more: the two delegation
        // paragraphs (`team-in-process`, `subagent-in-process`), `## TASK TRACKING` (`tool-todo`)
        // and `## CODE REVIEW` (`tool-code-review`) are each contributed by the row that mounts
        // the tool and leave with it. What stays in the persona is asked of the running tree
        // rather than of the `ATOMCODE_MEMORY_TOOL` / `ATOMCODE_REQUEST_USER_INPUT` envs the
        // chain reads, which cannot see a tree that failed to mount the tool. See
        // `coding_persona_rows`.
        let default_text = crate::persona::coding_persona_rows(
            &model,
            &row.identity(),
            &has,
            &*atomcode_harness::product_dirs(ctx)?,
        );
        let mut text = row
            .prompt_overrides
            .replace
            .as_ref()
            .or(row.system_prompt.as_ref())
            .cloned()
            .unwrap_or(default_text);
        if let Some(append) = &row.prompt_overrides.append {
            text.push_str("\n\n");
            text.push_str(append);
        }
        // Rank 0, and an id of this row's own: the identity line goes first,
        // and the generic row it replaces is removed by `CODING_ROWS` rather
        // than overwritten here.
        atomcode_harness::plugins::tools::contribute_tool_prompt(ctx, "persona-atomcode", 0, &text);
        Ok(())
    }
}

// ---- request options ----------------------------------------------------

/// The person's request options, on requests that state none of their own.
pub struct ChatOptionsPlugin;

#[derive(serde::Deserialize, Default)]
struct ChatOptionsRow {
    #[serde(default)]
    provider_effort: bool,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    temperature: Option<f32>,
    reasoning_loop_guard: Option<atomcode_kernel::reasoning_loop::ReasoningLoopConfig>,
}

struct ChatOptions {
    reasoning_effort: Option<atomcode_kernel::provider::ReasoningEffort>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    reasoning_loop_guard: Option<atomcode_kernel::reasoning_loop::ReasoningLoopConfig>,
}

#[async_trait]
impl atomcode_plexus::Waterfall<atomcode_harness::events::AgentRequest> for ChatOptions {
    async fn handle(
        &self,
        req: &mut atomcode_harness::events::ModelRequest,
        next: atomcode_plexus::Next<'_, atomcode_harness::events::AgentRequest>,
    ) -> Result<atomcode_harness::events::ModelResponse, atomcode_harness::events::RequestError>
    {
        let options = &mut req.options;
        if !options.prefer_no_thinking && options.reasoning_effort.is_none() {
            options.reasoning_effort = self.reasoning_effort;
        }
        if options.max_tokens.is_none() {
            options.max_tokens = self.max_tokens;
        }
        if options.temperature.is_none() {
            options.temperature = self.temperature;
        }
        if options.reasoning_loop_guard.is_none() {
            options.reasoning_loop_guard = self.reasoning_loop_guard.clone();
        }
        next.run(req).await
    }
}

#[async_trait]
impl Plugin for ChatOptionsPlugin {
    fn name(&self) -> &'static str {
        "chat-options"
    }
    fn description(&self) -> &'static str {
        "the person's reasoning effort, max tokens and temperature on every request"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let row: ChatOptionsRow = if config.is_null() {
            ChatOptionsRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let effort = atomcode_kernel::provider::ReasoningEffort::from_config(
            row.reasoning_effort.as_deref(),
        );
        let options = ChatOptions {
            reasoning_effort: if row.provider_effort { None } else { effort },
            max_tokens: row.max_tokens,
            temperature: row.temperature,
            reasoning_loop_guard: row.reasoning_loop_guard,
        };
        // Said the way it is applied: for every agent, unless something more
        // specific — a member's role — already said otherwise.
        if let Some(level) = effort {
            let _ = ctx.on_emit::<atomcode_harness::events::DescribeAgent>(
                move |describing: &atomcode_harness::events::Describing| {
                    let mut description =
                        describing.description.lock().expect("description poisoned");
                    description.reasoning_effort.get_or_insert(level);
                },
            );
        }
        if options.reasoning_effort.is_none()
            && options.max_tokens.is_none()
            && options.temperature.is_none()
            && options.reasoning_loop_guard.is_none()
        {
            return Ok(());
        }
        // Outermost, so a request a later row retries or trims still carries them.
        let _ = ctx.on_waterfall::<atomcode_harness::events::AgentRequest>(Arc::new(options), true);
        Ok(())
    }
}

/// `llm-delegated-host`: the model a delegated agent inheriting the
/// conversation's runs on — the runtime's own, wrapped so its spend is billed
/// to the session apart from the conversation and metered as a subagent's.
struct DelegatedLlmPlugin(Arc<dyn LlmProvider>);

#[async_trait]
impl Plugin for DelegatedLlmPlugin {
    fn name(&self) -> &'static str {
        "llm-delegated-host"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["llm-delegated"]
    }
    fn description(&self) -> &'static str {
        "the conversation's model for delegated agents, billed to the session apart from it"
    }
    async fn apply(&self, ctx: &Context, _config: &serde_json::Value) -> Result<(), String> {
        let _ = ctx
            .provide::<atomcode_harness::seams::DelegatedLlmSvc>(self.0.clone())
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod delegated_model_tests {
    use super::*;
    use atomcode_harness::seams::Models;

    /// Says which configuration entry it was built for.
    struct Named(String);

    #[async_trait]
    impl LlmProvider for Named {
        fn model_name(&self) -> &str {
            &self.0
        }
        async fn chat_stream(
            &self,
            _messages: &[atomcode_kernel::message::Message],
            _tools: &[atomcode_kernel::tool::ToolDef],
            _options: &atomcode_kernel::provider::ChatOptions,
        ) -> Result<
            futures::stream::BoxStream<'static, atomcode_kernel::stream::StreamEvent>,
            atomcode_kernel::stream::ProviderError,
        > {
            unreachable!("no request is made here")
        }
    }

    struct NamedFactory;

    impl crate::CodingProviderFactory for NamedFactory {
        fn build(
            &self,
            config: &crate::CodingAgentConfig,
            _session_id: Option<&str>,
        ) -> Result<Arc<dyn LlmProvider>, crate::ProviderBuildError> {
            Ok(Arc::new(Named(config.provider_name.clone())))
        }
    }

    fn registry(ids: &[&str]) -> Arc<atomcode_config::config::Config> {
        let entries: String = ids
            .iter()
            .map(|id| {
                format!(
                    "[providers.{id}]\ntype = \"openai\"\nmodel = \"{id}-wire\"\n\
                     api_key = \"k\"\nbase_url = \"https://{id}.example/v1\"\n"
                )
            })
            .collect();
        Arc::new(toml::from_str(&entries).unwrap())
    }

    /// After `/model`, a task told which model to use gets that one, the model the
    /// conversation was started on included.
    #[tokio::test]
    async fn a_task_asking_for_the_first_model_gets_it_after_a_switch() {
        let mut first = crate::CodingAgentConfig::new(
            "k",
            "https://first.example/v1",
            "first-wire",
            ".",
            crate::config::product_dirs_from_env(),
        );
        first.provider_name = "first".into();
        let known = registry(&["first", "second"]);
        first.subagent_config = Some(known.clone());
        crate::install_subagent_tiers(Arc::new(NamedFactory), &mut first, &known);
        let (slots, _) = ProviderSlots::new(Arc::new(Named("first".into())));
        let models = CodingModels {
            host: HostModels {
                config: known,
                providers: first.subagent_model_providers.clone().unwrap(),
                current: "first".into(),
                delegated: None,
            },
            slots: slots.clone(),
        };
        for id in ["first", "second"] {
            assert_eq!(models.provider(id).await.unwrap().model_name(), id);
        }

        let mut second = first.clone();
        second.provider_name = "second".into();
        second.subagent_config = Some(registry(&["first", "second", "third"]));
        slots.insert_mounted(Arc::new(
            MountedProvider::new(Arc::new(Named("second".into())), None).chosen_by(Some(&second)),
        ));
        crate::refresh_subagent_tiers(
            Arc::new(NamedFactory),
            &second,
            second.subagent_config.as_ref().unwrap(),
        );

        assert_eq!(models.current().as_deref(), Some("second"));
        assert_eq!(models.list().len(), 3, "the configuration it came with");
        for id in ["first", "second", "third"] {
            assert_eq!(models.provider(id).await.unwrap().model_name(), id);
        }

        // Asked for by name, the conversation's model is still the one whose spend on
        // delegated work is recorded.
        let mut models = models;
        let recorded: Arc<dyn LlmProvider> = Arc::new(Named("recorded".into()));
        models.host.delegated = Some(Arc::new(std::sync::RwLock::new(Some(recorded))));
        for (id, serves) in [("second", "recorded"), ("first", "first")] {
            assert_eq!(models.provider(id).await.unwrap().model_name(), serves);
        }
    }
}

#[cfg(test)]
mod linked_worktree_tests {
    use super::is_a_linked_worktree;

    /// Only a checkout git added BESIDE a tree counts — a submodule has a
    /// `.git` file too, and fencing a layout somebody chose on purpose would
    /// quietly forbid it.
    #[test]
    fn only_a_checkout_beside_its_tree_is_a_linked_worktree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        // A plain directory is not one at all.
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(!is_a_linked_worktree(&plain));

        // The main checkout: `.git` is a directory.
        let main = root.join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        assert!(!is_a_linked_worktree(&main));

        // A linked worktree: the pointer lives under `<common>/worktrees/<name>`.
        let linked = root.join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(
            linked.join(".git"),
            "gitdir: /somewhere/.git/worktrees/linked\n",
        )
        .unwrap();
        assert!(is_a_linked_worktree(&linked));

        // A submodule: a `.git` FILE as well, pointing at `.git/modules/<name>`
        // instead. This is the false positive the pointer's own path rules out.
        let submodule = root.join("submodule");
        std::fs::create_dir_all(&submodule).unwrap();
        std::fs::write(submodule.join(".git"), "gitdir: ../.git/modules/inner\n").unwrap();
        assert!(
            !is_a_linked_worktree(&submodule),
            "a submodule is a nested repository somebody chose, not a checkout to fence"
        );

        // A `.git` file that is not a pointer at all: nothing is concluded.
        let junk = root.join("junk");
        std::fs::create_dir_all(&junk).unwrap();
        std::fs::write(junk.join(".git"), "not a pointer").unwrap();
        assert!(!is_a_linked_worktree(&junk));
    }
}

#[cfg(test)]
mod delegated_restriction_tests {
    use super::*;

    /// Only the conversation's own request restates the person's execution
    /// restriction; a delegated agent's carries the lead's task, and re-reading
    /// it would lift the restriction while the lead is still held to it.
    #[tokio::test]
    async fn a_delegated_request_never_restates_the_persons_restriction() {
        let app = App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::empty(),
        );
        let root = app.context();
        assert!(restates_the_persons_restriction(&root));

        let member = root.isolate();
        let _lane = member
            .provide::<atomcode_harness::seams::DelegationLaneSvc>(Arc::new(
                atomcode_harness::seams::DelegationLane {
                    scopes: vec!["**".into()],
                },
            ))
            .unwrap();
        let tree = root.clone();
        let restates = atomcode_harness::agent::as_agent(member, async move {
            restates_the_persons_restriction(&tree)
        })
        .await;
        assert!(!restates);
    }
}
