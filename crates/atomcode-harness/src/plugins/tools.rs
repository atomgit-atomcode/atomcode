//! Tool plugins built on AtomCode's production tool implementations.
//!
//! `tool-fs` is the **alternative** to `tool-fs-world`: same four tool names,
//! full production behaviour, but it talks to the local disk directly instead of
//! going through the `fs` seam. Exactly one of the two may be mounted — the tool
//! catalog refuses a duplicate name — which is the honest way to express "you
//! can have sandbox portability or you can have the battle-tested local
//! implementation, and the config picks".
//!
//! `tool-search` is orthogonal to both: grep and glob are search, not a view of
//! one execution world, so they mount alongside either.

use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::tools::{
    AstGrepTool, BashTool, EditFileTool, GlobTool, GrepTool, ListDirTool, ReadFileTool,
    WriteFileTool,
};

use atomcode_kernel::tool::Tool;
use atomcode_plexus::{Context, Plugin};
use serde::Deserialize;
use serde_json::Value;

use crate::seams::{SystemPromptSvc, ToolBox, ToolsSvc};

/// Register `tools` into the catalog and file the matching removal with the
/// fiber. Shared by every tool plugin — the one place that knows a tool mount
/// is two halves.
///
/// **Public across crates on purpose.** Rows live outside this crate too — the
/// coding runtime mounts its own tools from `atomcode-coding` — and a door a
/// caller cannot reach is a door that gets copied. Every copy is a chance to
/// forget the second half and leave a tool in the catalog after its row is
/// gone; five rows had copied it by hand before this was public — `docs/adr/0019`
/// counted four of them in 2026-09-14, and the fifth arrived after.
///
/// One caller is deliberately not here: `publish_mcp` in `atomcode-coding`
/// republishes a server's tools many times over one row's life and files a
/// single removal for the lot when the row leaves, so a per-tool effect each
/// time would pile up. That shape is the exception the guard in
/// `tests/tool_mounts.rs` names.
pub fn mount(ctx: &Context, tools: Vec<Arc<dyn Tool>>) -> Result<(), String> {
    let toolbox = ctx.require::<ToolsSvc>().map_err(|e| e.to_string())?;
    mount_into(ctx, &toolbox, tools)
}

/// [`mount`] for a row whose tool half is optional: no catalog is not an error,
/// it is one less half to do.
///
/// The rows that say who the agent is mount this way — they must still answer
/// in a tree that mounts no tools at all, an eval harness say.
pub fn mount_optional(ctx: &Context, tools: Vec<Arc<dyn Tool>>) -> Result<(), String> {
    let Some(toolbox) = ctx.service::<ToolsSvc>() else {
        return Ok(());
    };
    mount_into(ctx, &toolbox, tools)
}

/// The two halves themselves, so the two doors cannot drift apart.
fn mount_into(
    ctx: &Context,
    toolbox: &Arc<ToolBox>,
    tools: Vec<Arc<dyn Tool>>,
) -> Result<(), String> {
    let owner = ctx.entry();
    for tool in tools {
        let name = tool.name().to_string();
        // The row's own id travels with the tool: a host narrowing the catalog
        // can then say `tool-fs-world:read_file` and leave everyone else's
        // `read_file` alone (`ToolPolicy`).
        toolbox.register_from(&owner, tool)?;
        let toolbox = toolbox.clone();
        let _ = ctx.effect(move || toolbox.unregister(&name));
    }
    Ok(())
}

