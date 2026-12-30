//! 这个产品自己的安全闸行。
//!
//! 三行,各守一条边界:凭据不能经 shell 捞出去、写不能落到工作区外、破坏性 bash
//! 不能打到工作区外。它们原来住在 `atomcode-harness` 的 `plugins/policy.rs` 里,
//! 而挂它们的只有这里(`on_harness.rs`)—— harness 自己的 bundle 一个都没挂。
//!
//! 搬过来是因为方向:**判断"什么算越界"是产品的事**。机制层提供的是通用件 ——
//! `Waterfall<ToolsExecute>` 这条瀑布、`ApprovalSvc` 这道缝、`AsRisky` 这个"当成
//! 危险的来问"的壳 —— 而"凭据长什么样""工作区边界在哪"是这个产品的答案。
//!
//! 闸的实现本身在 `atomcode-capabilities::tools` 下(`credential_bash_gate` 838 行、
//! `write_approval` 823 行、`bash_workspace_gate` 1746 行);这里只是把它们接到
//! 瀑布上的三个行。

use std::sync::Arc;

use async_trait::async_trait;
use atomcode_harness::events::{Authorization, ToolExec, ToolsExecute};
use atomcode_harness::plugins::policy::AsRisky;
use atomcode_harness::seams::{ApprovalSvc, Decision, ToolsSvc};
use atomcode_kernel::tool::{Tool, ToolResult};
use atomcode_plexus::{BeforeWaterfall, Context, Plugin};
use serde::Deserialize;
use serde_json::Value;

// ---- credentials in the generic shell ------------------------------------
//
// The third gate to move, and the first that has to ASK. Everything about the
// asking is delegated: the row decides only WHETHER this call touches
// credentials (`credential_shell_verdict`, shared with the kernel shell), then
// hands the question to the `approval` seam, which owns the prompt, the wording
// and the `{tool}::{scope}` grant memory.
//
// That is the structural difference from coding, where each gate carried its own
// `PermissionStore`: here one store answers for every gate, so "allow always"
// means the same thing no matter which gate asked.

struct CredentialShell {
    ctx: Context,
    policy: atomcode_capabilities::tools::CredentialShellPolicy,
    /// What counts as sensitive — the tree's credential stores included.
    sensitive: atomcode_capabilities::tools::SensitivePaths,
}

