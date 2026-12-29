//! What the model is told about what the person did.
//!
//! A person changes the session from outside the conversation — `/model`,
//! `/plan`, `/mcp`, `/undo` — and the model sees the result without the cause:
//! the identity line names a new model, a tool is gone, the history is shorter
//! while the files are not. Each sentence here says the cause once, as a
//! `<system-reminder>` note committed where it happened (`Agent::note`), so it is
//! in the log and a resumed session still says it.
//!
//! Not every command is told. The rule, per runtime control:
//!
//! - **Told** — it changes what the model is or may do, and nothing the model
//!   already sees says the person did it.
//! - **Already a fact** — the log already carries it in a form the model reads:
//!   a compaction summary, a partial reply, a new session with its own prompt.
//! - **Nothing** — a read, or something about the screen.
//!
//! Every [`CodingRuntimeControl`] is sorted into one of the three by
//! [`tests::heard`], which matches them without a wildcard: a new control does
//! not compile until someone has decided what the model hears of it.
//!
//! What is never told: credentials, and anything whose only audience is the
//! screen. A sign-in that ends on another model is told as the model switch it
//! is, not as the sign-in.

use crate::parts::McpAction;
use crate::runtime::RuntimeMode;
use crate::CodingAgentConfig;
use atomcode_config::i18n::{t, Msg};

fn reminder(body: &str) -> String {
    format!("<system-reminder>{body}</system-reminder>")
}

/// What changed between two configurations the conversation ran on — the
/// model, the reasoning effort, thinking — or `None` when none of those did.
pub(crate) fn reconfigured(
    from: &CodingAgentConfig,
    to: &CodingAgentConfig,
    used_tokens: Option<u64>,
) -> Option<String> {
    let mut said = Vec::new();
    if from.provider_name != to.provider_name || from.model != to.model {
        // The window is the NEW model's. Usage is the previous model's last
        // reported prompt count, so it is only an estimate across tokenizers.
        // Say it now, while the cause is on screen. The trigger mirrors the
        // product's own compaction point — `compact_threshold` (default 0.7,
        // config.rs) of the compaction window, capped by `compact_token_limit`,
        // as loop_policy measures it.
        let next_window = u64::from(to.context_window);
        let compaction_window = to.compaction_window();
        let compact_threshold = to.compact_threshold;
        let compact_token_limit = to.compact_token_limit;
        let name = |config: &CodingAgentConfig| {
            if from.provider_name == to.provider_name {
                format!("`{}`", config.model)
            } else {
                format!("`{}` (provider {})", config.model, config.provider_name)
            }
        };
        let (from, to) = (name(from), name(to));
        said.push(format!(
            "The model for this conversation was switched from {from} to {to}. The replies \
             above this point were written by {from}; from here on you are {to}."
        ));
        if next_window > 0 {
            if let Some(used) = used_tokens {
                let mut trigger = (compaction_window as f32 * compact_threshold) as u64;
                if let Some(limit) = compact_token_limit {
                    trigger = trigger.min(u64::from(limit));
                }
                if used >= next_window {
                    said.push(format!(
                        "The previous model last reported about {used} input tokens. This is at \
                         or above the new model's {next_window}-token context window, but it is \
                         only an estimate because tokenization and provider accounting may differ. \
                         The host may compact the conversation before the next request; if that \
                         is unavailable or fails, the provider may reject the request."
                    ));
                } else if used > 0 && used >= trigger {
                    said.push(format!(
                        "The previous model last reported about {used} input tokens, at or above the \
                         new model's configured compaction trigger ({trigger} of a \
                         {next_window}-token window). This is only an estimate because \
                         tokenization and provider accounting may differ; the host may compact \
                         the conversation before the next request."
                    ));
                }
            }
        }
    }
    let effort = from.chat_options.reasoning_effort;
    let next_effort = to.chat_options.reasoning_effort;
    if effort != next_effort && to.supports_reasoning_effort {
        let level = |e: Option<atomcode_kernel::provider::ReasoningEffort>| {
            e.map_or("the default", |e| e.as_str())
        };
        said.push(format!(
            "The reasoning effort was changed from {} to {}.",
            level(effort),
            level(next_effort)
        ));
    }
    if from.thinking_enabled != to.thinking_enabled {
        said.push(
            match to.thinking_enabled {
                Some(true) => "Extended thinking was turned on.",
                Some(false) => "Extended thinking was turned off.",
                None => "Extended thinking was set back to the model's default.",
            }
            .to_string(),
        );
    }
    (!said.is_empty()).then(|| reminder(&said.join(" ")))
}