/// Contribute a prompt fragment that disappears with its plugin.
///
/// Two halves again, and the second one is the whole point: `PromptRegistry`
/// keys by id and has no idea who contributed what, so the `ctx.effect` filed
/// here is the only thing that takes a row's text out of the prompt when the
/// row goes. A row that writes the halves by hand can write one and stop —
/// two product rows had, and a live patch that disabled them left their text
/// in front of the model (`atomcode-coding/tests/prompt_fragments.rs`).
///
/// **Public across crates**, for the same reason [`mount`] is.
///
/// The exception, as with [`mount`]: `reload_skills_live` in `atomcode-coding`
/// re-contributes under a live row's id and removes it by hand when the catalog
/// empties. It is not mounting anything, so there is no row for it to leave
/// with.
pub fn contribute_prompt(ctx: &Context, id: &str, rank: i32, text: &str) {
    let Some(prompts) = ctx.service::<SystemPromptSvc>() else {
        return;
    };
    prompts.contribute(id, rank, text);
    let id = id.to_string();
    let prompts = prompts.clone();
    let _ = ctx.effect(move || prompts.remove(&id));
}

/// [`contribute_prompt`] for text that teaches a tool.
///
/// The row stays mounted while the person turns one of its tools off (and while
/// a config excludes it): the tool leaves the catalog but the row's words
/// would otherwise stay in front of the model naming something it cannot call.
/// So the text is rendered from the live catalog each request: the sentence
/// naming a tool that is no longer offered is dropped, while the rest stays —
/// and it comes back when the tool is put on again.
pub fn contribute_tool_prompt(ctx: &Context, id: &str, rank: i32, text: &str) {
    let Some(prompts) = ctx.service::<SystemPromptSvc>() else {
        return;
    };
    let watched = ctx.clone();
    let text = text.to_string();
    prompts.contribute_live(
        id,
        rank,
        Arc::new(move || {
            let hidden = hidden_tool_names(&watched);
            if hidden.is_empty() {
                return Some(text.clone());
            }
            let kept = without_tool_mentions(&text, &hidden);
            (!kept.trim().is_empty()).then_some(kept)
        }),
    );
    let id = id.to_string();
    let prompts = prompts.clone();
    let _ = ctx.effect(move || prompts.remove(&id));
}

/// Tools this tree knows about but is not offering right now: held back by the
/// person's `/toolbox` switch, or excluded by the config at registration.
fn hidden_tool_names(ctx: &Context) -> std::collections::BTreeSet<String> {
    let Some(tools) = ctx.service::<ToolsSvc>() else {
        return Default::default();
    };
    let mut hidden: std::collections::BTreeSet<String> = tools.held_back().into_iter().collect();
    for entry in tools.turned_away() {
        let name = entry
            .rsplit_once(':')
            .map(|(_, name)| name)
            .unwrap_or(&entry);
        hidden.insert(name.to_string());
    }
    hidden
}

/// Drop the sentences that name a hidden tool, keeping every other sentence
/// byte for byte. `hidden` is empty in the ordinary tree, where the caller
/// returns the text untouched.
fn without_tool_mentions(text: &str, hidden: &std::collections::BTreeSet<String>) -> String {
    if hidden.is_empty() {
        return text.to_string();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len());
    let mut segment_start = 0usize;
    for (idx, (byte, ch)) in chars.iter().enumerate() {
        let mut end = byte + ch.len_utf8();
        let boundary = if *ch == '\n' {
            true
        } else if matches!(ch, '.' | '!' | '?' | '。' | '！' | '？') {
            let next = chars.get(idx + 1).map(|(_, c)| *c);
            // An ASCII period ends a sentence only when whitespace or a closing
            // mark follows, so `e.g.` and `1.0` stay in their sentence.
            let ends = *ch as u32 > 127
                || next
                    .is_none_or(|c| c.is_whitespace() || matches!(c, '"' | ')' | ']' | '`' | '*'));
            if ends {
                let mut j = idx + 1;
                while let Some((space_byte, space)) = chars.get(j) {
                    if *space == ' ' || *space == '\t' {
                        end = space_byte + space.len_utf8();
                        j += 1;
                    } else {
                        break;
                    }
                }
            }
            ends
        } else {
            false
        };
        if boundary {
            let sentence = &text[segment_start..end];
            if !names_tool(sentence, hidden) {
                out.push_str(sentence);
            }
            segment_start = end;
        }
    }
    if segment_start < text.len() {
        let tail = &text[segment_start..];
        if !names_tool(tail, hidden) {
            out.push_str(tail);
        }
    }
    out
}

