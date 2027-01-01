//! Model-facing tools that reach the outside **only** through the execution
//! world seams.
//!
//! Point `fs` or `shell` somewhere else and every one of these follows, which
//! is what makes "run this agent against a sandbox" a config change rather than
//! a parallel tool implementation.
//!
//! # These used to be a second implementation. They are not.
//!
//! This module once carried its own `read_file` / `write_file` / `edit_file` /
//! `list_directory` / `bash` — ~560 lines that existed only because the
//! production tools in `atomcode-capabilities` reached the disk and spawned
//! processes directly, and so could not be pointed anywhere else. The default
//! tree therefore ran those lines while the shipped agent ran the real ones,
//! and they agreed on nothing finer than "it reads files" / "it runs commands":
//! encoding detection, line endings, oversize handling, diff application,
//! destructive-command classification, tty detach and process-tree reaping were
//! all different, and the differential rig could not see it because it compares
//! event streams rather than tool output.
//!
//! The seams moved down instead: `atomcode_capabilities::world` now sits under
//! the real tools, so these rows mount *those*, handed a world. This row and the
//! production `tool-fs` / `tool-bash` rows differ by one argument.

use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::tools::{
    BashTool, EditFileTool, GlobTool, GrepTool, ListDirTool, ReadFileTool, SearchReplaceTool,
    WriteFileTool,
};
use atomcode_kernel::tool::Tool;
use atomcode_plexus::{Context, Plugin};
use serde_json::Value;

use crate::seams::{FsSvc, ShellSvc};

pub struct FsWorldToolsPlugin;

#[async_trait]
impl Plugin for FsWorldToolsPlugin {
    fn name(&self) -> &'static str {
        "tool-fs-world"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools", "fs"]
    }
    fn description(&self) -> &'static str {
        "read/write/edit/list, routed through the `fs` seam"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        #[derive(serde::Deserialize, Default)]
        struct Row {
            /// Whether `read_file` may hand an image back as a picture — the
            /// running model's capability, so a model switch patches it.
            #[serde(default)]
            vision: bool,
        }
        let row: Row = if config.is_null() {
            Row::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let fs = ctx.require::<FsSvc>().map_err(|e| e.to_string())?;
        let dirs = (*crate::product_dirs(ctx)?).clone();
        // The SAME implementations `tool-fs` mounts, handed a world instead of
        // the local disk. There is no second copy of `read_file` any more: this
        // row and that one differ by one argument, which is the whole claim the
        // `fs` seam was built to make.
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(ReadFileTool::with_world(row.vision, fs.clone())),
            Arc::new(
                WriteFileTool::with_world(fs.clone())
                    .with_file_diffs(atomcode_capabilities::tools::SensitivePaths::of(&dirs)),
            ),
            Arc::new(
                EditFileTool::with_world(fs.clone())
                    .with_file_diffs(atomcode_capabilities::tools::SensitivePaths::of(&dirs)),
            ),
            Arc::new(ListDirTool::with_world(fs.clone(), dirs.clone())),
            // Same family, same argument. Its own doc says routing through the
            // world is why it waited for `walk` — "a fenced or read-only world
            // refuses the write it would have refused for `write_file`" — so
            // leaving it out was an omission, not a boundary. Found by comparing
            // this catalog against the chain's.
            Arc::new(SearchReplaceTool::with_world(fs.clone(), dirs.clone())),
        ];
        super::tools::mount(ctx, tools)?;
        // The model is told which world it is in, because "the file is not
        // there" and "the file is not there *in this world*" are different
        // problems and only one of them is the model's to solve.
        super::tools::contribute_tool_prompt(
            ctx,
            "tool-fs-world",
            50,
            &format!(
                "Files you read and write live in this execution world: {}. Read a file before \
                 editing it, and prefer `edit_file` over rewriting a whole file.",
                fs.describe()
            ),
        );
        Ok(())
    }
}

// ---- search -------------------------------------------------------------

pub struct SearchWorldToolsPlugin;

#[async_trait]
impl Plugin for SearchWorldToolsPlugin {
    fn name(&self) -> &'static str {
        "tool-search-world"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools", "fs"]
    }
    fn description(&self) -> &'static str {
        "grep and glob, routed through the `fs` seam"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let options: atomcode_capabilities::world::WalkOptions = if config.is_null() {
            Default::default()
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| format!("bad tool-search-world config: {e}"))?
        };
        let fs = ctx.require::<FsSvc>().map_err(|e| e.to_string())?;
        let dirs = (*crate::product_dirs(ctx)?).clone();
        // These were the two tools a fenced world could not contain: they walked
        // the host disk with their own `ignore::WalkBuilder`. The walk and the
        // search are the world's now (`FileSystem::walk` / `search`), so a
        // fenced root refuses them before an entry is read.
        super::tools::mount(
            ctx,
            vec![
                Arc::new(
                    GrepTool::with_world(fs.clone(), dirs.clone()).with_options(options.clone()),
                ),
                Arc::new(GlobTool::with_world(fs.clone(), dirs).with_options(options)),
            ],
        )?;
        super::tools::contribute_tool_prompt(
            ctx,
            "tool-search-world",
            52,
            "Prefer `grep`/`glob` over listing directories by hand when you are looking for \
             something by name or content.",
        );
        Ok(())
    }
}