/// A user-facing warning for a model switch whose previous prompt usage is at
/// or beyond the new model's configured automatic-compaction trigger.
///
/// This deliberately describes risk rather than predicting rejection: usage is
/// reported by the old provider, and automatic compaction gets a chance to run
/// before the next request.
pub(crate) fn context_window_warning(
    from: &CodingAgentConfig,
    to: &CodingAgentConfig,
    used_tokens: Option<u64>,
) -> Option<String> {
    if (from.provider_name == to.provider_name && from.model == to.model) || to.context_window == 0
    {
        return None;
    }
    let used = used_tokens?;
    let window = u64::from(to.context_window);
    let mut trigger = (to.compaction_window() as f32 * to.compact_threshold) as u64;
    if let Some(limit) = to.compact_token_limit {
        trigger = trigger.min(u64::from(limit));
    }
    if used == 0 || (used < window && used < trigger) {
        return None;
    }

    // Use the same rounding as the status line. The old model's input count
    // is only an estimate in the new model's tokenizer.
    let percent = (used as f64 / window as f64 * 100.0).round() as u64;
    let warning = if used >= window {
        Msg::ModelWindowExceeded { percent }
    } else {
        Msg::ModelWindowPastThreshold { percent }
    };
    Some(t(warning).into_owned())
}

fn mode_name(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::Plan => "plan",
        RuntimeMode::Build => "build",
        RuntimeMode::AcceptEdits => "accept-edits",
        RuntimeMode::Auto => "auto",
    }
}

fn mode_means(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::Plan => {
            "investigate with read-only tools and present a plan; do not edit files"
        }
        RuntimeMode::Build => {
            "you may edit files and run commands; risky actions ask the person for approval \
             first"
        }
        RuntimeMode::AcceptEdits => {
            "you may edit files and run commands; file edits are applied without asking, \
             other risky actions still ask"
        }
        RuntimeMode::Auto => {
            "you may edit files and run commands; the person is no longer asked before tools \
             run"
        }
    }
}

/// The execution mode moved. Plan mode also has its own standing reminder while
/// it is on; what that cannot say is that it has just been switched OFF, which
/// is when the model may start writing.
pub(crate) fn mode_changed(from: RuntimeMode, to: RuntimeMode) -> Option<String> {
    (from != to).then(|| {
        reminder(&format!(
            "The person switched from {} mode to {} mode: {}.",
            mode_name(from),
            mode_name(to),
            mode_means(to)
        ))
    })
}

pub(crate) fn mcp_acted(server: &str, action: McpAction) -> String {
    reminder(&match action {
        McpAction::PauseAll => "The person paused all MCP servers for this session.".into(),
        McpAction::ResumeAll => "The person resumed this session MCP servers according to their individual configuration.".into(),
        // Trust is the project's, not one server's: `/mcp trust` names none, and
        // a trust given from one server's page lets in all of the project's.
        McpAction::Trust => "The person trusted this project's MCP servers; their tools are \
             offered once they connect."
            .to_string(),
        McpAction::Untrust => "The person revoked trust in this project's MCP servers; their \
             tools are no longer available."
            .to_string(),
        McpAction::CancelReconnect => format!("The person cancelled reconnection of MCP server `{server}`."),
        McpAction::Reconnect => format!(
            "The person reconnected MCP server `{server}`; its connection and tool catalog have been refreshed."
        ),
        McpAction::Logout => format!(
            "The person signed out of the MCP server `{server}`; its tools are no longer \
             available."
        ),
        McpAction::Enable => format!(
            "The person enabled the MCP server `{server}`; its tools are offered once it \
             connects."
        ),
        McpAction::Disable => format!(
            "The person disabled the MCP server `{server}`; its tools are no longer available."
        ),
        McpAction::Retire => format!(
            "The person changed or removed the MCP server `{server}`; its tools are no longer \
             available."
        ),
    })
}

pub(crate) fn tool_switched(pattern: &str, on: bool) -> String {
    reminder(&if on {
        format!("The person turned on the tools matching `{pattern}`.")
    } else {
        format!(
            "The person turned off the tools matching `{pattern}`; they are no longer \
             available."
        )
    })
}

pub(crate) fn mcp_withdrawn() -> String {
    reminder("The person withdrew every MCP tool from this session.")
}

pub(crate) fn skills_reloaded() -> String {
    reminder(
        "The person reloaded skills. Skill availability may have changed; the loaded \
         project instructions and MCP connections were kept. Skill reload does not \
         reload config.toml or project instruction files.",
    )
}