/// Is `name` in `text` as a whole identifier? `bash` must not be found inside
/// `bash_start`, nor `grep` inside `grep_notes`.
fn names_tool(text: &str, hidden: &std::collections::BTreeSet<String>) -> bool {
    hidden.iter().any(|name| {
        if name.is_empty() {
            return false;
        }
        let mut from = 0usize;
        while let Some(found) = text[from..].find(name.as_str()) {
            let start = from + found;
            let end = start + name.len();
            let before = text[..start].chars().next_back();
            let after = text[end..].chars().next();
            let boundary =
                |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            if boundary(before) && boundary(after) {
                return true;
            }
            let next = text[start..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
            from = start + next;
        }
        false
    })
}

/// What the person is told about the background jobs the shell row creates.
///
/// **Shared by both rows that mount the trio** — the local `tool-bash` and the
/// world-routed `tool-bash-world`. They create the same job table either way
/// (the store is process-wide), so a tree that swaps one row for the other
/// must not lose what the person can do with the jobs that row leaves behind:
/// a description that vanished with a row is a description the model no
/// longer has.
pub(super) const BACKGROUND_JOBS_ADVICE: &str =
    "BACKGROUND JOBS — the shell commands meant to keep running go through \
     `bash_start`. The TUI's `/work` lists the jobs the host still holds, and `/work see <job>` \
     reads one. `/work drop <job>` removes the task when the host can safely signal its process \
     tree. Otherwise the task stays available for inspection. Other frontends have no `/work` \
     yet. Jobs from other sessions on the same host are also listed. Say the job id when you \
     report on one so the person can find it.";

pub(super) const BACKGROUND_JOBS_ADVICE_WITHOUT_START: &str =
    "BACKGROUND JOBS — the TUI's `/work` lists the jobs the host still holds, and `/work see <job>` \
     reads one. `/work drop <job>` removes the task when the host can safely signal its process \
     tree. Otherwise the task stays available for inspection. Other frontends have no `/work` \
     yet. Jobs from other sessions on the same host are also listed. Say the job id when you \
     report on one so the person can find it.";

#[derive(Debug, Deserialize, Default)]
struct FsRow {
    /// Whether `read_file` may hand an image back as a picture. A model-capability
    /// decision, so it is config, not code.
    #[serde(default)]
    vision: bool,
}

pub struct FsToolsPlugin;

#[async_trait]
impl Plugin for FsToolsPlugin {
    fn name(&self) -> &'static str {
        "tool-fs"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn description(&self) -> &'static str {
        "read/write/edit/list against the local disk (the alternative to tool-fs-world)"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: FsRow = if config.is_null() {
            FsRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let dirs = crate::product_dirs(ctx)?;
        mount(
            ctx,
            vec![
                Arc::new(ReadFileTool::new(row.vision)),
                Arc::new(
                    WriteFileTool::default()
                        .with_file_diffs(atomcode_capabilities::tools::SensitivePaths::of(&dirs)),
                ),
                Arc::new(
                    EditFileTool::default()
                        .with_file_diffs(atomcode_capabilities::tools::SensitivePaths::of(&dirs)),
                ),
                Arc::new(ListDirTool::new((*dirs).clone())),
            ],
        )?;
        contribute_tool_prompt(
            ctx,
            "tool-fs",
            50,
            "Read a file before editing it. Prefer `edit_file` over rewriting a whole file with \
             `write_file`, and prefer `grep`/`glob` over listing directories by hand.",
        );
        Ok(())
    }
}

/// Explicit row: requires the host's artifact store before mounting either tool.
pub struct PatchToolsPlugin;
#[async_trait]
impl Plugin for PatchToolsPlugin {
    fn name(&self) -> &'static str {
        "tool-patch"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools", "fs", "output-artifacts"]
    }
    fn description(&self) -> &'static str {
        "import immutable user diffs and apply them by verified reference"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let world = ctx
            .require::<crate::seams::FsSvc>()
            .map_err(|e| e.to_string())?;
        mount(
            ctx,
            vec![
                Arc::new(atomcode_capabilities::tools::ImportPatchTool::new(
                    world.clone(),
                    patch_input_provider(ctx),
                    atomcode_capabilities::tools::SensitivePaths::of(&*crate::product_dirs(ctx)?),
                )),
                Arc::new(atomcode_capabilities::tools::ApplyPatchTool::new(
                    world,
                    patch_input_provider(ctx),
                )),
            ],
        )
    }
}