// ---- bash ---------------------------------------------------------------

pub struct BashWorldToolPlugin;

#[async_trait]
impl Plugin for BashWorldToolPlugin {
    fn name(&self) -> &'static str {
        "tool-bash-world"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools", "shell"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // `operations` is where this row tells `describe_self` that the
        // person has a way to see and stop the background jobs it creates.
        &["output-artifacts", "operations"]
    }
    fn description(&self) -> &'static str {
        "shell execution, routed through the `shell` seam"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let shell = ctx.require::<ShellSvc>().map_err(|e| e.to_string())?;
        // The production `bash` — destructive-command classifier, timeout clamp
        // and its advice, terminal-output sanitising — handed a world. What used
        // to be a 150-line stand-in with a 16-word read-only allow-list is gone;
        // the timeout ceiling and output framing are the tool's own, as they are
        // for `tool-bash`.
        let sensitive =
            atomcode_capabilities::tools::SensitivePaths::of(&*crate::product_dirs(ctx)?);
        let provider = super::tools::shell_output_provider(ctx);
        super::tools::mount(
            ctx,
            atomcode_capabilities::tools::powershell::PowerShellTool::tools(
                shell.clone(),
                sensitive.clone(),
                provider.clone(),
                super::tools::shell_timeout_policy(ctx),
            )
            .await,
        )?;
        let bash = BashTool::with_world(shell.clone(), sensitive.clone())
            .with_execution_observer(super::tools::shell_execution_observer(ctx))
            .with_timeout_policy(super::tools::shell_timeout_policy(ctx))
            .with_output_preview_provider(provider.clone());
        let poll = Arc::new(
            atomcode_capabilities::tools::bash::BashPollTool::with_output_preview_provider(
                provider.clone(),
            ),
        );
        super::tools::mount(
            ctx,
            vec![
                Arc::new(bash),
                Arc::new(
                    atomcode_capabilities::tools::bash::BashStartTool::with_world(
                        shell.clone(),
                        sensitive,
                    )
                    .with_output_preview_provider(provider),
                ),
                poll,
                Arc::new(atomcode_capabilities::tools::bash::BashKillTool),
            ],
        )?;
        super::tools::contribute_tool_prompt(
            ctx,
            "tool-bash-world",
            51,
            &format!(
                "Shell commands run through: {}. Quote paths that contain spaces. \
                 Anything meant to keep running — a dev server, a watcher, `npm run dev` — goes through \
                 `bash_start`: read its output with `bash_poll` and stop it with `bash_kill`. \
                 Long builds/tests also use `bash_start`, waited for as the background \
                 completion policy says (unless the host says it resumes you, with `bash_poll` \
                 until the job ends), instead of shell sleep or duplicate builds. Do not \
                 background it inside `bash` (`&`, `nohup`, `start`); a `bash` call is for a command that \
                 finishes. Preserve the original build/test exit status; output-filtering or \
                 status-printing wrappers can hide failures.",
                shell.describe()
            ),
        );
        // The person has a way to see and stop these jobs without asking you:
        // `/work` lists what the host still holds, `/work see <job>` reads
        // one, and `/work drop <job>` stops it and forgets it. Said here
        // because this row is the one that creates the jobs — a model that
        // does not know can leave a dev server running with no way for the
        // person to reach it.
        //
        // **Its own topic id, and its own row's id.** `describe_self` keys
        // these by id and takes one away with the row that wrote it, so two
        // rows under one id tie their lifetimes together: whichever leaves
        // first takes the other's words with it (`docs/adr/0019`).
        //
        // **Both rows say this when both are mounted.** This row and
        // `tool-bash` are twins that claim the same tool names, so the
        // catalog refuses the second one in an ordinary tree — but a tree that
        // narrows the catalog can mount both, and then both register, under
        // their own topics. That is why the topics differ and the text does
        // not: each row says the same thing about the same shared table, and
        // each takes its own words away when it goes.
        crate::plugins::self_knowledge::describes(
            ctx,
            "tool-bash-world",
            52,
            &super::tools::background_jobs_advice(ctx),
        );
        Ok(())
    }
}
