//! # atomcode-harness — AtomCode's coding agent, reassembled as a plugin tree
//!
//! The same capabilities the shipped agent uses (the OpenAI-compatible adapter,
//! the real fs and bash tools, argument repair) mounted on
//! [`atomcode_plexus`] instead of a builder chain. The difference is not what it
//! can do — it is what a user can change without a fork:
//!
//! | in `atomcode-coding` | here |
//! |---|---|
//! | `Agent::builder().provider(..).tools(..).middleware(..)` in `assemble.rs` | rows in a config tree |
//! | the turn loop is `atomcode_kernel::agent` | the turn loop is the `agent-loop` row |
//! | approval is a `ToolMiddleware` compiled into the assembly | a listener on `tools/execute`, mounted by a row |
//! | the persona is a `String` the assembly passes in | a fragment contributed to the `system-prompt` registry |
//! | swapping the provider means editing `assemble.rs` | `[[patch]] id = "llm"` |
//!
//! ```no_run
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! use atomcode_harness::{bundle, plugins};
//! use atomcode_plexus::App;
//!
//! let mut app = App::new(plugins::catalog(), bundle::tree(&[])?);
//! app.start().await?;
//! let outcome = atomcode_harness::run_turn(&app, "list the files here").await?;
//! println!("{}", outcome.text);
//! # Ok(()) }
//! ```

pub mod agent;
pub mod bundle;
pub mod commands;
pub mod control;
pub mod diagnostics;
pub mod events;
pub mod exec;
pub mod feed;
pub mod launch;
pub mod model_source;
pub mod plugins;
pub mod profile;
pub mod result_presentation;
pub mod seam_map;
pub mod seams;
pub mod session;
pub mod tail;

/// The reasoning-effort levels a model may be asked for, re-exported from the
/// one place that defines them so a front end can offer exactly the values the
/// rest of the stack accepts.
///
/// A re-export rather than a second list: a front end that spelled its own would
/// be able to offer a level nothing parses, or hide one that works — and the
/// two would drift with nothing to catch it.
pub use atomcode_config::config::REASONING_EFFORT_LEVELS;

/// The id of the row that carries the session's reasoning-effort level.
///
/// Spelled once, because three places have to agree on it: the bundle mounts it,
/// `--effort` patches it, and `/effort` patches and reads it. A typo in any of
/// them would address a row that does not exist — which the tree reports as "no
/// such row" only if the caller asks; a silent no-op is the other outcome.
pub const REASONING_EFFORT_ROW: &str = "reasoning-effort";

use std::path::PathBuf;

/// Where the harness keeps its own state (`$ATOMCODE_HOME`, else `~/.atomcode`).
///
/// One resolver, so every persisting plugin agrees on the root and a test can
/// redirect all of them at once.
pub fn home() -> PathBuf {
    // Delegates: the answer lives in `model_source` with the rest of "where do
    // things live", so there is one definition of it rather than one per caller.
    model_source::atomcode_home()
}

/// The tree's [`ProductDirs`](atomcode_capabilities::ProductDirs), as the
/// `product-dirs` row provided them. A row that persists or guards anything
/// takes its directories from here — and fails to mount when the row is
/// missing, rather than guessing a tree of its own.
pub fn product_dirs(
    ctx: &atomcode_plexus::Context,
) -> Result<Arc<atomcode_capabilities::ProductDirs>, String> {
    ctx.service::<seams::ProductDirsSvc>()
        .ok_or_else(|| "the `product-dirs` seam must be filled first".to_string())
}

use std::sync::Arc;

use atomcode_plexus::{App, PlexusError};

use crate::agent::{Agent, CreateAgent};
use crate::seams::{AgentLoopSvc, AgentsSvc, TurnOutcome};

/// Create an agent in the running tree, with the session the `session` row
/// describes.
///
/// It gets a realm of its own with its own log, so anything registered through
/// `agent.ctx()` is scoped to it. Announced on `agent/created` once it is
/// whole, so a UI or supervisor can attach without being told.
pub async fn create_agent(app: &App) -> Result<Arc<Agent>, String> {
    let ctx = app.context();
    let agents = ctx.require::<AgentsSvc>().map_err(|e| e.to_string())?;
    agents.create(&ctx, CreateAgent::root(&ctx)).await
}

/// Drive one turn for an existing agent, whose inbox already has work.
pub async fn drive(app: &App, agent: &Agent) -> Result<TurnOutcome, PlexusError> {
    let driver = app.context().require::<AgentLoopSvc>()?;
    Ok(driver.drive(agent).await)
}

/// The one-shot convenience: an agent, one message, one turn.
///
/// The caller names no implementation — which is the point. A profile that
/// mounts a different driver changes what this does with no change here.
pub async fn run_turn(app: &App, prompt: &str) -> Result<TurnOutcome, String> {
    // The tree's own conversation: the one agent if there is one, created if
    // there is none. Two turns through here continue one session, which is
    // what a caller with no handle on an agent means by "a turn".
    let ctx = app.context();
    let agents = ctx.require::<AgentsSvc>().map_err(|e| e.to_string())?;
    let agent = match agents.list().as_slice() {
        [only] => only.clone(),
        [] => create_agent(app).await?,
        _ => return Err("several agents exist; drive one of them directly".into()),
    };
    agent.send(prompt);
    drive(app, &agent).await.map_err(|e| e.to_string())
}