pub struct BashToolPlugin;

pub(super) fn patch_input_provider(
    ctx: &Context,
) -> atomcode_capabilities::tools::output_artifact::ArtifactStoreProvider {
    use crate::agent::OnlySession;
    let ctx = ctx.clone();
    Arc::new(move || {
        let scoped = crate::agent::scoped(&ctx);
        let session = scoped.only_session()?;
        let store = scoped.service::<crate::seams::OutputArtifactsSvc>()?;
        Some(Arc::new(store.scoped_inputs(session.id())))
    })
}

pub(super) fn shell_output_provider(
    ctx: &Context,
) -> atomcode_capabilities::tools::output_artifact::ArtifactStoreProvider {
    let ctx = ctx.clone();
    Arc::new(move || ctx.service::<crate::seams::OutputArtifactsSvc>())
}

#[async_trait]
impl Plugin for BashToolPlugin {
    fn name(&self) -> &'static str {
        "tool-bash"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        // `operations` is where this row tells `describe_self` that the
        // person has a way to see and stop the background jobs it creates.
        &["output-artifacts", "operations"]
    }
    fn description(&self) -> &'static str {
        "shell execution"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let sensitive =
            atomcode_capabilities::tools::SensitivePaths::of(&*crate::product_dirs(ctx)?);
        let provider = shell_output_provider(ctx);
        mount(
            ctx,
            atomcode_capabilities::tools::powershell::PowerShellTool::tools(
                Arc::new(atomcode_capabilities::world::LocalShell),
                sensitive.clone(),
                provider.clone(),
                shell_timeout_policy(ctx),
            )
            .await,
        )?;
        let bash = BashTool::new(sensitive.clone())
            .with_output_preview_provider(provider.clone())
            .with_execution_observer(shell_execution_observer(ctx))
            .with_timeout_policy(shell_timeout_policy(ctx));
        let poll = Arc::new(
            atomcode_capabilities::tools::bash::BashPollTool::with_output_preview_provider(
                provider.clone(),
            ),
        );
        // The background trio beside it: a dev server, a watcher or anything
        // else meant to keep running goes through `bash_start`, not `bash`.
        mount(
            ctx,
            vec![
                Arc::new(bash),
                Arc::new(
                    atomcode_capabilities::tools::bash::BashStartTool::new(sensitive)
                        .with_output_preview_provider(provider),
                ),
                poll,
                Arc::new(atomcode_capabilities::tools::bash::BashKillTool),
            ],
        )?;
        contribute_tool_prompt(
            ctx,
            "tool-bash",
            51,
            "Use `bash` for builds, tests, and git. Quote paths that contain spaces. \
             Anything meant to keep running — a dev server, a watcher, `npm run dev` — goes through \
             `bash_start`: read its output with `bash_poll` and stop it with `bash_kill`. \
             Long builds/tests also use `bash_start`, waited for as the background \
             completion policy says (unless the host says it resumes you, with `bash_poll` \
             until the job ends), instead of shell sleep or duplicate builds. Do not \
             background it inside `bash` (`&`, `nohup`, `start`); a `bash` call is for a command that \
             finishes. Preserve the original build/test exit status; output-filtering or \
             status-printing wrappers can hide failures.",
        );
        // The person has a way to see and stop these jobs without asking you:
        // `/work` lists what the host still holds, `/work see <job>` reads
        // one, and `/work drop <job>` signals it before removing the record. Said here
        // because this row is the one that creates the jobs — a model that
        // does not know can leave a dev server running with no way for the
        // person to reach it.
        //
        // **Its own topic id, and its own row's id.** `describe_self` keys
        // these by id and takes one away with the row that wrote it, so two
        // rows under one id tie their lifetimes together: whichever leaves
        // first takes the other's words with it (`docs/adr/0019`). The row id
        // is the id — as it is everywhere else in this file.
        //
        // **Both rows say this when both are mounted.** They are twins that
        // claim the same tool names, so the catalog refuses the second one in
        // an ordinary tree — but a tree that narrows the catalog can mount
        // both, and then both register, under their own topics. That is why
        // the topics differ and the text does not: each row says the same
        // thing about the same shared table, and each takes its own words
        // away when it goes.
        //
        // **The advice names the tools this tree actually has.** A config
        // that narrows the catalog can leave `bash_start` out, and telling the
        // model to use a tool that is not there is worse than saying nothing:
        // it will try, fail, and report the failure as the tool's.
        crate::plugins::self_knowledge::describes(
            ctx,
            "tool-bash",
            52,
            &background_jobs_advice(ctx),
        );
        Ok(())
    }
}

