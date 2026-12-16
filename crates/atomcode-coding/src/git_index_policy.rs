//! Product approval for broad staging and the actual index a commit would use.
//! Read-only inspection belongs to capabilities; this row owns no Git state.
use std::borrow::Cow;
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::tools::git_index;
use atomcode_capabilities::tools::git_index::SPLIT;
use atomcode_harness::events::{Authorization, ToolExec, ToolsExecute};
use atomcode_harness::seams::{ApprovalSvc, Decision, ShellSvc, ToolsSvc, NEVER_GRANT};
use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolResult};
use atomcode_plexus::{BeforeWaterfall, Context, Plugin};
use serde_json::Value;

/// Echo the refused invocation back with the reason. A model whose chained
/// `git add … && git commit …` is refused otherwise re-issues a near-identical
/// chain; seeing exactly which invocation was refused, next to the instruction
/// to fix it, converges the retry in one step. The guidance follows the refusal
/// REASON, never the command's text: only a refusal whose reason is the
/// chain-shape marker [`SPLIT`] carries a chain to split. The other refusals
/// here are shape-independent — no shell world, no approval policy, a human
/// denial, the index changing under review — and pointing those at "split it"
/// or "re-issue one command" would send the model after a fix that is not the
/// problem. Within a `SPLIT` refusal the split test is
/// [`git_index::is_chain_command`], which tracks quote state on the raw line so
/// a `;` or `&&` inside a quoted string (one argument, not a chain) is not read
/// as a chain; an unsafe shape (`$`/backtick) yields [`git_index::ChainShape::Unsafe`],
/// which falls back to the neutral single-command hint rather than claiming
/// "no chain" for a form the scan cannot read. The tool name is echoed because
/// the gate also covers PowerShell dialects, where a `bash` tool may not exist.
/// Long commands are capped: a several-KB heredoc echoed into the refusal
/// re-enters the context on every retry.
fn refusal_with_invocation(
    reason: &str,
    tool: &str,
    command: &str,
    scan_dialect: atomcode_capabilities::tools::git_index::ScanDialect,
) -> String {
    const MAX_ECHO: usize = 180;
    let shown = if command.chars().count() > MAX_ECHO {
        let head: String = command.chars().take(MAX_ECHO).collect();
        format!("{head}… [truncated]")
    } else {
        command.to_string()
    };
    // Chain-split guidance only where the refusal is the chain-shape marker.
    // A definite chain gets the split hint; a single command gets the neutral
    // single-command hint. An unsafe shape (`$`/backtick) gets NEITHER claim:
    // the scan could not read it, so telling it "there is no chain to split"
    // would assert the opposite of what the shape may actually be — it gets a
    // shape-independent hint instead.
    //
    // The hints are deliberately NON-absolute and NEVER contradict the SPLIT
    // reason. The raw-line scan cannot see a chain wrapped in a quoted string or
    // `bash -lc "…"` (the separator is one argument to the scan, though the
    // shell would re-parse and run it), and a trailing `2>&1 | tail` is allowed
    // by the SPLIT reason itself — so neither "there is no chain to split" nor
    // "nothing chained before or after" is a claim the scan can honestly make.
    // The split hint also stays general: a `cd repo && git …` chain must NOT be
    // told to "run each git command as its own call", because splitting the `cd`
    // into its own call is ineffective (the directory change is lost) and the
    // SPLIT reason already names the real fix (`git -C <directory>`). Each hint
    // points at the likely fix without asserting a shape fact the scan may have
    // wrong or steering away from the reason's own guidance.
    let guidance = if reason == SPLIT {
        match git_index::is_chain_command_in(command, scan_dialect) {
            git_index::ChainShape::Chain => {
                "run each git command as a separate standalone invocation".to_string()
            }
            git_index::ChainShape::Single => {
                "re-issue it as a single reviewable git command".to_string()
            }
            git_index::ChainShape::Unsafe => {
                "re-issue it as a single reviewable git command without dynamic expansion, or split it into separate calls"
                    .to_string()
            }
        }
    } else {
        String::new()
    };
    let tail = if guidance.is_empty() {
        String::new()
    } else {
        format!(" — {guidance}")
    };
    // The reason is caller-supplied and may lack terminal punctuation (a
    // `Decision::Deny(why)` from an approval policy, or a bare clause), which
    // would run the next sentence into it (`...approval.The refused...`). Append
    // a separator only when the reason does not already end with one.
    let reason = if reason.chars().last().is_some_and(|c| ".!?".contains(c)) {
        Cow::Borrowed(reason)
    } else {
        Cow::Owned(format!("{reason}."))
    };
    format!("Refused: {reason} The refused invocation was `{tool}: {shown}`{tail}.")
}