pub(crate) fn reloaded() -> String {
    reminder(
        "The person reloaded plugins, skills and MCP servers; the tools and skills available \
         to you may have changed.",
    )
}

/// The conversation went back and the files did not — what `/undo` does, and a
/// rewind that keeps the code.
pub(crate) fn conversation_rewound_code_kept() -> String {
    reminder(
        "The person rewound this conversation to before one of their earlier messages; the \
         turns after it are gone from the conversation. Changes those turns made to files \
         were NOT reverted and are still on disk.",
    )
}

/// The files went back and the conversation did not.
pub(crate) fn code_restored_conversation_kept(files: &[String]) -> String {
    const SHOWN: usize = 20;
    let mut list = files
        .iter()
        .take(SHOWN)
        .map(|file| format!("`{file}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > SHOWN {
        list.push_str(&format!(" and {} more", files.len() - SHOWN));
    }
    reminder(&format!(
        "The person restored files to an earlier point while keeping this conversation, so \
         edits described above may no longer be on disk. Restored: {list}."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{CodingRuntimeControl, ReprepareTarget};

    pub(super) enum Heard {
        Told,
        AlreadyAFact,
        Nothing,
    }

    /// What the model hears of each control. No wildcard, on purpose: see the
    /// module doc.
    pub(super) fn heard(control: &CodingRuntimeControl) -> Heard {
        use CodingRuntimeControl as C;
        match control {
            C::Quality { args, .. } => if matches!(args.trim(), "on" | "off") || args.trim().starts_with("waive ") { Heard::Told } else { Heard::Nothing },
            C::ReassembleProvider { .. }
            | C::SetMode { .. }
            | C::McpAct { .. }
            | C::SwitchTool { .. }
            | C::WithdrawMcpTools { .. }
            | C::ApplyUndo { .. }
            | C::FinishRewind { .. } => Heard::Told,
            C::Reprepare { target, .. } => match target {
                ReprepareTarget::Reload { .. } | ReprepareTarget::ReloadConfig(_) | ReprepareTarget::McpSessionPaused { .. } => Heard::Told,
                // A new session: its prompt says where it is, and there is no
                // conversation above it to be told about.
                ReprepareTarget::Fork { .. }
                | ReprepareTarget::Fresh
                | ReprepareTarget::Resume(_)
                | ReprepareTarget::ResumeWithLease { .. }
                | ReprepareTarget::ChangeDirectory(_) => Heard::AlreadyAFact,
            },
            // The person's own words, or a fact of their own in the log: a
            // compaction summary, a partial reply, an answer, a goal or loop
            // prompt, a restored conversation.
            C::Compact { .. }
            | C::Submit { .. }
            // A queued message is the person's words too, logged as a fact when
            // it runs; one removed from the queue, or kept as a
            // draft, never reaches the model.
            | C::Enqueue { .. }
            | C::QueuedAction { .. }
            | C::KeepQueue { .. }
            | C::Respond { .. }
            // "Always allow" one MCP tool: part of the answer to an approval, which
            // the `Respond` that follows carries; the model's tools do not change.
            | C::ApproveMcpTool { .. }
            | C::ResolvePolicyIntervention { .. }
            | C::Cancel { .. }
            | C::QueueLocalContext { .. }
            | C::RestoreSnapshot { .. }
            | C::StartGoal { .. }
            | C::AdjustGoalRounds { .. }
            | C::FirstRoundRefused { .. }
            | C::StopGoal { .. }
            | C::PauseGoal { .. }
            | C::StartLoop { .. }
            | C::StopLoop { .. } => Heard::AlreadyAFact,
            // Credentials are never told; the model it leaves is told by the
            // reassemble that follows a sign-in.
            C::DeactivateProvider { .. } => Heard::Nothing,
            // Opens a transaction `FinishRewind` commits; told there.
            C::BeginRewind { .. } => Heard::Nothing,
            C::GoalReport { .. }
            | C::RecheckGoal { .. }
            | C::Shutdown { .. }
            | C::Snapshot { .. }
            | C::ContextStats { .. }
            | C::StoppableTurn { .. }
            | C::Mode { .. }
            | C::ModelSelection { .. }
            | C::CurrentTurnModel { .. }
            | C::Configuration { .. }
            | C::UpdateModeBindings { .. }
            | C::WaitMcpReady { .. }
            | C::McpStatus { .. }
            | C::McpTools { .. }
            | C::McpRows { .. }
            | C::McpDetail { .. }
            | C::PluginCommands { .. }
            | C::ToolCatalog { .. }
            // Both read the conversation for the screen. Neither the recap
            // nor a side question and its answer go back to the main model.
            | C::SideQuestion { .. }
            | C::SideCallProvider { .. }
            | C::PendingPolicyIntervention { .. }
            | C::RewindCatalog { .. }
            // A read of the log; the `ApplyUndo` that uses it is what is told.
            | C::UndoTarget { .. }
            | C::Autonomy { .. }
            | C::Usage { .. }
            | C::RefreshQuotaWait { .. }
            | C::WorkspaceChanges { .. }
            | C::PendingQuestions { .. }
            | C::TaskSpecs { .. } | C::FollowUp { .. } | C::ImportPatch { .. }
            | C::InjectContext { .. }
            | C::ApprovedMemberTurn { .. }
            | C::QuestionReplyFinished { .. }
            // Bookkeeping: a refused submit the queue sent is answered to the
            // driver, not to the model.
            | C::QueuedDispatchFailed { .. }
            | C::QueuedSubmitRefused { .. } => Heard::Nothing,
        }
    }

    #[test]
    fn a_mode_switch_is_told_and_a_read_of_it_is_not() {
        let (done, _) = tokio::sync::oneshot::channel();
        assert!(matches!(
            heard(&CodingRuntimeControl::SetMode {
                generation: 0,
                mode: RuntimeMode::Plan,
                done,
            }),
            Heard::Told
        ));
        let (done, _) = tokio::sync::oneshot::channel();
        assert!(matches!(
            heard(&CodingRuntimeControl::Mode {
                generation: 0,
                done
            }),
            Heard::Nothing
        ));
    }

    #[test]
    fn choosing_what_is_already_in_use_says_nothing() {
        let config = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "m",
            ".",
            crate::config::product_dirs_from_env(),
        );
        assert_eq!(reconfigured(&config, &config, None), None);
        assert_eq!(mode_changed(RuntimeMode::Plan, RuntimeMode::Plan), None);
    }

    #[test]
    fn a_switch_past_the_new_window_reports_risk_without_predicting_rejection() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        new.context_window = 128_000;
        let said =
            reconfigured(&old, &new, Some(200_000)).expect("a switch past the new window is told");
        assert!(said.contains("only an estimate"), "{said}");
        assert!(said.contains("provider may reject"), "{said}");
        assert!(!said.contains("cannot fit"), "{said}");
        assert!(said.contains("128000"), "the window is named: {said}");
    }

    #[test]
    fn a_switch_over_the_compaction_threshold_says_what_comes_next() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        new.context_window = 128_000;
        let said =
            reconfigured(&old, &new, Some(100_000)).expect("a switch over the threshold is told");
        assert!(said.contains("host may compact"), "{said}");
        assert!(said.contains("only an estimate"), "{said}");
        assert!(!said.contains("cannot fit"), "{said}");
    }

    /// `compact_token_limit` caps the trigger below the window×threshold pair:
    /// usage between the capped trigger and the raw threshold still warns, and
    /// the copy names the CAPPED trigger, not the threshold one.
    #[test]
    fn the_configured_token_limit_caps_the_trigger() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        new.context_window = 200_000;
        new.compact_token_limit = Some(100_000);
        // 120_000 of 200_000 is 60% — under the 0.7 threshold (140_000) but
        // over the capped trigger (100_000): the cap is what fires the hint.
        let said = reconfigured(&old, &new, Some(120_000))
            .expect("usage between the capped trigger and the threshold is told");
        assert!(said.contains("host may compact"), "{said}");
        assert!(
            said.contains("100000 of a 200000-token window"),
            "the copy names the capped trigger, not the threshold one: {said}"
        );

        // Below the capped trigger the hint stays quiet.
        let quiet = reconfigured(&old, &new, Some(90_000)).expect("the switch itself is told");
        assert!(
            !quiet.contains("host may compact"),
            "no window hint below the capped trigger: {quiet}"
        );
    }

    #[test]
    fn a_switch_within_the_window_or_an_unknown_window_stays_quiet() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        new.context_window = 128_000;
        // 50_000 of 128_000 is under the compaction threshold: the switch is
        // still told, but without a window warning.
        let said = reconfigured(&old, &new, Some(50_000)).expect("the switch itself is told");
        assert!(
            !said.contains("configured compaction trigger") && !said.contains("cannot fit"),
            "no window warning under the threshold: {said}"
        );
        // An unknown window cannot be judged; keep the quiet.
        new.context_window = 0;
        let said = reconfigured(&old, &new, Some(200_000)).expect("the switch itself is told");
        assert!(
            !said.contains("input tokens") && !said.contains("configured compaction trigger"),
            "no window warning for an unknown window: {said}"
        );
    }

    #[test]
    fn the_trigger_follows_the_configured_compaction_threshold() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        new.context_window = 128_000;
        // 92_000 of 128_000 is 72% — past the product default trigger (0.7 →
        // 89_600) yet under a hard-coded 0.75: the hint must appear because
        // the trigger reads the config, not a constant.
        let said = reconfigured(&old, &new, Some(92_000)).expect("over the configured trigger");
        assert!(said.contains("host may compact"), "{said}");
    }

    #[test]
    fn the_person_gets_a_qualified_warning_when_the_new_model_may_compact() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        new.context_window = 128_000;

        let warning = context_window_warning(&old, &new, Some(92_000))
            .expect("usage exceeds the configured compaction trigger");
        assert!(warning.contains("72%"), "{warning}");
        assert!(
            warning.contains("tried before the next request"),
            "{warning}"
        );

        old.context_window = 1_000_000;
        new.context_window = 512_000;
        let warning = context_window_warning(&old, &new, Some(634_853)).unwrap();
        assert_eq!(
            warning,
            "The context takes about 124% of the new model's window; automatic compaction will be tried before the next request."
        );
    }

    /// A model with a compaction budget compacts at the budget's trigger, so
    /// that is the one both hints have to speak of.
    #[test]
    fn the_trigger_follows_the_new_models_compaction_budget() {
        let old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        let mut new = old.clone();
        new.model = "budgeted".into();
        new.context_window = 1_000_000;
        assert_eq!(context_window_warning(&old, &new, Some(200_000)), None);
        new.effective_window = Some(256_000);
        assert!(context_window_warning(&old, &new, Some(200_000))
            .unwrap()
            .contains("20%"));
        let said = reconfigured(&old, &new, Some(200_000)).unwrap();
        assert!(said.contains("compaction trigger (179"), "{said}");
    }

    #[test]
    fn no_user_warning_is_emitted_below_trigger_or_for_unknown_usage() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        new.context_window = 128_000;
        assert_eq!(context_window_warning(&old, &new, Some(89_599)), None);
        assert_eq!(context_window_warning(&old, &new, None), None);
        new.context_window = 0;
        assert_eq!(context_window_warning(&old, &new, Some(200_000)), None);
    }

    #[test]
    fn a_lower_token_limit_warns_without_claiming_the_window_is_near_full() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        new.context_window = 128_000;
        new.compact_token_limit = Some(20_000);

        let warning = context_window_warning(&old, &new, Some(25_000))
            .expect("usage exceeds the configured token cap");
        assert!(warning.contains("20%"), "{warning}");
        assert!(warning.contains("compaction threshold"), "{warning}");
        assert!(!warning.contains("nearly full"), "{warning}");
    }

    #[test]
    fn a_raised_threshold_pushes_the_hint_out() {
        let mut old = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "big",
            ".",
            crate::config::product_dirs_from_env(),
        );
        old.context_window = 200_000;
        let mut new = CodingAgentConfig::new(
            "key",
            "https://example.test/v1",
            "small",
            ".",
            crate::config::product_dirs_from_env(),
        );
        new.context_window = 128_000;
        new.compact_threshold = 0.9;
        // 100_000 of 128_000 is 78% — under a 0.9 trigger (115_200): quiet.
        let said = reconfigured(&old, &new, Some(100_000)).expect("the switch itself is told");
        assert!(
            !said.contains("host may compact") && !said.contains("cannot fit"),
            "no window warning under a raised threshold: {said}"
        );
    }

    #[test]
    fn a_long_restore_names_the_first_files_and_counts_the_rest() {
        let files: Vec<String> = (0..25).map(|i| format!("f{i}.rs")).collect();
        let said = code_restored_conversation_kept(&files);
        assert!(
            said.contains("`f19.rs`") && !said.contains("`f20.rs`"),
            "{said}"
        );
        assert!(said.contains("and 5 more"), "{said}");
    }
}

/// An independent human quality policy changed; no authority is granted here.
pub(crate) fn quality_changed(enabled: bool) -> String {
    reminder(if enabled {
        "The person enabled quality checks. The host will run configured checks before ordinary changed-task handoff, through normal approvals. Do not claim quality passed before the host's result."
    } else {
        "The person disabled quality checks. This is not evidence that checks passed; report verification limits accurately."
    })
}

pub(crate) fn quality_waived(reason: &str) -> String {
    reminder(&format!("The person explicitly waived the previous quality result: {reason}. This is a waiver, not passing verification. Future tasks still follow the configured quality policy."))
}