/// The background-jobs advice, with the tools this tree actually has.
///
/// `bash_start` is what starts a job that keeps running, so the advice that
/// says "a job is a `bash_start` job" is only true when the tree has it.
pub(super) fn background_jobs_advice(ctx: &Context) -> String {
    let has_start = ctx
        .service::<ToolsSvc>()
        .is_some_and(|tools| tools.get("bash_start").is_some());
    background_jobs_advice_for(has_start)
}

/// The advice for a tree that has `bash_start`, or one that does not.
///
/// **The two texts differ in one thing: the tool they name.** The variant
/// without `bash_start` does not mention it, because a model told to use a
/// tool that is not there will try, fail, and report the failure as the
/// tool's fault.
fn background_jobs_advice_for(has_start: bool) -> String {
    if has_start {
        BACKGROUND_JOBS_ADVICE.to_owned()
    } else {
        BACKGROUND_JOBS_ADVICE_WITHOUT_START.to_owned()
    }
}

/// Structural search. Separate from grep because it is a different question:
/// grep finds text, `ast_grep` finds shapes, and an audit asks the second kind.
pub struct AstGrepPlugin;

#[async_trait]
impl Plugin for AstGrepPlugin {
    fn name(&self) -> &'static str {
        "tool-ast-grep"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "structural (AST) search"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        mount(ctx, vec![Arc::new(AstGrepTool) as Arc<dyn Tool>])?;
        contribute_tool_prompt(
            ctx,
            "tool-ast-grep",
            54,
            "Use `ast_grep` when you are looking for a code *shape* rather than a string — \
             a call pattern, a construct, an idiom.",
        );
        Ok(())
    }
}

pub struct SearchToolsPlugin;

#[async_trait]
impl Plugin for SearchToolsPlugin {
    fn name(&self) -> &'static str {
        "tool-search"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn description(&self) -> &'static str {
        "grep and glob over the working directory"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let options: atomcode_capabilities::world::WalkOptions = if config.is_null() {
            Default::default()
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| format!("bad tool-search config: {e}"))?
        };
        mount(ctx, {
            let dirs = (*crate::product_dirs(ctx)?).clone();
            vec![
                Arc::new(GrepTool::new(dirs.clone()).with_options(options.clone())),
                Arc::new(GlobTool::new(dirs).with_options(options)),
            ]
        })?;
        contribute_tool_prompt(
            ctx,
            "tool-search",
            52,
            "For a known file path, call `read_file` directly: ignored files can still be read. \
             Use `grep`/`glob` to discover unknown paths. An empty filtered search does not prove absence. \
             If needed, explicitly scope the provided directory and choose respect_gitignore=false, \
             include_hidden=true, or follow_symlinks=true independently; do not expand to the whole disk.",
        );
        Ok(())
    }
}