struct ReviewTool {
    inner: Arc<dyn Tool>,
    name: String,
}
#[async_trait]
impl Tool for ReviewTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn parameters_schema(&self) -> Value {
        self.inner.parameters_schema()
    }
    fn risk(&self, _: &str) -> RiskLevel {
        RiskLevel::Risky
    }
    fn always_grant_scope(&self, _: &str) -> String {
        NEVER_GRANT.into()
    }
    fn allow_all_group(&self, _: &str) -> Option<String> {
        None
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        self.inner.execute(args, ctx).await
    }
}

struct GitIndexGate {
    ctx: Context,
}
#[async_trait]
impl BeforeWaterfall<ToolsExecute> for GitIndexGate {
    async fn before(&self, exec: &mut ToolExec) -> Option<ToolResult> {
        let powershell =
            atomcode_capabilities::tools::powershell::is_powershell_tool(&exec.call.name);
        if !matches!(exec.call.name.as_str(), "bash" | "bash_start") && !powershell {
            return None;
        }
        let Ok(value) = serde_json::from_str::<Value>(&exec.call.arguments) else {
            return None;
        };
        let Some(command) = value.get("command").and_then(Value::as_str) else {
            return None;
        };
        let world = self.ctx.service::<ShellSvc>();
        let dialect = if powershell {
            atomcode_capabilities::world::ShellDialect::PowerShell
        } else {
            world
                .as_ref()
                .map(|shell| shell.dialect())
                .unwrap_or(atomcode_capabilities::world::ShellDialect::Bash)
        };
        // The guidance-side shape scan is dialect-aware: a PowerShell call
        // operator (`& git commit`) is one command, not a chain. The dialect is
        // resolved here (before the refusal closure) so EVERY refusal branch —
        // including the classify/inspect failures that precede any shell work —
        // reads the shape under the same dialect the classifier used.
        let scan_dialect = if dialect == atomcode_capabilities::world::ShellDialect::PowerShell {
            atomcode_capabilities::tools::git_index::ScanDialect::PowerShell
        } else {
            atomcode_capabilities::tools::git_index::ScanDialect::Posix
        };
        // Every refusal below echoes the invocation: the model must see WHICH
        // call was refused without re-deriving it from the reason text.
        let refuse = |reason: &str| {
            Some(ToolResult {
                call_id: exec.call.id.clone(),
                content: refusal_with_invocation(reason, &exec.call.name, command, scan_dialect),
                is_error: true,
                images: vec![],
            })
        };
        let plan = match git_index::classify_in(command, dialect) {
            Ok(None) => return None,
            Ok(Some(plan)) => plan,
            Err(reason) => return refuse(&reason),
        };
        let Some(mut shell) = world else {
            return refuse("Git index inspection is unavailable; no command was executed.");
        };
        if powershell {
            let Some(native) = shell.powershell().await else {
                return refuse("PowerShell is unavailable in this execution world.");
            };
            shell = native;
        }
        let review = match git_index::inspect(&*shell, &plan, &exec.working_dir).await {
            Ok(None) => return None,
            Ok(Some(review)) => review,
            Err(reason) => return refuse(&reason),
        };
        let (Some(policy), Some(tools)) = (
            self.ctx.service::<ApprovalSvc>(),
            self.ctx.service::<ToolsSvc>(),
        ) else {
            return refuse("Git index review requires an approval policy.");
        };
        let Some(tool) = tools.get(&exec.call.name) else {
            return refuse("Shell tool is unavailable.");
        };
        // A previous rule/grant does not approve this particular index. Auto's
        // explicit bypass policy still owns its normal decision.
        let asking: Arc<dyn Tool> = Arc::new(ReviewTool {
            name: format!("{} — {}", tool.name(), review.summary),
            inner: tool,
        });
        if let Decision::Deny(why) = policy.decide(&exec.call, &asking).await {
            return refuse(&why);
        }
        match git_index::inspect(&*shell, &plan, &exec.working_dir).await {
            Ok(Some(current)) if current == review => {}
            _ => return refuse("Git index or staging candidates changed during review. Inspect the changes and retry for fresh approval."),
        }
        exec.authorization = Authorization::ByPerson;
        None
    }
}