#[async_trait]
impl BeforeWaterfall<ToolsExecute> for CredentialShell {
    async fn before(&self, exec: &mut ToolExec) -> Option<ToolResult> {
        use atomcode_capabilities::tools::credential_bash_gate::{
            credential_shell_verdict, grant_scope, CredentialShellVerdict,
            CREDENTIAL_BASH_DENIAL_REASON,
        };
        // A boundary, and the sharpest one: the person set `credential_shell`
        // precisely to be stopped here, so a presumed authorization — an allow
        // rule, a hook, a gate calling the call benign — does not pass.
        if exec.authorization.by_person() {
            return None;
        }
        let policy = self.ctx.service::<ApprovalSvc>();
        // No `approval` row mounted is this shell's "nobody to ask": the same
        // condition the kernel gate reads off a missing `PermissionStore`.
        let verdict = credential_shell_verdict(
            &self.sensitive,
            self.policy,
            &exec.call.name,
            &exec.call.arguments,
            policy.is_some(),
        );
        let refuse = |reason: &str| {
            Some(ToolResult {
                call_id: exec.call.id.clone(),
                content: format!("Refused: {reason}"),
                is_error: true,
                images: vec![],
            })
        };
        match verdict {
            CredentialShellVerdict::NotOurs => return None,
            // `strict`: refused, and the turn ends here — another spelling of
            // the same command would be just as unsafe to try. The person gets
            // the recovery choice as a logged fact; the loop's stopping
            // question (below) reads it and ends the turn after this round.
            CredentialShellVerdict::DenyTurn => {
                let scoped = atomcode_harness::agent::scoped(&self.ctx);
                if let Some(log) = scoped.service::<atomcode_harness::seams::SessionSvc>() {
                    atomcode_harness::session::commit(
                        &scoped,
                        &log,
                        atomcode_harness::session::SessionEvent::PolicyIntervention {
                            turn: log.current_turn(),
                            intervention:
                                atomcode_kernel::event::PolicyIntervention::credential_shell_blocked(
                                ),
                        },
                    );
                }
                return refuse(CREDENTIAL_BASH_DENIAL_REASON);
            }
            CredentialShellVerdict::Deny => {
                return refuse(
                    if atomcode_capabilities::tools::powershell::is_powershell_tool(&exec.call.name)
                        && self.policy
                            == atomcode_capabilities::tools::CredentialShellPolicy::Strict
                    {
                        atomcode_capabilities::tools::powershell::STRICT_POLICY_REASON
                    } else {
                        CREDENTIAL_BASH_DENIAL_REASON
                    },
                )
            }
            CredentialShellVerdict::Ask => {}
        }
        let (Some(policy), Some(toolbox)) = (policy, self.ctx.service::<ToolsSvc>()) else {
            return refuse(CREDENTIAL_BASH_DENIAL_REASON);
        };
        let Some(tool) = toolbox.get(&exec.call.name) else {
            return None;
        };
        let asking: Arc<dyn Tool> = Arc::new(AsRisky {
            name: format!("{} (credential access)", tool.name()),
            inner: tool,
            // Keyed on the SAME normalized scope the kernel gate grants against,
            // so one "allow always" covers the same set of commands either way.
            scope: Some(grant_scope(&exec.call.arguments)),
            grantable: true,
        });
        match policy.decide(&exec.call, &asking).await {
            Decision::Allow => {
                exec.authorization = Authorization::ByPerson;
                None
            }
            Decision::Deny(why) => refuse(&format!("{CREDENTIAL_BASH_DENIAL_REASON} ({why})")),
        }
    }
}

/// Ends the turn after a round that committed a policy intervention.
struct StopOnIntervention {
    ctx: Context,
}