/// Read the live optional observer so host rows can mount after the tool row.
pub(super) fn shell_execution_observer(
    ctx: &Context,
) -> Arc<dyn atomcode_capabilities::tools::bash::ShellExecutionObserver> {
    struct Observer(Context);
    impl atomcode_capabilities::tools::bash::ShellExecutionObserver for Observer {
        fn interested(&self, ctx: &atomcode_kernel::tool::ToolContext) -> bool {
            self.0
                .service::<crate::seams::ShellExecutionSvc>()
                .is_some_and(|observer| observer.interested(ctx))
        }
        fn completed(
            &self,
            ctx: &atomcode_kernel::tool::ToolContext,
            receipt: &atomcode_capabilities::tools::bash::ShellExecutionReceipt,
        ) {
            if let Some(observer) = self.0.service::<crate::seams::ShellExecutionSvc>() {
                observer.completed(ctx, receipt);
            }
        }
    }
    Arc::new(Observer(ctx.clone()))
}

/// The host's answer, read live, and only while this tree has the tools a job is
/// followed with: a job nobody can poll or stop would be lost rather than kept.
pub(super) fn shell_timeout_policy(
    ctx: &Context,
) -> Arc<dyn atomcode_capabilities::tools::bash::TimeoutPolicy> {
    struct Policy(Context);
    impl atomcode_capabilities::tools::bash::TimeoutPolicy for Policy {
        fn keeps_running(&self) -> bool {
            self.0
                .service::<crate::seams::ShellTimeoutSvc>()
                .is_some_and(|policy| policy.keeps_running())
                && self.0.service::<ToolsSvc>().is_some_and(|tools| {
                    tools.get("bash_poll").is_some() && tools.get("bash_kill").is_some()
                })
        }
    }
    Arc::new(Policy(ctx.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The advice names the tool the tree has.
    ///
    /// A model told to use a tool that is not there will try, fail, and
    /// report the failure as the tool's — so the variant without
    /// `bash_start` must not mention it at all.
    #[test]
    fn the_advice_names_the_tool_the_tree_actually_has() {
        let with = background_jobs_advice_for(true);
        assert!(
            with.contains("bash_start"),
            "a tree with the tool names it: {with}"
        );

        let without = background_jobs_advice_for(false);
        assert!(
            !without.contains("bash_start"),
            "a tree without it must not name it: {without}"
        );
        // The rest is the same advice — the person can still see and stop the
        // jobs either way.
        assert!(
            without.contains("/work"),
            "and it still says how the person sees them: {without}"
        );
    }

    #[test]
    fn a_sentence_naming_a_hidden_tool_drops_and_the_rest_stays() {
        let hidden: std::collections::BTreeSet<String> =
            ["ast_grep".to_string()].into_iter().collect();
        let text = "Use `ast_grep` for shapes. Use `grep` for text.";
        let kept = without_tool_mentions(text, &hidden);
        assert_eq!(kept, "Use `grep` for text.");
        assert_eq!(
            without_tool_mentions("nothing hidden here", &Default::default()),
            "nothing hidden here"
        );
    }

    #[test]
    fn a_whole_fragment_that_only_names_the_hidden_tool_is_empty() {
        let hidden: std::collections::BTreeSet<String> =
            ["ast_grep".to_string()].into_iter().collect();
        let kept = without_tool_mentions(
            "Use `ast_grep` when you are looking for a code shape.",
            &hidden,
        );
        assert!(kept.trim().is_empty(), "{kept:?}");
    }

    #[test]
    fn a_prefix_tool_name_does_not_hide_its_longer_sibling() {
        let hidden: std::collections::BTreeSet<String> = ["bash".to_string()].into_iter().collect();
        assert!(names_tool("Use `bash` here.", &hidden));
        assert!(!names_tool("Use `bash_start` here.", &hidden));
        assert!(!names_tool("This is unabashed prose.", &hidden));
    }
}