pub struct GitIndexPlugin;
#[async_trait]
impl Plugin for GitIndexPlugin {
    fn name(&self) -> &'static str {
        "tool-git-index-review"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools", "shell"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["approval"]
    }
    fn description(&self) -> &'static str {
        "review bulk staging and the current Git index before committing"
    }
    async fn apply(&self, ctx: &Context, _: &Value) -> Result<(), String> {
        let _ = ctx
            .on_before_waterfall::<ToolsExecute>(Arc::new(GitIndexGate { ctx: ctx.clone() }), true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_harness::seams::{ApprovalPolicy, ToolBox};
    use atomcode_kernel::tool::ToolCall;
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    struct Bash(&'static str);
    #[async_trait]
    impl Tool for Bash {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "test shell"
        }
        fn parameters_schema(&self) -> Value {
            serde_json::json!({})
        }
        fn allow_all_group(&self, _: &str) -> Option<String> {
            Some("all-bash".into())
        }
        async fn execute(&self, _: &str, _: &ToolContext) -> ToolResult {
            unreachable!()
        }
    }
    struct Policy {
        seen: Mutex<Vec<String>>,
        change: Option<PathBuf>,
        deny: bool,
    }
    #[async_trait]
    impl ApprovalPolicy for Policy {
        async fn decide(&self, _: &ToolCall, tool: &Arc<dyn Tool>) -> Decision {
            assert_eq!(tool.always_grant_scope("{}"), NEVER_GRANT);
            assert_eq!(tool.allow_all_group("{}"), None);
            self.seen.lock().unwrap().push(tool.name().into());
            if let Some(root) = &self.change {
                std::fs::write(root.join("user.txt"), "edited during approval").unwrap();
                git(root, &["add", "--", "user.txt"]);
            }
            if self.deny {
                Decision::Deny("user denied".into())
            } else {
                Decision::Allow
            }
        }
    }
    fn git(root: &Path, argv: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .args(argv)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    async fn run_in(
        root: &Path,
        command: &str,
        authorization: Authorization,
        policy: Option<Arc<Policy>>,
        dialect: atomcode_capabilities::world::ShellDialect,
        tool_name: &'static str,
    ) -> ToolResult {
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let tools = Arc::new(ToolBox::default());
        tools.register(Arc::new(Bash(tool_name))).unwrap();
        let _ = ctx.provide::<ToolsSvc>(tools).unwrap();
        let _ = ctx
            .provide::<ShellSvc>(Arc::new(NativeWorld(dialect)))
            .unwrap();
        if let Some(policy) = policy {
            let _ = ctx.provide::<ApprovalSvc>(policy).unwrap();
        }
        GitIndexPlugin.apply(&ctx, &Value::Null).await.unwrap();
        let mut exec = ToolExec {
            call: ToolCall {
                id: "call".into(),
                name: tool_name.into(),
                arguments: serde_json::json!({"command":command}).to_string(),
            },
            turn: 1,
            round: 1,
            authorization,
            working_dir: root.into(),
        };
        ctx.waterfall_with_result_wrappers::<ToolsExecute, _>(&mut exec, |_, wraps_result| {
            assert!(
                !wraps_result,
                "Git index approval must finish before the terminal"
            );
            Box::pin(async {
                ToolResult {
                    content: "executed".into(),
                    ..Default::default()
                }
            })
        })
        .await
    }
    struct NativeWorld(atomcode_capabilities::world::ShellDialect);
    #[async_trait]
    impl atomcode_capabilities::world::Shell for NativeWorld {
        fn describe(&self) -> String {
            "native test world without Bash".into()
        }
        fn dialect(&self) -> atomcode_capabilities::world::ShellDialect {
            self.0
        }
        async fn powershell(&self) -> Option<Arc<dyn atomcode_capabilities::world::Shell>> {
            Some(Arc::new(Self(
                atomcode_capabilities::world::ShellDialect::PowerShell,
            )))
        }
        async fn spawn(
            &self,
            _: &str,
            _: &atomcode_capabilities::world::SpawnOptions,
        ) -> Result<
            Arc<dyn atomcode_capabilities::world::Process>,
            atomcode_capabilities::world::SpawnError,
        > {
            panic!("Git inspection must not start a shell")
        }
        async fn spawn_program(
            &self,
            program: &str,
            arguments: &[String],
            options: &atomcode_capabilities::world::SpawnOptions,
        ) -> Result<
            Arc<dyn atomcode_capabilities::world::Process>,
            atomcode_capabilities::world::SpawnError,
        > {
            atomcode_capabilities::world::Shell::spawn_program(
                &atomcode_capabilities::world::LocalShell,
                program,
                arguments,
                options,
            )
            .await
        }
    }
    async fn run(
        root: &Path,
        command: &str,
        authorization: Authorization,
        policy: Option<Arc<Policy>>,
    ) -> ToolResult {
        run_in(
            root,
            command,
            authorization,
            policy,
            atomcode_capabilities::world::ShellDialect::Bash,
            "bash",
        )
        .await
    }
    #[tokio::test]
    async fn cmd_and_powershell_review_index_without_git_bash() {
        use atomcode_capabilities::world::ShellDialect;
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        git(root.path(), &["add", "--", "user.txt"]);
        for (dialect, tool, command) in [
            (ShellDialect::Cmd, "bash", "git commit -m \"fix\""),
            (ShellDialect::Cmd, "bash_start", "git add -A"),
            (ShellDialect::Cmd, "pwsh", "& git commit -m 'fix'"),
            (ShellDialect::Cmd, "pwsh_start", "git add -A"),
        ] {
            let policy = Arc::new(Policy {
                seen: Mutex::new(vec![]),
                change: None,
                deny: false,
            });
            let result = run_in(
                root.path(),
                command,
                Authorization::No,
                Some(policy.clone()),
                dialect,
                tool,
            )
            .await;
            assert_eq!(result.content, "executed", "{tool}: {}", result.content);
            assert!(policy.seen.lock().unwrap()[0].contains("user.txt"));
        }
    }
    #[tokio::test]
    async fn fresh_index_review_cannot_inherit_a_blanket_or_earlier_authorization() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        git(root.path(), &["add", "--", "user.txt"]);
        for auth in [
            Authorization::No,
            Authorization::Presumed,
            Authorization::ByPerson,
        ] {
            let policy = Arc::new(Policy {
                seen: Mutex::new(vec![]),
                change: None,
                deny: true,
            });
            let result = run(root.path(), "git commit -m fix", auth, Some(policy.clone())).await;
            assert!(result.is_error);
            assert!(policy.seen.lock().unwrap()[0].contains("user.txt"));
        }
        let policy = Arc::new(Policy {
            seen: Mutex::new(vec![]),
            change: Some(root.path().into()),
            deny: false,
        });
        let result = run(
            root.path(),
            "git commit -m fix",
            Authorization::No,
            Some(policy),
        )
        .await;
        assert!(result.is_error && result.content.contains("changed during review"));
        let result = run(root.path(), "git commit -m fix", Authorization::No, None).await;
        assert!(result.is_error && result.content.contains("approval policy"));
    }
    #[tokio::test]
    async fn explicit_stage_passes_and_an_unchanged_review_may_execute() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        let policy = Arc::new(Policy {
            seen: Mutex::new(vec![]),
            change: None,
            deny: false,
        });
        let result = run(
            root.path(),
            "git add -- user.txt",
            Authorization::No,
            Some(policy.clone()),
        )
        .await;
        assert_eq!(result.content, "executed");
        assert!(policy.seen.lock().unwrap().is_empty());
        let result = run(
            root.path(),
            "git add -A",
            Authorization::No,
            Some(policy.clone()),
        )
        .await;
        assert_eq!(result.content, "executed");
        assert!(policy.seen.lock().unwrap()[0].contains("user.txt"));
        git(root.path(), &["add", "--", "user.txt"]);
        let result = run(
            root.path(),
            "git commit -m fix",
            Authorization::No,
            Some(policy),
        )
        .await;
        assert_eq!(result.content, "executed");
    }
    #[tokio::test]
    async fn a_refusal_echoes_the_refused_invocation() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        // `--patch` cannot be reviewed, so the gate refuses before any shell runs.
        let command = "git add --patch user.txt";
        let result = run(root.path(), command, Authorization::No, None).await;
        assert!(result.is_error);
        assert!(
            result.content.contains(command),
            "refusal must echo the invocation so the retry converges: {}",
            result.content
        );
        assert!(
            result.content.contains("single reviewable git command"),
            "actual: {}",
            result.content
        );
        // A chained command keeps the split guidance: its chain is the fix.
        let chained = "git add user.txt && git commit -m fix";
        let result = run(root.path(), chained, Authorization::No, None).await;
        assert!(result.is_error);
        assert!(
            result.content.contains(chained),
            "refusal must echo the invocation: {}",
            result.content
        );
        assert!(result.content.contains("separate standalone invocation"));
        // The split hint is deliberately non-absolute: the raw-line scan cannot
        // vouch that nothing else is chained (a trailing `2>&1 | tail` is allowed
        // by the SPLIT reason itself), so it must not claim it.
        assert!(
            !result.content.contains("nothing chained before or after"),
            "the split hint must stay non-absolute: {}",
            result.content
        );
        // A `cd repo && git …` chain must NOT be told to "run each git command as
        // its own call" — splitting the `cd` into a separate call is ineffective
        // (the directory change is lost) and the SPLIT reason already names the
        // real fix (`git -C <directory>`). The hint stays general and never
        // contradicts the reason's own guidance.
        let cd_chain = "cd repo && git commit -m fix";
        let result = run(root.path(), cd_chain, Authorization::No, None).await;
        assert!(result.is_error);
        assert!(
            !result.content.contains("its own"),
            "the split hint must not name a per-call tool for a cd chain: {}",
            result.content
        );
        assert!(
            result.content.contains("separate standalone invocation"),
            "the cd chain still gets the general split hint: {}",
            result.content
        );
        // The guidance is keyed on the refusal REASON, not the command text:
        // only the chain-shape `SPLIT` refusal carries a split/re-issue hint.
        // A separator inside a quoted string is one argument, so the chain test
        // tracks quote state before matching — `git add "a;b"` is NOT a chain.
        // Pin the contract directly across the three shape verdicts.
        assert!(!git_index::is_chain_command("git add \"a;b\"").is_chain());
        assert!(git_index::is_chain_command("git add a && git commit").is_chain());
        assert!(!git_index::is_chain_command("git add --patch \"a b\"").is_chain());
        // A trailing newline is not a chain; a newline between two invocations
        // is. A `$`/backtick inside quotes is Unsafe, never "no chain".
        assert!(!git_index::is_chain_command("git add a\n").is_chain());
        assert!(git_index::is_chain_command("git add a\ngit commit").is_chain());
        assert!(matches!(
            git_index::is_chain_command("git add \"$F\""),
            git_index::ChainShape::Unsafe
        ));
        // A redirect `&>` is not a separator; a bare `&` (background) joins work.
        assert!(!git_index::is_chain_command("git add a 2>&1").is_chain());
        assert!(git_index::is_chain_command("git add a & git commit").is_chain());
        // A multi-line quoted string: the closing quote does not reopen, and a
        // real `&&` after it is still a chain.
        assert!(git_index::is_chain_command("git add \"multi\nline\" && git commit").is_chain());
        // A leading comment line does not make a single command a chain.
        assert!(!git_index::is_chain_command("# comment\ngit add a").is_chain());
        // A `#` mid-word is a literal character, not a comment: the rest of the
        // word still scans, so a real chain after it is not missed.
        assert!(git_index::is_chain_command("git add a#b && git commit").is_chain());
        // Inside a double quote, `\"` is a literal quote, not a close: the string
        // stays open and a `&&` after it is still seen as a chain.
        assert!(git_index::is_chain_command("git add \"a\\\"b\" && git commit").is_chain());
        assert!(!git_index::is_chain_command("git add \"a\\\"b\"").is_chain());
        // A quoted-separator single command still gets the single-command line,
        // never the split guidance.
        let quoted_sep = "git add --patch \"a;b\"";
        let result = run(root.path(), quoted_sep, Authorization::No, None).await;
        assert!(result.is_error);
        assert!(
            !result.content.contains("nothing chained before or after"),
            "a quoted separator is not a chain: {}",
            result.content
        );
        assert!(
            result.content.contains("single reviewable git command"),
            "actual: {}",
            result.content
        );
        // The Unsafe shape's guidance is asserted end to end: a `$` expansion is
        // refused with the shape-INDEPENDENT hint (it makes no "no chain to split"
        // or "split it" claim the scan cannot vouch for). The Bash fixture's
        // execute is `unreachable!()`, so a refused command never runs — the
        // assertion is on the refusal text alone.
        let unsafe_cmd = "git add \"$F\"";
        let result = run(root.path(), unsafe_cmd, Authorization::No, None).await;
        assert!(result.is_error);
        assert!(
            result.content.contains("without dynamic expansion"),
            "the Unsafe shape must get the shape-independent hint: {}",
            result.content
        );
        assert!(
            !result.content.contains("there is no chain to split"),
            "an unreadable shape must not claim no chain: {}",
            result.content
        );
        // The shape guidance is keyed ONLY on the chain-shape SPLIT reason: the
        // environment / approval / index-change refusals carry shape-INDEPENDENT
        // reasons and must never append a split or re-issue hint (pointing those
        // at "split it" sends the model after a fix that is not the problem).
        // Pin the absence across the two reachable non-SPLIT refusals — the
        // missing approval policy and the index changing under review.
        let no_policy = run(root.path(), "git add -A", Authorization::No, None).await;
        assert!(no_policy.is_error);
        assert!(
            !no_policy.content.contains("standalone invocation")
                && !no_policy.content.contains("single reviewable git command"),
            "a non-SPLIT refusal must carry no shape guidance: {}",
            no_policy.content
        );
        let change_policy = Arc::new(Policy {
            seen: Mutex::new(vec![]),
            change: Some(root.path().into()),
            deny: false,
        });
        let drifted = run(root.path(), "git commit -m fix", Authorization::No, Some(change_policy)).await;
        assert!(drifted.is_error);
        assert!(
            !drifted.content.contains("standalone invocation")
                && !drifted.content.contains("single reviewable git command"),
            "an index-change refusal must carry no shape guidance: {}",
            drifted.content
        );
        // The guidance-side shape scan is dialect-aware: a PowerShell call
        // operator (`& git commit`) is ONE command, not a chain — reading it as
        // a separator would send the model after "split it" for a command with
        // nothing to split. The POSIX scan still reads a bare `&` as a chain.
        assert!(!git_index::is_chain_command_in("& git commit -m fix", git_index::ScanDialect::PowerShell).is_chain());
        assert!(git_index::is_chain_command_in("& git commit -m fix", git_index::ScanDialect::Posix).is_chain());
        // A `&&` after a PowerShell call operator is still a chain in both
        // dialects (the operator only absorbs a SINGLE leading `&`).
        assert!(git_index::is_chain_command_in("& git add a && git commit", git_index::ScanDialect::PowerShell).is_chain());
        // A several-KB command echo is capped, or every retry re-pays it.
        let long = format!("git add --patch {}", "x".repeat(400));
        let result = run(root.path(), &long, Authorization::No, None).await;
        assert!(result.is_error);
        assert!(result.content.contains("[truncated]"));
        assert!(!result.content.contains(&long));
    }
}