#[async_trait]
impl atomcode_plexus::Listener<atomcode_harness::events::TurnStopping> for StopOnIntervention {
    async fn call(
        &self,
        progress: &atomcode_harness::events::TurnProgress,
    ) -> Option<atomcode_harness::seams::StopReason> {
        let log = atomcode_harness::agent::scoped(&self.ctx)
            .service::<atomcode_harness::seams::SessionSvc>()?;
        log.events()
            .iter()
            .rev()
            .take_while(|logged| {
                !matches!(logged.event, atomcode_harness::session::SessionEvent::TurnStart { .. })
            })
            .any(|logged| {
                matches!(
                    &logged.event,
                    atomcode_harness::session::SessionEvent::PolicyIntervention { turn, .. } if *turn == progress.turn
                )
            })
            .then_some(atomcode_harness::seams::StopReason::PolicyDenied)
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CredentialShellRow {
    /// `off` | `prompt` | `strict`. Defaults to the L1 default (`prompt`).
    policy: Option<String>,
}

pub struct CredentialShellPlugin;

#[async_trait]
impl Plugin for CredentialShellPlugin {
    fn name(&self) -> &'static str {
        "tool-credential-shell"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["approval"]
    }
    fn description(&self) -> &'static str {
        "a shell command that would expose credentials is asked about, or refused"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        use atomcode_capabilities::tools::CredentialShellPolicy;
        let row: CredentialShellRow = if config.is_null() {
            CredentialShellRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let policy = match row.policy.as_deref() {
            None | Some("prompt") => CredentialShellPolicy::Prompt,
            Some("off") => CredentialShellPolicy::Off,
            Some("strict") => CredentialShellPolicy::Strict,
            Some(other) => {
                return Err(format!(
                    "`tool-credential-shell` policy must be off / prompt / strict, not `{other}`"
                ))
            }
        };
        let _ = ctx.on_before_waterfall::<ToolsExecute>(
            Arc::new(CredentialShell {
                ctx: ctx.clone(),
                policy,
                sensitive: atomcode_capabilities::tools::SensitivePaths::of(
                    &*atomcode_harness::product_dirs(ctx)?,
                ),
            }),
            true,
        );
        // A turn whose round committed a policy intervention ends with that round.
        let _ =
            ctx.on_serial::<atomcode_harness::events::TurnStopping>(Arc::new(StopOnIntervention {
                ctx: ctx.clone(),
            }));
        Ok(())
    }
}

// ---- writes outside the workspace ---------------------------------------
//
// The fourth gate, and the first that needs "ask, but never remember": writing
// to a key or a `.env` is asked about EVERY time. That reaches the approval
// policy as an empty grant scope, which drops the "always allow" option rather
// than offering a button that would not hold.

struct WriteApproval {
    ctx: Context,
    working_dir: std::path::PathBuf,
    accept_edits: bool,
    /// What counts as sensitive — the tree's credential stores included.
    sensitive: atomcode_capabilities::tools::SensitivePaths,
}

#[async_trait]
impl BeforeWaterfall<ToolsExecute> for WriteApproval {
    async fn before(&self, exec: &mut ToolExec) -> Option<ToolResult> {
        use atomcode_capabilities::tools::write_approval::{write_verdict, WriteVerdict};
        // This row guards a boundary AND a convenience, so the short-circuit
        // cannot come before the verdict that tells them apart. A sensitive
        // target is `Ask { grantable: false }` — not even "always allow" may
        // grant it, so a presumed authorization certainly may not. Everything
        // else is an ordinary prompt an allow rule is entitled to skip.
        if exec.authorization.by_person() {
            return None;
        }
        // The row's own setting, or the person's live switch when a host
        // provides one: either is a yes.
        let accept_edits = self.accept_edits
            || self
                .ctx
                .service::<atomcode_harness::seams::ModesSvc>()
                .is_some_and(|modes| {
                    modes
                        .accept_edits
                        .load(std::sync::atomic::Ordering::Relaxed)
                });
        let verdict = write_verdict(
            &self.sensitive,
            &exec.call.name,
            &exec.call.arguments,
            Some(self.working_dir.as_path()),
            accept_edits,
        )
        .await;
        let (grantable, scope) = match verdict {
            WriteVerdict::NotOurs => return None,
            // The call is broken, not risky: tell the model instead of the person.
            WriteVerdict::Invalid(why) => {
                return Some(ToolResult {
                    call_id: exec.call.id.clone(),
                    content: why,
                    is_error: true,
                    images: vec![],
                })
            }
            // The gate's own judgement — in-workspace, or accept-edits — not
            // anyone's answer. Say so downstream so no later gate asks.
            WriteVerdict::Allow(_) => {
                exec.authorization = Authorization::Presumed;
                return None;
            }
            WriteVerdict::Ask { grantable, scope } => (grantable, scope),
        };
        // Grantable means an ordinary prompt, which is the convenience half: a
        // presumed authorization is allowed to skip it. Ungrantable means the
        // sensitive half, and falls through to ask however it was marked.
        if grantable && exec.authorization.settled() {
            return None;
        }
        let (Some(policy), Some(toolbox)) = (
            self.ctx.service::<ApprovalSvc>(),
            self.ctx.service::<ToolsSvc>(),
        ) else {
            return None;
        };
        let Some(tool) = toolbox.get(&exec.call.name) else {
            return None;
        };
        let asking: Arc<dyn Tool> = Arc::new(AsRisky {
            name: if grantable {
                format!("{} (outside the workspace)", tool.name())
            } else {
                format!("{} (sensitive target)", tool.name())
            },
            inner: tool,
            scope: Some(scope),
            grantable,
        });
        match policy.decide(&exec.call, &asking).await {
            Decision::Allow => {
                // The person said yes: say so downstream, or the ordinary
                // approval behind this row asks the same question again.
                exec.authorization = Authorization::ByPerson;
                None
            }
            Decision::Deny(why) => Some(ToolResult {
                call_id: exec.call.id.clone(),
                content: format!("Refused: {why}"),
                is_error: true,
                images: vec![],
            }),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WriteApprovalRow {
    working_dir: Option<String>,
    /// Auto-approve non-sensitive edits, from mount. A host that lets the person
    /// toggle this mid-session provides the `modes` service, which is read live.
    accept_edits: bool,
    restrict_undecided: bool,
}

/// A person's Auto selection belongs to one runtime session and one resolved
/// project. It only lifts the extra per-call review. It is never a saved choice
/// or permission to load code from the project.
#[derive(Clone, Default)]
pub(crate) struct AutoProject(Arc<std::sync::RwLock<Option<ProjectChoice>>>);

type ProjectChoice = (
    std::path::PathBuf,
    Option<atomcode_capabilities::project_trust::directory::Decision>,
);

impl AutoProject {
    pub(crate) fn is_set(&self) -> bool {
        self.0.read().expect("auto project poisoned").is_some()
    }

    pub(crate) fn select(
        &self,
        project: Option<atomcode_capabilities::project_trust::directory::Project>,
    ) -> bool {
        use atomcode_capabilities::project_trust::directory::Decision;
        let next = project
            .filter(|p| p.decision != Some(Decision::Trusted) && !p.needs_no_choice())
            .map(|p| (p.root, p.decision));
        let mut current = self.0.write().expect("auto project poisoned");
        if *current == next {
            return false;
        }
        *current = next;
        true
    }

    pub(crate) fn covers(
        &self,
        project: &atomcode_capabilities::project_trust::directory::Project,
    ) -> bool {
        self.0.read().is_ok_and(|current| {
            current
                .as_ref()
                .is_some_and(|(root, choice)| *root == project.root && *choice == project.decision)
        })
    }
}

struct DirectoryReview {
    auto_project: AutoProject,
    dirs: Arc<atomcode_capabilities::ProductDirs>,
    restrict_undecided: bool,
}

/// What a restricted project asks about every time: tools that change files or
/// start a program. The debugger starts what it is pointed at, opening a script
/// may run it, and an outside agent allowed to write does both on its own.
fn changes_or_runs(tool: &dyn Tool) -> bool {
    use atomcode_capabilities::tools;
    let name = tool.name();
    tools::write_approval::is_write_tool(name)
        || tools::is_command_shell_tool(name)
        || matches!(name, "debug" | "open_file")
        || (name.starts_with("subagent_") && !tool.read_only_hint())
}

impl atomcode_harness::seams::CallReview for DirectoryReview {
    fn reason(&self, cwd: &std::path::Path, tool: &dyn Tool) -> Option<String> {
        use atomcode_capabilities::project_trust::directory;
        use atomcode_config::i18n::{t, Msg};
        if !changes_or_runs(tool) {
            return None;
        }
        // Resolve at execution, including queued calls, /cd and revocations.
        match directory::lookup(&self.dirs, cwd) {
            Ok(None) => None,
            // A driver that cannot offer the choice keeps its existing policy
            // until a person makes one. Recorded restrictions apply to all.
            Ok(Some(project)) if project.decision.is_none() && !self.restrict_undecided => None,
            // It was not a project when it was opened: this session made it one.
            Ok(Some(project)) if project.needs_no_choice() => None,
            Ok(Some(project)) if project.decision == Some(directory::Decision::Trusted) => None,
            Ok(Some(project)) if self.auto_project.covers(&project) => None,
            _ => Some(t(Msg::DirectoryReviewRequired).into_owned()),
        }
    }
}

pub struct WriteApprovalPlugin(pub(crate) AutoProject);

#[async_trait]
impl Plugin for WriteApprovalPlugin {
    fn provides(&self) -> &'static [&'static str] {
        &["call-review"]
    }
    fn name(&self) -> &'static str {
        "tool-write-approval"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["approval", "modes"]
    }
    fn description(&self) -> &'static str {
        "a write outside the workspace is asked about; a sensitive one, every time"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: WriteApprovalRow = if config.is_null() {
            WriteApprovalRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let working_dir = std::path::PathBuf::from(row.working_dir.as_deref().unwrap_or("."));
        let dirs = atomcode_harness::product_dirs(ctx)?;
        if row.restrict_undecided {
            atomcode_capabilities::project_trust::directory::opened(&dirs, &working_dir);
        }
        let _ = ctx
            .provide::<atomcode_harness::seams::CallReviewSvc>(Arc::new(DirectoryReview {
                dirs,
                restrict_undecided: row.restrict_undecided,
                auto_project: self.0.clone(),
            }))
            .map_err(|e| e.to_string())?;
        let _ = ctx.on_before_waterfall::<ToolsExecute>(
            Arc::new(WriteApproval {
                ctx: ctx.clone(),
                working_dir,
                accept_edits: row.accept_edits,
                sensitive: atomcode_capabilities::tools::SensitivePaths::of(
                    &*atomcode_harness::product_dirs(ctx)?,
                ),
            }),
            true,
        );
        Ok(())
    }
}

// ---- destructive bash outside the workspace ------------------------------
//
// The fifth and last of coding's approval gates.
//
// Unlike the others this one does NOT share its whole shell with the kernel
// gate. The DETECTION is shared (`bash_workspace_verdict` calls the same
// `scan_destructive_bash`, `mv_moves` and workspace classification); what
// differs is the bookkeeping. The kernel gate grants per out-of-workspace
// DIRECTORY and auto-allows only when every one of them is already granted;
// the harness store holds one scope per decision, so the verdict joins those
// directories into a single scope.
//
// That is narrower — a later command touching only one of those directories
// asks again — and narrower is the safe direction. It also makes the "ride
// along" hazard the kernel gate guards against by hand
// (`rm /granted/x && mv ws_file /tmp/stolen`) impossible by construction.

struct BashWorkspace {
    ctx: Context,
    working_dir: std::path::PathBuf,
    /// What counts as sensitive — the tree's credential stores included.
    sensitive: atomcode_capabilities::tools::SensitivePaths,
}

#[async_trait]
impl BeforeWaterfall<ToolsExecute> for BashWorkspace {
    async fn before(&self, exec: &mut ToolExec) -> Option<ToolResult> {
        use atomcode_capabilities::tools::bash_workspace_gate::{
            bash_workspace_verdict, changes_a_secret, BashWorkspaceVerdict,
        };
        // Both a boundary and a convenience, like `WriteApproval`. Leaving the
        // workspace is worth a prompt that any settled answer ends. Deleting or
        // overwriting a key or a `.env` is a boundary, which `Bash(rm *)` does
        // not lift, and nobody but this row looks at it.
        if exec.authorization.by_person()
            || (exec.authorization.settled()
                && !changes_a_secret(
                    &self.sensitive,
                    &exec.call.name,
                    &exec.call.arguments,
                    &self.working_dir,
                ))
        {
            return None;
        }
        let (Some(policy), Some(toolbox)) = (
            self.ctx.service::<ApprovalSvc>(),
            self.ctx.service::<ToolsSvc>(),
        ) else {
            return None;
        };
        let Some(tool) = toolbox.get(&exec.call.name) else {
            return None;
        };
        let verdict = bash_workspace_verdict(
            &self.sensitive,
            &exec.call.name,
            &exec.call.arguments,
            Some(self.working_dir.as_path()),
            &tool.always_grant_scope(&exec.call.arguments),
        )
        .await;
        let (grantable, scope, reach) = match verdict {
            // In-workspace is a DEFER, not an allow: a recursive `rm` is still risky
            // and must reach the ordinary approval behind us.
            BashWorkspaceVerdict::Defer => return None,
            BashWorkspaceVerdict::Ask {
                grantable,
                scope,
                reach,
            } => (grantable, scope, reach),
        };
        let asking: Arc<dyn Tool> = Arc::new(AsRisky {
            name: format!("{} ({})", tool.name(), reach.title(grantable)),
            inner: tool,
            scope: Some(scope),
            grantable,
        });
        match policy.decide(&exec.call, &asking).await {
            Decision::Allow => {
                exec.authorization = Authorization::ByPerson;
                None
            }
            Decision::Deny(why) => Some(ToolResult {
                call_id: exec.call.id.clone(),
                content: format!("Refused: a destructive command was not approved ({why})"),
                is_error: true,
                images: vec![],
            }),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BashWorkspaceRow {
    working_dir: Option<String>,
}

pub struct BashWorkspacePlugin;

#[async_trait]
impl Plugin for BashWorkspacePlugin {
    fn name(&self) -> &'static str {
        "tool-bash-workspace"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["product-dirs", "tools"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["approval"]
    }
    fn description(&self) -> &'static str {
        "a destructive shell command reaching outside the workspace is asked about"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: BashWorkspaceRow = if config.is_null() {
            BashWorkspaceRow::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let working_dir = std::path::PathBuf::from(row.working_dir.as_deref().unwrap_or("."));
        let _ = ctx.on_before_waterfall::<ToolsExecute>(
            Arc::new(BashWorkspace {
                ctx: ctx.clone(),
                working_dir,
                sensitive: atomcode_capabilities::tools::SensitivePaths::of(
                    &*atomcode_harness::product_dirs(ctx)?,
                ),
            }),
            true,
        );
        Ok(())
    }
}

#[cfg(test)]
mod directory_tests {
    use super::DirectoryReview;
    use atomcode_capabilities::project_trust::directory::{self, Decision};
    use atomcode_capabilities::ProductDirs;
    use atomcode_harness::seams::CallReview;
    use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
    use std::sync::Arc;

    struct Named(&'static str, bool);

    #[async_trait::async_trait]
    impl Tool for Named {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            ""
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn read_only_hint(&self) -> bool {
            self.1
        }
        async fn execute(&self, _: &str, _: &ToolContext) -> ToolResult {
            unreachable!("only the policy is asked")
        }
    }

    #[test]
    fn directory_review_follows_the_executing_path_and_live_revocation() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(project.join(".git")).unwrap();
        let dirs = Arc::new(ProductDirs::new(project.join("home"), ".test"));
        let auto_project = super::AutoProject::default();
        let policy = |restrict_undecided| DirectoryReview {
            auto_project: auto_project.clone(),
            dirs: dirs.clone(),
            restrict_undecided,
        };
        let asks = |name, read_only, restrict_undecided| {
            policy(restrict_undecided)
                .reason(&project, &Named(name, read_only))
                .is_some()
        };
        let open = [
            ("read_file", true),
            ("bash_poll", true),
            ("subagent_reader", true),
        ];
        let guarded = [
            "bash",
            "bash_start",
            "pwsh",
            "pwsh_start",
            "apply_patch",
            "edit_file",
            "write_file",
            "search_replace",
            "parallel_edit_files",
            "debug",
            "open_file",
            "subagent_writer",
        ];
        for name in guarded {
            assert!(asks(name, false, true), "{name}: no choice yet");
            assert!(!asks(name, false, false), "{name}: nobody could choose");
        }
        directory::set(&dirs, &project, &project, Decision::Trusted).unwrap();
        for name in guarded {
            assert!(!asks(name, false, true), "{name}: trusted");
        }
        directory::set(&dirs, &project, &project, Decision::Restricted).unwrap();
        for name in guarded {
            assert!(asks(name, false, false), "{name}: restricted");
        }
        auto_project.select(directory::lookup(&dirs, &project).unwrap());
        for name in guarded {
            assert!(!asks(name, false, true), "{name}: selected Auto here");
        }
        let nested = project.join("child");
        std::fs::create_dir_all(nested.join(".git")).unwrap();
        for other in [nested, project.join("missing")] {
            assert!(policy(true).reason(&other, &Named("bash", false)).is_some());
        }
        auto_project.select(None);
        assert!(asks("bash", false, true));
        for (name, read_only) in open {
            assert!(!asks(name, read_only, true), "{name}");
        }
    }
}
