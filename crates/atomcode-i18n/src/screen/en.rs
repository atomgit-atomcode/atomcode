//! The screen's English table.
//!
//! Register: terse, lower-case, terminal. These lines sit in a status bar or a
//! key legend where there are twelve columns to say something in, so they read
//! as labels rather than sentences — the same voice the product table already
//! uses for `(↑↓ to navigate, Enter to confirm, Esc to skip)`.
//!
//! Key names (`enter`, `esc`, `Tab`, `Ctrl+C`) are what is printed on the key,
//! so they are not translated in either direction.
//!
//! **Where a line already exists in [`crate::product`], this table says it the
//! same way.** The two front ends are two renderings of one product, and a
//! person moving between them should not be told the same thing in two
//! wordings — `Allow once`, `Deny`, `Accounts`, `Models`, `{n}m ago`, the four
//! policy-recovery options and `{n} completed` are all lifted from the table
//! tuix reads. `screen_and_product_say_the_same_things_the_same_way` in
//! `tests/consistency.rs` is the one that keeps it that way.

use super::messages::Msg;
use std::borrow::Cow;

pub(super) fn en(msg: Msg<'_>) -> Cow<'static, str> {
    match msg {
        Msg::ModelCardViewing => "Viewing".into(),
        Msg::ModelCardReadOnly => "Read-only scores; the current model is unchanged.".into(),
        Msg::ModelCardWebHint => "Full scores and comparison: close this panel, run /webui, then select the model list info button.".into(),
        Msg::ModelCardScore => "Score".into(),
        Msg::ModelCardRank => "Rank/total".into(),

        Msg::ModelCardNoPublic => "This model has no public scores in the current catalogue. Model use is unaffected; missing evidence is not a zero score.".into(),
        Msg::ModelCardTitle => "Model card".into(),
        Msg::ModelCardEmpty => "No verified mapping. Left/Right browses explicit catalogue models.".into(),
        Msg::ModelCardHelp => "↑↓ scroll · ←→ browse models · d data notes · Esc back".into(),
        Msg::ModelCardScope => "Full-population ranks; compare only the same task and comparison set. Missing evidence does not imply inability.".into(),
        Msg::ModelCardConfigured => "Configured model".into(),
        Msg::ModelCardBenchmarks => "Published evaluations".into(),
        Msg::ModelCardTasks => "Task performance".into(),
        Msg::ModelCardNotes => "Data notes".into(),
        Msg::ModelCardDifferent => "Different conditions / comparison sets".into(),
        Msg::ModelCardEvidence => "Evidence".into(),
        Msg::ModelCardSparse => "Sparse evaluation evidence".into(),
        Msg::ModelCardBest => "Relative strength".into(),
        Msg::ModelCardWorst => "Relative weakness".into(),
        Msg::ModelCardAgents => "Agent tasks".into(),
        Msg::ModelCardCoding => "Coding".into(),
        Msg::ModelCardChat => "Chat & writing".into(),
        Msg::ModelCardMath => "Math".into(),
        Msg::ModelCardVision => "Vision & documents".into(),
        Msg::ModelCardSearch => "Web search".into(),

        Msg::AutomationOlder => "Load earlier runs".into(),
        Msg::AutomationTitle => "Automations".into(),
        Msg::AutomationEmpty => "No scheduled tasks".into(),
        Msg::AutomationManage => "Manage automated tasks".into(),
        Msg::AutomationFinish => "Finish task editor".into(),
        Msg::AutomationNew => "+ New task".into(),
        Msg::AutomationNewName => "New task".into(),
        Msg::AutomationEnabled => "enabled".into(),
        Msg::AutomationPaused => "paused".into(),
        Msg::AutomationUpdated => "Task updated".into(),
        Msg::AutomationAdmitted => "Run admitted; open task history to view the result".into(),
        Msg::AutomationRegistrationChecked => "Registration checked".into(),
        Msg::AutomationHistory => "Run history".into(),
        Msg::AutomationEdit => "Edit task".into(),
        Msg::AutomationPause => "Pause schedule".into(),
        Msg::AutomationEnable => "Enable schedule".into(),
        Msg::AutomationRun => "Run now".into(),
        Msg::AutomationRepair => "Repair registration".into(),
        Msg::AutomationDelete => "Delete task".into(),
        Msg::AutomationName => "Task name".into(),
        Msg::AutomationKeep => "Enter keeps the current value when editing".into(),
        Msg::AutomationInstructions => "Task instructions".into(),
        Msg::AutomationRepeat => "Repeat".into(),
        Msg::AutomationDaily => "Daily".into(),
        Msg::AutomationWeekly => "Weekly".into(),
        Msg::AutomationHourly => "Hourly".into(),
        Msg::AutomationInterval => "Interval".into(),
        Msg::AutomationTime => "Time / interval".into(),
        Msg::AutomationTimeHint => "Daily HH:MM · weekly 1@HH:MM (Mon=1) · interval minutes".into(),
        Msg::AutomationPermissions => "Unattended permissions".into(),
        Msg::AutomationReadOnly => "Read-only analysis".into(),
        Msg::AutomationAllowEdits => "Allow edits; risky commands remain denied".into(),
        Msg::AutomationAuto => "Auto (still downgraded to allow-edits when unattended)".into(),
        Msg::AutomationDeleteConfirm => "Delete task?".into(),
        Msg::AutomationConfirm => "Confirm automation".into(),
        Msg::AutomationModelHint => "Uses the host's local time and current default model.".into(),
        Msg::AutomationDeleteHint => "Future triggers stop. Existing runs and history are retained.".into(),
        Msg::AutomationConfirmHint => "A new session runs each occurrence. Enter confirms; Esc cancels.".into(),
        Msg::AutomationSaved => "Task saved".into(),
        Msg::InjectedFromSession { from } => format!("from another session {from}").into(),
        Msg::MemoryEmpty => Cow::Borrowed("No memory in this scope yet."),

        // ── the command dispatcher ──
        Msg::CmdNoSuch { name } => {
            format!("no /{name} — type /help to see what there is").into()
        }
        Msg::CmdNoSuchDidYouMean { name, near } => {
            format!("no /{name}; did you mean {near}?").into()
        }

        // ── layout errors ──
        Msg::LayoutNoSuchModule { name, available } => {
            format!("no module called `{name}`; there is: {available}").into()
        }
        Msg::LayoutNotOnScreen { module } => format!("`{module}` was not on screen").into(),
        Msg::LayoutAlreadyOnScreen { module } => format!("`{module}` is already on screen").into(),
        Msg::LayoutDrawnTwice { module } => {
            format!("`{module}` is written twice: at the tail of the stream and as its own panel — it would be drawn twice").into()
        }

        // ── the moment ──
        Msg::UpgradeProgressDownloading => "Downloading update".into(),
        Msg::UpgradeProgressEta { seconds } => format!("~{seconds}s remaining").into(),
        Msg::UpgradeProgressEtaUnknown => "ETA —".into(),
        Msg::MomentQuitAgain => "press Ctrl+C again to quit".into(),
        Msg::MomentEofAgain => "press Ctrl+D again to quit".into(),

        // ── overlays ──
        Msg::OverlayEmptyFile => "  (empty file)".into(),
        Msg::OverlayNoMatch => "  nothing matches".into(),
        Msg::SheetListLegend { typed: false } => "↑↓ select · enter opens · type to filter · esc closes".into(),
        Msg::SheetListLegend { typed: true } => "↑↓ select · enter opens (what you typed, when nothing matches) · tab completes · esc closes".into(),
        Msg::SheetReadLegend { back: false } => "↑↓ scroll · PgUp/PgDn page · Home/End ends · esc closes".into(),
        Msg::SheetReadLegend { back: true } => "↑↓ scroll · PgUp/PgDn page · Home/End ends · esc back to the list".into(),
        Msg::SheetDocLegend { back, tabs, links } => format!(
            "{}↑↓ scroll · PgUp/PgDn page · {}esc {}",
            if tabs { "tab switches · " } else { "" },
            if links { "click a title to open it · " } else { "" },
            if back { "back to the list" } else { "closes" },
        )
        .into(),
        Msg::HelpTitle => "Help".into(),
        Msg::HelpTabCommands => "Commands".into(),
        Msg::HelpTabKeys => "Shortcuts".into(),
        Msg::HelpLegend { pick: true } => "tab switches · ↑↓ select · enter puts it on the input line · type to search · esc closes".into(),
        Msg::HelpLegend { pick: false } => "tab switches · ↑↓ select · type to search · esc closes".into(),
        Msg::HelpNoCustomCommands => "No custom commands yet. Put <name>.md in {user_dir}/commands/ (every project) or {project_dir}/commands/ (this project) and it is listed here.".into(),
        Msg::DiffListTitle { workspace: false } => "files this session changed".into(),
        Msg::DiffListTitle { workspace: true } => "uncommitted changes in the working tree (git)".into(),
        Msg::DiffFilesChanged { count } => match count {
            1 => "1 file changed  ".into(),
            n => format!("{n} files changed  ").into(),
        },
        Msg::ViewPickerTitle => "pick a file to read · type to search".into(),
        Msg::ViewPickerEmpty => "no files here to read yet".into(),

        // ── completion menu and policy interventions ──
        Msg::MentionAll => "All".into(),
        Msg::MentionFiles => "Files & directories".into(),
        Msg::MentionEmpty => "  No matching items".into(),
        Msg::MentionLegend => "  enter/tab insert · esc close · up/down select · left/right category".into(),
        Msg::MentionSessions => "Sessions".into(),
        Msg::MentionSessionsWorkspace => "Sessions · this workspace".into(),
        Msg::MentionSelected => "Selected".into(),
        Msg::MentionFilter => "Filter · Enter / Tab".into(),
        Msg::MentionSessionTurns { count: 1 } => "1 turn".into(),
        Msg::MentionSessionTurns { count } => format!("{count} turns").into(),
        Msg::MenuFolder => "folder".into(),

        // ── the providers panel ──

        // ── when a setting takes effect ──
        Msg::AppliesImmediately => "now".into(),
        Msg::AppliesNextTurn => "next turn".into(),
        Msg::AppliesReload => "on reload".into(),
        Msg::AppliesReprepare => "on rebuilding capabilities".into(),
        Msg::AppliesRestart => "on restart".into(),
        Msg::AppliesNextWebuiStart => "next WebUI start".into(),

        // ── shared widgets ──
        Msg::ListEmpty => "(empty)".into(),
        Msg::ListMore { count } => format!("  …{count} more").into(),

        // ── times and durations ──
        Msg::LastedSeconds { s } => format!("{s}s").into(),
        Msg::LastedMinutes { m } => format!("{m}m").into(),
        Msg::LastedMinutesSeconds { m, s } => format!("{m}m {s}s").into(),
        Msg::LastedHours { h } => format!("{h}h").into(),
        Msg::LastedHoursMinutes { h, m } => format!("{h}h {m}m").into(),

        // ── the tools tree ──
        Msg::ToolsStateOn => "the model can call".into(),
        Msg::ToolsStateOff => "off for this session".into(),
        Msg::ToolsStateExcluded => "excluded by config".into(),
        Msg::ToolsExcludedByConfig { name } => {
            format!("`{name}` is excluded by this tree's config — only the config can put it back").into()
        }
        Msg::ToolsTurningOff { name } => format!("turning {name} off…").into(),
        Msg::ToolsTurningOn { name } => format!("putting {name} back…").into(),

        // ── the step-by-step wizard ──
        Msg::WizardBack => " · ← back".into(),
        Msg::WizardNoteKeys { back } => format!("enter to go on{back} · esc to drop it").into(),
        Msg::WizardChooseKeys { back } => {
            format!("↑↓ to pick · enter to confirm{back} · esc to drop it").into()
        }
        Msg::WizardTypeKeys { back } => format!("enter to confirm{back} · esc to drop it").into(),
        Msg::WizardWaitSkippableKeys => "enter to skip · esc to drop it".into(),
        Msg::WizardWaitKeys => "esc to drop it".into(),
        Msg::WizardWaiting { spinner } => format!("  {spinner} waiting").into(),

        // ── what the agent asks a person ──
        Msg::AskStepLimitQuestion => "this turn has taken a lot of steps. Go on?".into(),
        Msg::AskStepLimitTitle => "step limit".into(),
        Msg::AskTruncatedQuestion => {
            "Output was repeatedly cut off; automatic recovery has stopped. Go on?"
                .into()
        }
        Msg::AskReasoningTruncatedQuestion => "The model repeatedly exhausted its output budget during reasoning without an answer. Try again?".into(),
        Msg::AskNoProgressTruncatedQuestion => "The output limit was reached without an answer or a complete tool call. Automatic recovery has stopped. Try again?".into(),
        Msg::AskLowerEffortOnce => "Retry once with lower reasoning effort".into(),
        Msg::AskTruncatedTitle => "output cut off".into(),
        Msg::AskContinue => "go on".into(),
        Msg::AskStop => "stop".into(),
        Msg::AskYes => "yes".into(),
        Msg::AskNo => "no".into(),
        Msg::AskAlwaysAllow => "Always allow".into(),
        Msg::AskMemberRequests { name } => format!("member {name} asks to ").into(),
        Msg::AskLinesChars { lines, chars } => {
            format!("{lines} lines · {chars} chars").into()
        }

        // ── the ask panel ──
        Msg::AskLegendChoose => "select".into(),
        Msg::AskLegendReviewCommand => "review command".into(),
        Msg::AskLegendConfirm => "confirm".into(),
        Msg::AskLegendPanelFirst => "close the open panel with esc first, then choose here".into(),
        Msg::AskFromMember { who } => format!("from member {who}").into(),
        Msg::AskTypeSomething => "Type something.".into(),
        Msg::AskChatInstead => "Chat about this".into(),
        Msg::AskSubmit => "Submit".into(),
        Msg::AskNext => "Next".into(),
        Msg::AskReviewTitle => "Review your answers".into(),
        Msg::AskReviewReady => "Ready to submit your answers?".into(),
        Msg::AskReviewSend => "Submit answers".into(),
        Msg::AskReviewCancel => "Cancel".into(),
        Msg::AskUnanswered => "(not answered)".into(),
        Msg::AskPending { id } => format!("Wait ended (#{id}) · /goal questions").into(),
        Msg::AskLegendToggle => "toggle".into(),
        Msg::AskLegendSwitch => "switch question".into(),
        Msg::AskLegendCaret => "move cursor".into(),
        Msg::AskLegendEdit => "edit option".into(),
        Msg::AskLegendCancelEdit => "cancel edit".into(),
        Msg::AskGrantWholeTool => "every call of this tool".into(),
        Msg::AskGrantOnly { what } => format!("only {what}").into(),

        // ── the input line ──
        Msg::InputAnswerKeys => "password · hidden · enter to send · esc to withhold".into(),
        Msg::InputHistoryNth { nth, total } => format!("history {nth}/{total}").into(),
        Msg::InputClipboardImage => "Image in clipboard · ctrl+v to paste".into(),
        Msg::InputClipboardImageMac => "Image on clipboard · Ctrl+V or /paste to attach".into(),
        Msg::InputClipboardImageAltOrCommand => {
            "Image in clipboard · ctrl+alt+v or /paste".into()
        }
        Msg::InputSearchNth { query, nth, total } =>
            format!("search '{query}' {nth}/{total}").into(),
        Msg::InputSearchNone { query } => format!("search '{query}' no match").into(),
        Msg::InputSearchPrompt => "search history · type a word".into(),
        Msg::ComposerInterrupted => "Interrupted · what next?".into(),

        // ── the status bar ──
        Msg::StatusMember { name } => format!("member {name}").into(),
        Msg::StatusStopping => "stopping".into(),
        Msg::GoalStageContinuing { detail } => format!("The goal is not reached yet, so work goes on: {detail}").into(),
        Msg::GoalStagePaused { detail } => format!("Goal paused · {detail}").into(),
        Msg::GoalEvaluatorRecovery { attempt: 0, .. } => "evaluating goal".into(),
        Msg::GoalProviderRecovery { secs: 0, .. } => "retrying model request".into(),
        Msg::GoalEvaluatorRecovery { secs: 0, .. } => "retrying goal evaluation".into(),
        Msg::GoalProviderRecovery { attempt, max, secs } => format!("provider recovery {attempt}/{max} · {secs}s").into(),
        Msg::GoalEvaluatorRecovery { attempt, max, secs } => format!("evaluation recovery {attempt}/{max} · {secs}s").into(),
        Msg::StatusGoal => "goal".into(),
        Msg::StatusLoop => "loop".into(),
        Msg::StatusRoundsHeld { kind, rounds, why } => {
            format!("{kind} round {rounds} · held: {why}").into()
        }
        Msg::StatusRounds { kind, rounds } => format!("{kind} round {rounds}").into(),

        // ── the team panel ──
        Msg::TeamHeaderFocused { count, background } => format!(
            "{} · ↑↓ to pick · Enter to switch · Esc to go back",
            team_en(count, background)
        )
        .into(),
        Msg::TeamHeader { count, background } => {
            format!("{} · ↓ to pick one to view", team_en(count, background)).into()
        }
        Msg::TeamHeaderAllIdle { count } => match count {
            1 => "team · 1 member idle · ↓ to pick one to view".into(),
            n => format!("team · {n} members idle · ↓ to pick one to view").into(),
        },
        Msg::MemberReportedBack { name } => format!("{name} reported back").into(),
        Msg::MemberTurnCancelled { name } => format!("{name} was cancelled").into(),
        Msg::MemberTurnEndedEarly { name, why } => format!("{name}'s turn ended early ({why})").into(),
        Msg::TeamLead => "main".into(),
        Msg::TeamBackgroundRole => "background".into(),
        Msg::TeamBackgroundWaiting => "needs you".into(),
        Msg::TeamViewing => " viewing".into(),
        Msg::TeamWorkingRound { round } => format!("round {round}").into(),

        // ── the todo fold ──
        Msg::TodoListed => "the plan:".into(),
        Msg::TodoUsage { other } =>
            format!("`/todo {other}`? it takes nothing (print the plan), `add <task>`, `clear`, `show`, `hide`, or `toggle`").into(),
        Msg::TodoCounts {
            completed,
            in_progress,
            open,
        } => format!("({completed} completed, {in_progress} in progress, {open} to do)").into(),

        // ── the tools panel ──
        Msg::ToolsPanelCounts { on, off } => format!("{on} callable · {off} off").into(),
        Msg::ToolsPanelNoneMounted => "  this tree has no tools mounted at all".into(),
        Msg::ToolsPanelNoMatch => "  no tool matches".into(),
        Msg::ToolsPanelStopWaiting => "stop waiting".into(),
        Msg::ToolsLegendChoose => "select".into(),
        Msg::ToolsLegendToggle => "on / off".into(),
        Msg::ToolsLegendTyping => "type".into(),
        Msg::ToolsLegendFilter => "filter".into(),
        Msg::ToolsLegendClose => "close".into(),

        Msg::RewindPanelAbout => "  restore the code and/or the conversation to the point before…".into(),
        Msg::RewindPanelReading => "reading the turns of this session…".into(),
        Msg::RewindPanelGoing { turn } => format!("going back to before turn {turn}…").into(),
        Msg::RewindPanelNoPoints => "  nothing to go back to yet".into(),
        Msg::RewindPanelStopWaiting => "stop watching".into(),
        Msg::RewindPanelCurrent => "(current)".into(),
        Msg::RewindPanelDetailsOmitted => "file details omitted".into(),
        Msg::RewindPanelNoCodeChanges => "no code changes".into(),
        Msg::RewindPanelFiles { files } => format!("{files} files").into(),
        Msg::RewindPanelTurnNoCheckpoint => "No code checkpoint was kept for this turn.".into(),
        Msg::RewindPanelOtherEdits => "These files may hold changes you made by hand, and going back undoes those too:".into(),
        Msg::RewindAskedAgain => "The conversation or the files changed; look again. ".into(),
        Msg::RewindPanelKeepOtherEdits => "don't go back".into(),
        Msg::RewindPanelTakeOtherEdits => "go back all the same, and undo those changes".into(),
        Msg::RewindPanelEnlarge => "Enlarge the window to confirm · Esc to go back".into(),
        Msg::RewindConfirmationExpired => "Rewind confirmation expired. Nothing changed. Start the rewind again.".into(),
        Msg::RewindOtherEditsHidden { above, below } => format!("PgUp/PgDn · {above} rows above, {below} below").into(),
        Msg::RewindPanelScopeAsk => "  going back there takes what with it?".into(),
        Msg::RewindCodeNotEnabled => "workspace rewind is turned off by ATOMCODE_CODE_REWIND; unset it to turn it back on".into(),
        Msg::RewindCodeNoSession => "this session is not written down, so the workspace cannot go back".into(),
        Msg::RewindCodeFailed => "Code rewind is unavailable. You can rewind conversation only. See the logs for details.".into(),
        Msg::RewindPanelTurnNoFiles => "no file has changed since this turn — only the conversation can go back".into(),
        Msg::RewindLegendChoose => "choose".into(),
        Msg::RewindLegendContinue => "continue".into(),
        Msg::RewindLegendGo => "go back".into(),
        Msg::RewindLegendBack => "one step back".into(),
        Msg::RewindLegendClose => "cancel".into(),
        Msg::RewindPointsUnreadable => "Could not load rewind points. Please try again. See the logs for details.".into(),
        Msg::RewindFailed => "Rewind did not complete. Retry or choose another point. See the logs for details.".into(),
        Msg::NoRewindPanel => "this screen has no rewind panel: the launcher provided no `tui-panel-rewind`".into(),
        Msg::NoResumeStore => {
            "this screen cannot throw a session away: the launcher provided no `tui-resume-store`"
                .into()
        }
        Msg::NoPlaces => {
            "this screen cannot keep bookmarks: the launcher provided no `tui-places`".into()
        }
        Msg::CdBookmarked => "marked".into(),
        Msg::CdRecent => "worked in recently".into(),
        Msg::CdPinned { dir } => format!("{dir} is marked — /cd offers it first").into(),
        Msg::CdUnpinned { dir } => format!("{dir} is no longer marked").into(),
        Msg::ResumeDeleteArmed => "once more to throw it away".into(),
        Msg::ResumeHeldRunning => "● running elsewhere".into(),
        Msg::ResumeHeldWaiting => "● waiting elsewhere".into(),
        Msg::ResumeHeldOpen => "● open elsewhere".into(),
        Msg::ResumeInterrupted => "● unfinished".into(),
        Msg::ResumeUnread => "● new result".into(),
        Msg::ResumePreviewWaiting => "reading what it last talked about…".into(),
        Msg::ResumeDeleted { id } => format!("Session {id} is gone").into(),
        Msg::ResumeDeleteFailed { why } => format!("It was not deleted: {why}").into(),
        Msg::NoResumePanel => "this screen has no resume panel: the launcher provided no `tui-panel-resume`".into(),
        Msg::NoSheetPanel => "this screen has no bottom sheet: the launcher provided no `tui-panel-sheet`".into(),
        Msg::NoRewind => "this screen cannot go back: the launcher provided no `tui-rewind`".into(),
        Msg::ScreenNotConnectedRewind => "no agent on screen, so there are no turns to go back through".into(),

        // ── notes in the transcript ──
        Msg::TranscriptCompacted { through } => {
            format!("earlier model context was compacted (through #{through}); retained opening messages are historical, not new instructions. The original history is still available above.")
                .into()
        }
        Msg::TranscriptShortened { count } => match count {
            1 => "1 tool output was shortened for the model; what is shown here is still the original".into(),
            n => format!("{n} tool outputs were shortened for the model; what is shown here is still the original").into(),
        },
        Msg::TranscriptWebSources => "Web sources".into(),
        Msg::TranscriptProviderRetry { reason, seconds, attempt, max } => {
            format!("request failed: {reason} — retrying in {seconds}s ({attempt}/{max})").into()
        }
        Msg::InjectedFromBackground => "from the background".into(),
        Msg::InjectedFromLead => "from main".into(),
        Msg::TranscriptRateLimitWaiting { secs } => {
            format!("rate limited; continuing on its own in {secs}s…").into()
        }
        Msg::TranscriptWindowExhausted { until, left } => {
            let left = left.map(|l| format!(" ({l} left)")).unwrap_or_default();
            let when = if until.is_empty() {
                "it reopens later".to_string()
            } else {
                format!("it reopens around {until}")
            };
            format!("the 5-hour window is used up; {when}{left} · what was done is kept · switch model or try again later").into()
        }
        Msg::TranscriptRateLimitedElsewhere { reason, left } => {
            let reason = reason.map(|r| format!(": {r}")).unwrap_or_default();
            let left = left.map(|l| format!(" (retry in about {l})")).unwrap_or_default();
            format!("rate limited (HTTP 429){reason}{left} · what was done is kept · try again later or switch model").into()
        }
        Msg::TranscriptMemberEnded => "this member has finished and will not speak again".into(),

        // ── what each command is for (`commands.rs`) ──
        Msg::CmdAboutQuit => "quit".into(),
        Msg::CmdAboutReasoning => "reasoning: show or hide received content".into(),
        Msg::CmdAboutErrors => "Show or fold original model error details".into(),
        Msg::CmdAboutTools => "tool output: all of it, one summary each, summarised in groups; cycles with no argument".into(),
        Msg::CmdAboutShowInject => "injected context: folded, label only, in full — cycles; all of them with no name".into(),
        Msg::CmdAboutMouse => "hand the mouse back to the terminal, or take it back".into(),
        Msg::RecapLabel => "※ recap: ".into(),
        Msg::RecapAsked => "writing the recap…".into(),
        Msg::RecapLeadOnly => "return to the lead session to use /recap".into(),
        Msg::RecapAfterTurn => "this turn is still running; use /recap once it ends".into(),
        Msg::RecapNothingYet => "there is no conversation to recap yet".into(),
        Msg::RecapFailed => "no recap came back; /recap tries again".into(),
        Msg::ProviderDiscoverUnsupported => {
            "This protocol has no model listing; type the model id by hand.".into()
        }
        Msg::ProviderDiscovering => "Fetching the model list from the endpoint… (Esc to cancel)".into(),
        Msg::ProviderCatalogCandidates => "models.dev suggestions · account access unverified".into(),
        Msg::ProviderNotProvided => "Not provided".into(),
        Msg::ProviderManualAdd => "Manual add".into(),
        Msg::ProviderConnected => crate::product::t_with(crate::Locale::En, crate::product::Msg::McpStatusConnected),
        Msg::ProviderAvailable => "add a connection".into(),
        Msg::ProviderCapabilitiesUnknown => "capabilities not declared".into(),
        Msg::ProviderOutputLimit => "max output".into(),
        Msg::ProviderConnectTitle { id } => format!("connect {id}").into(),
        Msg::DiscoverNotAListing => "the endpoint did not answer with a model list".into(),
        Msg::DiscoverTimedOut => "the endpoint did not answer within 10 seconds".into(),
        Msg::DiscoverTooLarge => "the list is over 4 MiB".into(),
        Msg::DiscoverStatus { status, key } => match key {
            true => format!("the endpoint answered HTTP {status}; check the API key").into(),
            false => format!("the endpoint answered HTTP {status}").into(),
        },
        Msg::OllamaUnavailable { endpoint, local } => if local {
            format!("Could not connect to Ollama at {endpoint}. Run `ollama serve` on the machine running atomcode, then press Ctrl+F to retry. Default port: 11434; edit the address if yours differs.")
        } else {
            format!("Could not connect to Ollama at {endpoint}. Check `ollama serve` on the target machine, its address, port and network access, then press Ctrl+F to retry.")
        }.into(),
        Msg::OllamaModelsFound { count } => match count {
            1 => "Ollama is running · 1 model · Enter to continue · Ctrl+F to refresh".into(),
            n => format!("Ollama is running · {n} models · Enter to continue · Ctrl+F to refresh").into(),
        },
        Msg::DiscoverUnreachable => "could not reach the endpoint".into(),
        Msg::ProviderDiscoverFailed { why } => {
            format!("Could not fetch the model list: {why}. Type the model id by hand.").into()
        }
        Msg::StatusNeedsApproval => "Waiting for your approval".into(),
        Msg::StatusNeedsAnswer => "Waiting for your answer".into(),
        Msg::StatusNeedsPassword => "Waiting for a password".into(),
        Msg::SuspendUnsupported => {
            "Suspending (Ctrl+Z) is not available here — not on Windows, or whatever started this switched it off. Run one command with !cmd, or open another terminal.".into()
        }
        Msg::CmdAboutRead => "read the conversation and expanded tool output in the terminal".into(),
        Msg::ReadLegend => "Esc back · ↑↓/jk · PgUp/Dn/^B/F page · ^U/D half · Home/End".into(),
        Msg::ReadUnavailable => "The reading panel is not available in this interface.".into(),
        Msg::CmdAboutRaw => "print the whole conversation into the terminal, for its own selection, scrolling and search; any key comes back".into(),
        Msg::CmdAboutKeys => "list the key bindings".into(),
        Msg::CmdAboutTodo => "print the plan; `add <task>`, `clear`; `show`/`hide` the panel".into(),
        Msg::CmdAboutTeam => "open or fold the team panel".into(),
        Msg::CmdAboutPatch => "import a unified-diff file without copying its body; review the reference before sending".into(),
        Msg::PatchTooLarge => "Patch exceeds the 8 MiB import limit".into(),
        Msg::PatchLeadOnly => "Return to the lead conversation before importing a patch.".into(),
        Msg::PatchContextChanged => "The conversation changed. Import the patch again in the intended conversation.".into(),
        Msg::SpecLeadOnly => "Return to the lead conversation to manage task specifications.".into(),
        Msg::SpecChanged => "The conversation changed. Reopen /spec in the intended conversation.".into(),
        Msg::SpecTitle => "Task specifications".into(),
        Msg::SpecOlder => "Older messages".into(),
        Msg::SpecReview => "Review the original before selecting an action".into(),
        Msg::SpecPin => "Pin as task specification".into(),
        Msg::SpecUnpin => "Unpin task specification".into(),
        Msg::PatchReady => "Apply this imported user patch with apply_patch using its artifact_id and exact file_paths. Do not reproduce its body:".into(),
        Msg::CmdAboutPaste => "put the clipboard (or a file) into the composer; for when the terminal or the system eats Ctrl+V".into(),
        Msg::CmdAboutConfig => "open the settings panel: search, change a value; esc closes it".into(),
        Msg::CmdAboutTheme => "open the terminal theme setting (applies after restart)".into(),
        Msg::CmdAboutProviderPanel => "open the provider panel: accounts and models, add/edit/remove; enter switches, esc closes".into(),
        Msg::CmdAboutCopy => "copy the model's last reply, or pick a code block or quote from it".into(),
        Msg::CmdAboutSave => "save this conversation as markdown".into(),
        Msg::CmdAboutView => "read a file at the foot of the screen (no path: pick one); costs no turn and does not enter the conversation".into(),
        Msg::CmdAboutCompact => "fold the history to make room in the context".into(),
        Msg::CmdAboutRecap => "say in a line where things stand and what is next".into(),
        Msg::CmdAboutCancelAll => "stop the turn running here and in every team member; the members stay on the team".into(),
        Msg::CmdAboutContext => {
            "how much this session has used; prompt shows the system prompt it runs on".into()
        }
        Msg::CmdAboutAgents => "every agent under this session: the lead and each member, stopped ones included; pick one to read its conversation".into(),
        Msg::CmdAboutTranscript => "list the conversation the way the model sees it".into(),
        Msg::CmdAboutClear => "start a new session: this conversation is put down and a clean one begins".into(),
        Msg::CmdAboutSession => "start a new session (same as /clear)".into(),
        Msg::ForkLeadOnly => "Return to the main conversation before using /fork.".into(),
        Msg::CmdAboutBtw => "ask about this conversation without interrupting the task".into(),
        Msg::CmdTakesBtw => "<question>".into(),
        Msg::BtwUsage => "Usage: /btw <question>".into(),
        Msg::BtwLeadOnly => "Return to the main conversation to use /btw.".into(),
        Msg::BtwTitle => "Side question · Not saved to the conversation".into(),
        Msg::BtwWaiting => "Waiting for an answer. The main task can continue. Esc cancels this question.".into(),
        Msg::BtwUnavailable => "Could not get a complete answer. Please try again.".into(),
        Msg::BtwTimedOut => "Timed out waiting for an answer. Please try again.".into(),
        Msg::BtwReloading => "The session or model is reloading, so this was not answered. Please try again.".into(),
        Msg::BtwPutBack => "Your question is back in the input box. Close this panel to send it again.".into(),
        Msg::CmdAboutFork => "copy this conversation and switch to an independent session".into(),
        Msg::SessionForked { source, id } => format!("Forked to {id}. Original: {source}. Use /compact here, or /resume {source} to return. Files in the working directory are shared.").into(),
        Msg::CmdAboutResume => "go back to a stored session; pick one from a list with no id".into(),
        Msg::CmdAboutEffort => "change this session's reasoning effort (independent of the model)".into(),
        Msg::CmdAboutUndo => "take back the last thing said (or one turn) and everything after it; the words go back into the composer".into(),
        Msg::CmdAboutRewind => "go back to before a turn: the conversation, the workspace or both; with no argument it opens the panel, which a double-tap on Esc opens too".into(),
        Msg::CmdAboutModel => "which model this session uses from now on; pick one from a list with no id".into(),
        Msg::CmdAboutAutonomy => "whether it is running on its own (goal / loop), which round it is on and how long it has taken".into(),
        Msg::CmdAboutRename => "give this session another name".into(),
        Msg::CmdAboutRetitle => "name this session from what the conversation turned out to be about (retry a missing or failed automatic name)".into(),
        Msg::CmdAboutDiff => "what this session did to the workspace; with no file it lists the changed ones to pick from".into(),
        Msg::CmdAboutMode => "change what gets asked: plan looks without touching, ask asks before sensitive files, changes outside the workspace and temp dir, and risky commands, edits asks only before sensitive files and risky commands, auto asks only before scheduled-task changes; with no argument it says which one is on".into(),
        Msg::CmdAboutCd => "work in another directory (starts a new session); pin / unpin marks the ones you come back to".into(),
        Msg::CmdAboutPlan => "look without touching (same as /mode plan)".into(),
        Msg::CmdAboutBuild => "ask before sensitive files, changes outside the workspace and temp dir, and risky commands (same as /mode ask)".into(),
        Msg::CmdAboutAuto => "auto-approve tools in this project for this session, except scheduled-task changes by default (same as /mode auto)".into(),
        Msg::CmdAboutStatus => "where this session stands: model, mode, directory, which turn it is on".into(),
        Msg::CmdAboutCost => "how many tokens this session has used (same as /context)".into(),
        Msg::CmdAboutUsage => "what is left on the account: which window is spent and when it comes back".into(),
        Msg::CmdAboutBrowser => "manage the external isolated browser MCP; /browser help lists setup".into(),
        Msg::CmdTakesBrowser => "[status|doctor|enable|disable|reload|help]".into(),
        Msg::BrowserStatusAbout => "read the saved configuration".into(),
        Msg::BrowserDoctorAbout => "check Node and backend versions without opening a browser".into(),
        Msg::BrowserEnableAbout => "save managed isolated-browser configuration".into(),
        Msg::BrowserDisableAbout => "save disabled configuration; dispatched operations may continue".into(),
        Msg::BrowserReloadAbout => "apply configuration to this session".into(),
        Msg::BrowserHelpAbout => "show setup and usage".into(),
        Msg::BrowserHelp => "/browser [status|doctor|enable|disable|reload|help]\nstatus reads saved configuration; doctor checks Node/backend versions, not browser launch. First setup: atomcode browser enable --server <absolute-path-to-cli.js>. Install @playwright/mcp@0.0.85 and its browser explicitly. enable/disable change configuration; reload applies it through normal reload. Disabling cannot stop or undo dispatched actions. After setup, describe a webpage task to load browser guidance automatically; $browser-use remains available explicitly. Tool approval is not site-scoped permission. Scope: /browser enable --allow-origin https://example.test (repeatable); --deny-all-origins denies all; --unrestricted-origins explicitly returns to the stock backend. Plain enable preserves scope. First scoped setup needs terminal --origin-backend and --backend-root; reload stays explicit. V2 policy: /browser enable --origin-policy-file /absolute/policy.json (execution-host file; the remainder is the path, without quotes). Validated contents are saved; existing tool restrictions remain.".into(),
        Msg::CmdAboutMcp => "the MCP server panel; reload, tools, trust/untrust, login/logout, withdraw — /mcp help lists them".into(),
        Msg::CmdAboutLanguage => "which language the screen and the model answer in; with no argument it says which one is set and what it takes".into(),
        Msg::CmdAboutReload => "read the skills, the MCP servers and the config again; the session stays".into(),
        Msg::CmdAboutLogout => "take the credentials out of the process; the session stays".into(),
        Msg::CmdAboutLogin => "sign in again with the configured credentials".into(),
        Msg::CmdAboutWhoami => "who is signed in".into(),
        Msg::CmdAboutThink => "whether to think at all (a different knob from /effort, which is how hard); with no argument it says which one is set".into(),
        Msg::CmdAboutLook => "put the screen on that agent".into(),
        Msg::CmdAboutHelp => "browse commands, custom commands and shortcuts".into(),

        // ── what a command takes, as it is shown after the name (`commands.rs`) ──
        Msg::CmdTakesPath => "[path]".into(),
        Msg::CmdTakesFilename => "[filename]".into(),
        Msg::CmdTakesFile => "[file]".into(),
        Msg::CmdTakesSessionId => "[session id]".into(),
        Msg::CmdTakesSessionIdRequired => "<session id>".into(),
        Msg::CmdTakesTurn => "[turn]".into(),
        Msg::CmdTakesTurnScope => "[turn [conversation|code|both]]".into(),
        Msg::CmdTakesModelId => "[model id]".into(),
        Msg::CmdTakesName => "<name>".into(),
        Msg::CmdTakesDirectory => "<directory | pin | unpin>".into(),
        Msg::CmdTakesMcp => "[reload|tools <server>|trust|untrust|login <server>|logout <server>|withdraw|help]".into(),
        Msg::CmdTakesLanguage => "[language]".into(),

        // ── when the host refuses (`commands.rs`) ──
        Msg::HostBusy { reason } => format!("not now: {reason}").into(),
        Msg::HostNotFound => "not found: the session has been changed, or there is no such session".into(),
        Msg::HostSessionInUse { id } => format!("session {id} is in use elsewhere").into(),
        Msg::HostUnavailable => "The session is not responding. Try again in a moment, or open it again.".into(),
        Msg::HostStale => "the conversation has a newer turn than this screen has drawn; try again once it shows".into(),
        Msg::HostNoTurnToGoBackTo => "there is no turn to go back to".into(),
        Msg::HostSaidSomethingElse { reply } => format!("AtomCode gave an answer that does not fit here: {reply}").into(),

        // ── the screen's own commands (`commands.rs`) ──
        Msg::NoClipboard => "this screen has no clipboard".into(),
        Msg::NoAgent => "this screen is not connected to an agent".into(),
        Msg::NoHost => "No session is connected to this screen".into(),
        Msg::CommandCarriesNoPictures { count } =>
            format!("a command carries no pictures, so the {count} attached went nowhere; send them in a message instead").into(),
        Msg::FoldUsage { name, other } =>
            format!("`/{name} {other}`? it takes nothing (toggle), `show`, or `hide`").into(),
        Msg::DiffAdded => "added".into(),
        Msg::DiffAddedStaged => "added · staged".into(),
        Msg::DiffModified => "modified".into(),
        Msg::DiffModifiedStaged => "modified · staged".into(),
        Msg::DiffDeleted => "deleted".into(),
        Msg::DiffDeletedStaged => "deleted · staged".into(),
        Msg::DiffRenamed => "renamed".into(),
        Msg::DiffUntracked => "untracked".into(),
        Msg::DiffConflicted => "conflicted".into(),
        Msg::ClipboardHasNothing => "there is nothing on the clipboard to paste; `/paste <path>` takes a file instead — a picture attaches, anything else goes in as text".into(),
        Msg::FileIsEmpty { path } => format!("{path} is empty").into(),
        Msg::FileUnreadable { path, error } => format!("cannot read {path}: {error}").into(),
        Msg::KeybindingsMenu => "Newline shortcuts · ↑/↓ select · Enter/A add · M type names\nDelete remove · Ctrl+D restore defaults · Esc back".into(),
        Msg::FooterFieldsMenu => "Status bar fields · ↑/↓ move · Space show/hide · Alt+↑/↓ reorder\nEnter save · Ctrl+D restore defaults · Esc back".into(),
        Msg::FooterFieldsOrder { order } => format!("Shown in this order: {order}").into(),
        Msg::FooterFieldsNone => "Tick at least one field".into(),
        Msg::FooterFieldAbout { id } => match id {
            "mode" => "permission mode badge (hidden in ask mode)",
            "member" => "team member being viewed",
            "model" => "model name and thinking level",
            "cwd" => "working directory (in the default row: project [branch])",
            "project" => "project name",
            "branch" => "git branch",
            "ctx" => "context usage",
            "cache" => "session cache hit rate",
            "tokens" => "session tokens in / out",
            "turns" => "turn count",
            "tools" => "tool calls",
            "elapsed" => "time the current turn has run",
            "clock" => "current time",
            "session" => "session name",
            "loop" => "/loop progress",
            "allowance" => "allowance warning when nearly used up",
            "quota" => "every allowance window, e.g. 5h 32% · weekly 10%",
            "activity" => "working animation",
            "update" => "new version notice, when there is room",
            "version" => "current version",
            "jobs" => "background shell jobs, at the right edge",
            _ => "",
        }
        .into(),
        Msg::FooterColorsMenu => "Status bar colours · ↑/↓ move · Enter choose a colour\nCtrl+D restore all defaults · Esc back".into(),
        Msg::FooterColorPick { field } => format!("Colour for {field} · ↑/↓ move · Enter choose · Esc back").into(),
        Msg::FooterSeparator => "separator".into(),
        Msg::FooterColorAuto => "auto (the field's own colour)".into(),
        Msg::FooterColorCustom => "custom… (0-255 or #rrggbb)".into(),
        Msg::FooterColorCustomPrompt => "Type 0-255 or #rrggbb · Enter confirm · Esc back".into(),
        Msg::FooterColorInvalid { value } => format!("Not a colour: {value} (use 0-255 or #rrggbb)").into(),
        Msg::KeybindingsCapture => "Press a shortcut… Esc cancels; Tab types its name.\nF1–F24, Alt+J, etc. supported; conflicts are reported.\nIf the IDE intercepts it, release the IDE shortcut or use manual entry.".into(),
        Msg::KeybindingsConfirm { key } => format!("Detected: {key} · Enter saves · Esc cancels").into(),
        Msg::KeybindingsManual => "Type names separated by commas (f3, alt+j)\nF1–F24, Alt+J, etc. supported; conflicts are reported.\nEnter saves · Esc cancels · Ctrl+U clears".into(),
        Msg::KeybindingsEmpty => "No newline chords; backslash + Enter still inserts a newline".into(),
        Msg::KeybindingsError { error } => format!("Shortcut unchanged: {error}").into(),
        Msg::KeysHelpWithNewline { keys } => en(Msg::KeysHelp).replace("Shift+Enter / Ctrl+J", keys).into(),
        Msg::KeysHelp => r#"
  Keyboard shortcuts

  ── Prefixes ──
    /                               pick a command
    @                               mention a file, a folder or an earlier session, anywhere in the message
    $                               pick a skill
    !                               run a shell command here, yourself

  ── Input ──
    Enter                           send the message
    Shift+Enter / Ctrl+J            insert a new line
    Ctrl+W / Ctrl+Backspace         delete the previous word (Option+Backspace on Mac)
    Ctrl+D                          delete forward; when idle and empty, press twice to quit
    Ctrl+B / Ctrl+F                 move one character left / right
    Ctrl+Left / Ctrl+Right          move one word left / right (also Alt+Left / Alt+Right, Alt+B / Alt+F)
    Ctrl+A / Ctrl+E                 start / end of the current line
    Ctrl+U / Ctrl+K                 delete to line start / end
    Ctrl+Z                          suspend to the shell, fg to return (not on Windows)
    Up / Down                       Move the caret or recall history at the boundary; scroll when the browser terminal owns the mouse (at the boundary in HiShell)
    Ctrl+P / Ctrl+N                 previous / next input history (use these in browser terminals and HiShell when arrows scroll)
    click the composer              put the caret where you clicked
    Ctrl+R                          search what you have typed in this project before; type to narrow, ctrl-r again for older, enter takes it, esc gives your draft back

  ── During a turn ──
    Esc                             stop the turn and return queued messages
    Ctrl+C                          clear input; stop the turn only when input is empty
    Ctrl+X                          stop the turn and send what was queued right away

  ── Idle ──
    Esc Esc                         clear the composer; twice more on an empty one opens rewind
    Ctrl+C                          clear input; on an empty composer, press twice to quit

  ── Reading & display ──
    PgUp / PgDn                     page through the conversation
    /read                           read conversation and tool output; Esc returns
    Mouse wheel                     scroll the conversation
    drag                            select and copy
    Esc                             drop the selection
    click a fold                    open or fold that thought / tool call
    Ctrl+O / Alt+R                  reasoning: show / hide received content, including live updates
    Ctrl+T                          tool output: all / one summary each / summarised in groups, cycles (the opening step opens answered approvals too)
    Ctrl+L                          redraw the screen
    Ctrl+G / /mouse                 hand the mouse back to the terminal (use its own selection; wheel/↑↓ then scroll)

  ── Modes & injections ──
    Shift+Tab                       step to the next execution mode (plan / ask / edits / auto; with no completion menu up; ui.mode_switch_key=tab in /config moves it to Tab, leaving Tab for completion)
    /showinject [name]              injected context (hidden by default; all of them with no name, `all` includes peers' reports)

  tip: type /help for the full slash-command list.
"#.into(),
        Msg::ToolOutputUnknown { what } => format!("there is no `{what}` shape for tool output; it takes full (all of it) / head (20 lines each end) / each (one summary each) / group (summarised in groups)").into(),
        Msg::InjectionUnknown { what, names } => format!("there is no `{what}` injection; it takes {names} or all").into(),
        Msg::CopyNoSuchBlock { quote, count, asked } => {
            let what = if quote { "quote" } else { "code block" };
            match count {
                1 => format!("there is only 1 {what}; there is no {what} {asked}").into(),
                n => format!("there are only {n} {what}s; there is no {what} {asked}").into(),
            }
        }
        Msg::CopyNoBlocks { quote: false } => "there is no code block in the last reply; /copy msg copies the whole reply".into(),
        Msg::CopyNoBlocks { quote: true } => "there is no quote in the last reply; /copy msg copies the whole reply".into(),
        Msg::CopyNothingYet => "there is no reply to copy yet".into(),
        Msg::CopyUsage => "usage: /copy copies the reply, or lists its parts to pick from · /copy msg copies the whole reply · /copy code [N|all] a code block · /copy quote [N|all] a quote".into(),
        Msg::CopiedReply { lines, chars } => format!("copied the whole reply ({lines} lines, {chars} chars)").into(),
        Msg::CopiedReplyAlways { lines, chars } => format!("copied the whole reply ({lines} lines, {chars} chars); from now on /copy does this without asking — /config changes it back").into(),
        Msg::CopiedBlock { quote, n, lines, chars } => {
            let what = if quote { "quote" } else { "code block" };
            format!("copied {what} {n} ({lines} lines, {chars} chars)").into()
        }
        Msg::CopiedBlocks { quote, count, lines, chars } => {
            let what = if quote { "quote" } else { "code block" };
            match count {
                1 => format!("copied all 1 {what} ({lines} lines, {chars} chars)").into(),
                n => format!("copied all {n} {what}s ({lines} lines, {chars} chars)").into(),
            }
        }
        Msg::CopyPickTitle => "pick what to copy".into(),
        Msg::CopyPickReply => "Whole reply".into(),
        Msg::CopyPickReplySize { lines, chars } => match lines {
            1 => format!("{chars} chars · 1 line").into(),
            n => format!("{chars} chars · {n} lines").into(),
        },
        Msg::CopyPickCode { lang, lines } => {
            let lang = if lang.is_empty() { "code" } else { lang };
            match lines {
                1 => format!("{lang} · 1 line").into(),
                n => format!("{lang} · {n} lines").into(),
            }
        }
        Msg::CopyPickQuote { lines: 1 } => "quote · 1 line".into(),
        Msg::CopyPickQuote { lines } => format!("quote · {lines} lines").into(),
        Msg::CopyPickAlways => "Always copy the whole reply".into(),
        Msg::CopyPickAlwaysAbout => "skips this list from now on; /config brings it back".into(),
        Msg::CopyPickLegend => "↑↓ select · enter copies · type to filter · esc closes".into(),
        Msg::SaveNothingYet => "there is nothing in this conversation to save yet".into(),
        Msg::SavedTo { path } => format!("saved to {path}").into(),
        Msg::SaveWouldOverwrite { path } => format!("{path} already exists and is not a .md — pick another name, or remove it first").into(),
        Msg::SaveFailed { error } => format!("could not save: {error}").into(),
        // Keep the footer compact; window explanations belong in /usage.
        Msg::AllowanceNear { label: _, percent } =>
            format!("Quota used {percent}%").into(),
        Msg::AllowanceNearWithReset {
            label: _,
            percent,
            resets_at,
        } => format!("Quota used {percent}% · resets {resets_at}").into(),
        Msg::AllowanceNearWithCountdown {
            label: _,
            percent,
            duration,
        } => format!("Quota used {percent}% · resets in {duration}").into(),
        Msg::AllowanceExhaustedOpenRouter { label } => {
            format!("{label} allowance used up — type /openrouter to connect OpenRouter's free models").into()
        }
        Msg::ViewNotText { path } => format!("{path} is not a text file").into(),
        Msg::ViewTooBig { mb } => format!("first {mb} MB").into(),
        Msg::ViewOnlyFirstLines { lines } => format!("first {lines} lines").into(),
        Msg::ViewLongLinesCut { lines } => match lines {
            1 => "1 long line cut".into(),
            n => format!("{n} long lines cut").into(),
        },

        // ── the conversation's own commands (`commands.rs`) ──
        Msg::LookWhichSession => "switch to which session?".into(),
        Msg::CancelledTurn => "the turn was stopped".into(),
        Msg::CancelledTurnAndMembers { members } => format!("the turn was stopped, and so were {members} members' ").into(),
        Msg::NoCompaction => "this agent has no compaction policy".into(),
        Msg::ContextCounts { turn, messages, facts } => match (turn, messages, facts) {
            (1, 1, 1) => "1 turn · 1 message the model can see · 1 fact".into(),
            (1, 1, n) => format!("1 turn · 1 message the model can see · {n} facts").into(),
            (1, n, 1) => format!("1 turn · {n} messages the model can see · 1 fact").into(),
            (1, n, m) => format!("1 turn · {n} messages the model can see · {m} facts").into(),
            (t, 1, 1) => format!("{t} turns · 1 message the model can see · 1 fact").into(),
            (t, 1, n) => format!("{t} turns · 1 message the model can see · {n} facts").into(),
            (t, n, 1) => format!("{t} turns · {n} messages the model can see · 1 fact").into(),
            (t, n, m) => format!("{t} turns · {n} messages the model can see · {m} facts").into(),
        },
        Msg::NothingSaidYet => "nothing has been said yet".into(),
        Msg::NoRoster => "this screen has no agent roster: the launcher provided no `tui-team-roster`".into(),
        Msg::AgentsLead => "main · this session itself".into(),
        Msg::AgentsStopped { name } => format!("{name} · stopped; its log is still here").into(),
        Msg::AgentsTaskChild { label } => format!("task · {label}").into(),
        Msg::AgentsNoneYet => "there is no other agent under this session yet".into(),
        Msg::AgentsPickerHint => "read which one · enter switches to it".into(),
        Msg::SessionNeedsNewerVersion { id } => format!("a newer version is needed to open it · {id}").into(),
        Msg::SessionTurnsWhenWhere { turns, when, dir } => match turns {
            1 => format!("1 turn · {when} · {dir}").into(),
            n => format!("{n} turns · {when} · {dir}").into(),
        },
        Msg::SessionTurnsWhen { turns, when } => match turns {
            1 => format!("1 turn · {when}").into(),
            n => format!("{n} turns · {when}").into(),
        },
        Msg::ResumeNoOthers => "No other session was listed for this project.".into(),
        Msg::ResumeAllProjects => "All projects".into(),
        Msg::ResumeThisProject => "This project".into(),
        Msg::ResumeLoadingAll => "Loading all projects…".into(),
        Msg::ResumeNoneAll => "No other sessions found across projects.".into(),
        Msg::ResumeHistoryElsewhere => "No other session here. Other projects have history.".into(),
        Msg::ResumeScanIssue => "Some conversations could not be listed.".into(),
        Msg::ResumePickerHint => "back to which session · enter opens it · ctrl+d throws it away (press twice)".into(),

        // ── background sessions ──
        Msg::CmdAboutBg => "background sessions: bare, keep this one running in the background; with a task, start a new one on it; or list, switch to or drop them".into(),
        Msg::CmdTakesBg => "[<task> | list | <N> | drop <N>]".into(),
        Msg::CmdAboutReview => "have the current changes reviewed in a session of their own — it runs in the background, so this conversation keeps going".into(),
        Msg::CmdTakesReview => "[deep | deep+verify] [staged | <base>] [what to look at]".into(),
        Msg::ReviewWhatUncommitted => "reviewing the uncommitted changes".into(),
        Msg::ReviewWhatStaged => "reviewing the staged changes".into(),
        Msg::ReviewWhatRange { base } => format!("reviewing the commits after {base}").into(),
        // No promise of an item-by-item pass here: the delivery carries content
        // only, and what to do with it is that conversation's to decide (see
        // `Msg::BackgroundResult`).
        Msg::ReviewStarted { what, files } => match files {
            Some(files) => format!(
                "I started {what} in the background — {files} files change in this scope."
            )
            .into(),
            None => format!("I started {what} in the background.").into(),
        },
        Msg::BgUsage => "usage: /bg · /bg <task> · /bg list · /bg <N> · /bg drop <N> (/bg is /background)".into(),
        Msg::BgNoSuchSlot { slot, count } => format!("there is no background session #{slot} ({count} in all)").into(),
        Msg::BgMoved { slot } => format!("the conversation keeps running as background #{slot}; this is a new one").into(),
        Msg::BgStarted { slot } => format!("background #{slot} is on it").into(),
        Msg::BgStartedWhat { slot, what } => format!("background [{slot}] is on it: {what}").into(),
        Msg::BgDropped { slot } => format!("background #{slot} is gone").into(),
        Msg::BgTold { title } => format!("sent to “{title}”").into(),
        Msg::BgNoPanel => "this screen has no background panel".into(),
        Msg::BgPanelMoved => "Your conversation moved to the background — enter opens it · esc returns to it · ctrl+c twice quits".into(),
        Msg::BgPanelLooking => "Background sessions — enter opens one · esc returns here · ctrl+c twice quits".into(),
        Msg::BgGroupNeedsInput => "Needs input".into(),
        Msg::BgGroupWorking => "Working".into(),
        Msg::BgGroupCompleted => "Completed".into(),
        Msg::BgPanelEmpty => "no session in the background yet".into(),
        Msg::BgPlaceholder => "describe a task for a new session".into(),
        Msg::BgReplyTo { title } => format!("reply to “{title}”").into(),
        Msg::BgLegend => "enter to return · space to reply · ctrl+d twice to delete · ? for shortcuts".into(),
        Msg::BgDropArmed => "ctrl+d once more to drop it (a running one is cancelled first)".into(),
        Msg::BgKeys => "↑↓ select · enter opens · esc goes back · ← puts the panel away · space replies to the selected one · ctrl+d twice deletes (a running one is cancelled) · type a task and enter to start a new background session".into(),
        Msg::BgNothingSaid => "(nothing said yet)".into(),
        Msg::BgRefusedWhileSharing => "this conversation is being shared — stop sharing before switching sessions".into(),
        Msg::BgRefusedWhileAsking => "it is waiting for your answer — answer it first".into(),
        Msg::BgRefusedWhileReconfiguring => "the model is being switched — try again in a moment".into(),
        Msg::BgQuitQuestion { count } => format!("{count} background sessions are still running — quitting stops them (they are saved; /resume brings them back)").into(),
        Msg::BgReplyWaiting => "this session is waiting for your answer — press Enter to open it".into(),
        Msg::BgQuitConfirm => "quit and stop them".into(),
        Msg::BgQuitStay => "stay".into(),
        Msg::BgWaitingTip { slot, title } => format!("background [{slot}] {title} is waiting for your answer · /bg {slot} opens it").into(),
        Msg::BgAnswerStale => "that background session is no longer waiting on this question".into(),
        Msg::BgAnswerGone => "that session is no longer in the background — the answer was not delivered".into(),
        Msg::BgAnswerUndelivered => "that background session has stopped — the answer was not delivered".into(),
        Msg::BgAsker { slot, title } => format!("background [{slot}] {title} is asking").into(),
        Msg::BgQuestionUnanswerable => "this screen cannot draw that background question — it was answered as a refusal".into(),
        Msg::BgFailedTip { slot, title } => format!("background [{slot}] {title} stopped without finishing · /bg {slot} shows where").into(),
        Msg::BgSlotsFull { most } => format!("{most} sessions are already in the background — drop one first (/bg drop <N>)").into(),

        // ── background jobs (`/work`: the shell commands the agent started) ──
        Msg::CmdAboutWork => "background jobs: the shell commands the agent started — list them, look at one, or drop it".into(),
        Msg::CmdTakesWork => "[see <bg-N> | drop <bg-N>]".into(),
        Msg::WorkUsage => "usage: /work · /work see <bg-N> · /work drop <bg-N>".into(),
        Msg::WorkEmpty => "no background jobs to show".into(),
        Msg::WorkRunningStatus { count: 1 } => "1 background job running · /work".into(),
        Msg::WorkRunningStatus { count } => format!("{count} background jobs running · /work").into(),
        Msg::WorkStateRunning => "running".into(),
        Msg::WorkStateExited { code } => format!("exited ({code})").into(),
        Msg::WorkStateKilled => "stopped".into(),
        Msg::WorkStateUnknown => "in a state this build does not know".into(),
        Msg::WorkLeftRunning => "(the shell exited, but what it started is still running)".into(),
        Msg::WorkDetail { job_id, command, state, started } => format!("{job_id} · {state} · started {started}\n{command}").into(),
        Msg::WorkDetailUntimed { job_id, command, state } => format!("{job_id} · {state}\n{command}").into(),
        Msg::WorkDropped { job_id } => format!("{job_id} dropped — its process tree was told to stop").into(),
        Msg::WorkDroppedAlreadyFinished { job_id } => format!("{job_id} dropped — no signal could be delivered to it").into(),
        Msg::WorkNoSuchJob { job_id } => format!("there is no background job '{job_id}'").into(),
        Msg::WorkKept { job_id } => format!(
            "{job_id} was kept — the host could not safely signal it, so it is still on the /work list and its process tree may still be running"
        )
        .into(),

        // Content only, no instruction: the sentence that used to follow was a
        // decision made on the conversation's behalf, spoken in the person's own
        // voice. Whether to go through it now is that conversation's to make.
        Msg::BackgroundIncomplete { reason, partial } => format!("Background task incomplete ({reason}). Partial output below is not a successful conclusion:\n\n{partial}").into(),
        Msg::BackgroundNoConclusion => "The background task ended without a conclusion.".into(),
        Msg::BackgroundResult { title, answer } =>
            format!("“{title}” is back from the background. Its result:\n\n{answer}").into(),

        // ── reasoning effort, undo and rewind (`commands.rs`) ──
        Msg::EffortAbout => "this session's reasoning effort".into(),
        Msg::EffortDefaultAbout => "leave it to the endpoint (auto works too)".into(),
        Msg::EffortPickerTitle { level } => format!("reasoning effort · now {level} · enter changes it").into(),
        Msg::EffortPickerTitleDefault => "reasoning effort · left to the endpoint · enter changes it".into(),
        Msg::EffortUnknown { wanted, levels } => format!("no such effort `{wanted}`; it takes {levels}, default").into(),
        Msg::EffortSet { wanted } => format!("reasoning effort → {wanted}").into(),
        Msg::EffortCurrent { now, levels } => {
            format!("reasoning effort · now {now} · pick one: {levels}").into()
        }
        Msg::EffortPickAfterModel { model } => {
            format!("switched to {model}; pick a reasoning effort (esc keeps the default)").into()
        }
        Msg::UndoLeadOnly => "undo is the lead's: switch back to the lead first".into(),
        Msg::NotATurnNumber { what } => format!("`{what}` is not a turn number").into(),
        Msg::RewindScopeUnknown { what } => format!("`{what}` is not a scope; it takes conversation, code or both").into(),
        Msg::RewindOtherEditsTyped { files, again } => format!("these files may hold changes you made by hand, and going back undoes those too:\n{files}\nNothing was touched yet. To go back all the same, type: {again}").into(),
        Msg::RewindTypedConfirm { typed } => format!("/rewind {typed} confirm").into(),
        Msg::RewindNothingToConfirm { typed } => format!("there is no list to confirm, and nothing changed. Type /rewind {typed} without `confirm` first: it lists the changes made by hand that would go too, or goes back at once if there are none").into(),
        Msg::RewindTypedAstray { what } => format!("`{what}` means nothing here, and nothing went back. Type: /rewind <turn> conversation|code|both, with `confirm` as the last word to confirm").into(),
        Msg::RewindRestored { files } => format!("{files} files restored").into(),

        // ── model, mode and working directory (`commands.rs`) ──
        Msg::ModelOnlyCurrent { current } => format!("current model: {current}; there is no other to pick").into(),
        Msg::ModelNoneConfigured => "no model is configured to pick from".into(),
        Msg::ModelPickerHint => "switch to which model · enter switches".into(),
        Msg::ModelSet { wanted } => format!("model → {wanted}").into(),
        Msg::ModeWhatEachDoes => "plan looks without touching · ask edits ordinary files in the workspace and temp dir directly, asks before sensitive files, changes elsewhere and risky commands · edits edits any ordinary file directly, asks before sensitive files and risky commands · auto asks nothing, sensitive files included; only scheduled-task changes still need confirmation by default\nMode model bindings: /config, search modes.".into(),
        Msg::ModeUnknown { what } => format!("`{what}` is not a mode; it takes plan, ask, edits or auto").into(),
        Msg::AutoEnabled => "Auto is on for this session. Routine tool calls in this project are approved automatically until you leave Auto.".into(),
        Msg::ModeSet { mode } => format!("now on {mode}").into(),
        Msg::CdUpOneLevel => "up one level".into(),
        Msg::CdStepInto => "step into it".into(),
        Msg::CdStayHere => "work right here".into(),
        Msg::CdPickerHint { here } => format!("work in which directory · now in {here}").into(),
        Msg::CdMovedNewSession { directory, session } => format!("working in {directory} now · new session {session}").into(),
        Msg::CdMoved { directory } => format!("working in {directory} now").into(),

        // ── what changed, the language, and what is left on the account (`commands.rs`) ──
        Msg::DiffNoChangeIn { what } => format!("{what} has no changes").into(),
        Msg::DiffNothingChanged => "this session has not changed a file in the workspace yet".into(),
        Msg::DiffBinary => "binary".into(),
        Msg::NoLanguageSetting => "The language cannot be changed here".into(),
        Msg::LanguageNow { value, accepts } => format!("language: {value} · it takes {accepts} · `/language <value>` changes it").into(),
        Msg::LanguageSet { wanted, applies } => format!("language: {wanted} (applies {applies})").into(),
        Msg::UsageNotCounted => "No usage allowance is available here".into(),
        Msg::UsageCallLimit { n } => format!(" · {n} calls at most").into(),

        // ── running on its own, where the session stands, and who is signed in (`commands.rs`) ──
        Msg::AutonomyIdle => "it is not running on its own".into(),
        Msg::AutonomyGoal { what } => format!("goal: {what}").into(),
        Msg::AutonomyLoop { what } => format!("loop: {what}").into(),
        Msg::AutonomyRoundOf { round, of } => format!("round {round}/{of}").into(),
        Msg::AutonomyRound { round } => format!("round {round}").into(),
        Msg::AutonomyLine { what, rounds, took } => format!("{what} · {rounds} · {took} so far").into(),
        Msg::AutonomyHeld { line, why } => format!("{line} · held: {why}").into(),
        Msg::StatusNoModel => "no model mounted".into(),
        Msg::StatusEffortDefault => "the endpoint's default".into(),
        Msg::StatusSessionLine { session } => format!("session {session}").into(),
        Msg::StatusModelLine { model, effort } => format!("model {model} · reasoning effort {effort}").into(),
        Msg::StatusWhereLine { where_ } => format!("in {where_}").into(),
        Msg::StatusAutonomyLine { what, round, took } => format!("running on its own: {what} · round {round} · {took} so far").into(),
        Msg::VisionFailedBecause { reason } => {
            format!("the picture was not recognised: {reason}").into()
        }
        Msg::RuntimeStopped => crate::product::t_with(crate::Locale::En, crate::product::Msg::WebCodingRuntimeStopped),
        Msg::ReasoningNotKept { error } => format!("Applied for this session, but could not save the preference; it will revert after restart: {error}").into(),
        Msg::ModelNotKept { error } => {
            format!("but it was not written down; the next start will use the old one: {error}").into()
        }
        Msg::RefusedStaleQuestion => "that question is no longer waiting for an answer".into(),
        Msg::RefusedNotRunning => "there is no turn running to act on".into(),
        Msg::RefusedUnavailable => {
            "this session cannot accept the message; fix the problem above and send it again, or start a new one with /session".into()
        }
        Msg::RefusedUnsupported => "That command cannot be used here".into(),
        Msg::CostNothingYet => "this conversation has not spent any tokens yet".into(),
        Msg::CostTokens { prompt, completion, cached, rate, total } => format!(
            "  sent {prompt} · back {completion} · {total} in all\n  of the sent, {cached} hit the cache ({rate}%)"
        )
        .into(),
        Msg::CostUnattributed { tokens } => {
            format!("not attributable to any one model: {tokens}").into()
        }
        Msg::ShellTimedOut { secs } => format!("(still going after {secs}s — stopped)").into(),
        Msg::ShellFailed { code } => format!("(exit {code})").into(),
        Msg::ShellContextHeading => "Previously run locally".into(),
        Msg::ShellWorkingDir { dir } => format!("Working directory: {dir}").into(),
        Msg::ShellSaidNothing => "(completed with no output)".into(),
        Msg::CompactionInterrupted => {
            "the compaction was interrupted — the context is as long as it was".into()
        }
        Msg::GoalMet { condition } => format!("goal met: {condition}").into(),
        Msg::GoalGaveUp { condition } => {
            format!("the goal stopped without being able to tell whether it was met: {condition}")
                .into()
        }
        Msg::WhoAmIUnnamed => "Signed in; the account name is not available".into(),
        Msg::WhoAmIStoredAt { path } => format!("kept in {path}").into(),
        Msg::WhoAmINobody => "nobody is signed in; this configuration uses its own credentials".into(),
        Msg::ThinkingNow { value } => format!("thinking: {value}; /think on or /think off changes it").into(),
        Msg::NoThinkingSwitch => "Thinking cannot be switched here".into(),
        Msg::NotOnOrOff { what } => format!("`{what}` is not on or off").into(),
        Msg::ThinkingSet { value } => format!("thinking: {value}").into(),
        Msg::RenameNeedsName => "it needs a name: /rename <name>".into(),
        Msg::RenamedTo { title } => format!("this session is now called “{title}”").into(),
        Msg::Retitled { title } => format!("named this session “{title}” from what it turned out to be about").into(),
        Msg::RetitleFailed => "No usable prompt or title generation failed. The title is unchanged. Retry /retitle or use /rename <name>.".into(),
        Msg::RetitleStale => "The session, conversation or title changed. The generated title was not applied.".into(),
        Msg::RetitleTakesNoArgs => "/retitle takes no name: it derives one from the conversation — use /rename <name> to type your own".into(),

        // ── MCP servers, reloading and signing in (`commands.rs`) ──
        Msg::McpNoneConfigured => "no MCP server is configured".into(),
        Msg::McpUntrusted => "not trusted yet — not started".into(),
        Msg::McpNeedsAuthentication => "needs authentication".into(),
        Msg::McpFailed { message } => format!("failed: {message}").into(),
        Msg::McpDisabled => "disabled in its config file".into(),
        Msg::McpUnknownState => "unknown".into(),
        Msg::McpWithdrawn => "every MCP tool was withdrawn".into(),
        Msg::McpNeedsServerName => "Usage: /mcp tools <server>\nExample: /mcp tools filesystem".into(),
        Msg::McpServerHasNoTools { server, state } => {
            format!("{server} mounted no tools (state: {state})").into()
        }
        Msg::McpUnknownSubcommand { what } => format!("`/mcp {what}` is not one of them; /mcp help lists them all").into(),
        Msg::McpHelp => "/mcp usage:\n  \
             /mcp                     the MCP server panel (state, enable/disable, sign in)\n  \
             /mcp reload              read the MCP configuration again and reconnect\n  \
             /mcp tools <server>      the tools one server mounted\n  \
             /mcp trust               trust this project's MCP servers\n  \
             /mcp untrust             stop trusting this project's MCP servers\n  \
             /mcp login <server>      that server's page, to sign in with OAuth in the browser\n  \
             /mcp logout <server>     sign out of OAuth\n  \
             /mcp withdraw            take every MCP tool away at once\n  \
             /mcp help                this help".into(),
        Msg::McpServersHeader => "MCP servers:".into(),
        Msg::McpBlockedTrustHint { count } => format!(
            "{count} project MCP server(s) not trusted yet, so not started. Run /mcp trust to trust and start them."
        )
        .into(),
        Msg::McpToolsHeader { server } => format!("{server}'s tools:").into(),
        Msg::McpUnknownServer { name, available } => {
            format!("No MCP server called '{name}' — there is: {available}").into()
        }
        Msg::McpProjectTrusted => "This project is trusted — reconnecting MCP.".into(),
        Msg::McpProjectUntrusted => "This project is no longer trusted; its MCP tools were taken off.".into(),
        Msg::McpProjectNotTrusted => "This project is not trusted; there is nothing to revoke.".into(),
        Msg::McpLoginUsage => "Usage: /mcp login <server>\nExample: /mcp login github".into(),
        Msg::McpLogoutUsage => "Usage: /mcp logout <server>\nExample: /mcp logout github".into(),
        Msg::McpLoggedOut { server } => format!(
            "Signed out of MCP server '{server}': its stored OAuth token was removed (if there was one); reloading MCP."
        )
        .into(),
        Msg::Reloaded => "Reload complete. See /status for loaded instruction sources; a lightweight skill reload keeps instruction text unchanged.".into(),
        Msg::SignedOutHint => "Signed out of AtomGit. /model to switch models · /login to sign in · /provider to configure providers".into(),
        Msg::SignedOut => "Signed out.".into(),
        Msg::SignedIn => "signed in".into(),

        // ── the MCP panel (`mcp.rs`, `modules/mcp.rs`) ──
        Msg::McpPanelTitle => "Manage MCP servers".into(),
        Msg::McpPanelServers { n } => format!("{n} servers").into(),
        Msg::McpPanelEmpty => "No MCP servers configured".into(),
        Msg::McpPanelNoMatch => "no configured server matches".into(),
        Msg::McpPanelUnavailable => "this build has no MCP panel".into(),
        Msg::McpDetailPending => "Fetching details…".into(),
        // Where a server came from: the product's `/help` names the same two
        // places in its source column, so these read its words instead of
        // writing them a second time (`tests/tables.rs`).
        Msg::McpGroupGlobal => {
            crate::product::t_with(crate::Locale::En, crate::product::Msg::HelpSourceGlobal)
        }
        Msg::McpGroupProject => {
            crate::product::t_with(crate::Locale::En, crate::product::Msg::HelpSourceProject)
        }
        Msg::McpGroupDriver => "Supplied by the client".into(),
        Msg::McpLabelState => "Status".into(),
        Msg::McpLabelAuth => "Auth".into(),
        Msg::McpLabelEndpoint => "Endpoint".into(),
        Msg::McpLabelSource => "Config location".into(),
        Msg::McpLabelTools { n } => format!("{n} tools").into(),
        Msg::McpAuthNone => "Not required".into(),
        Msg::McpAuthAuthenticated => "authenticated".into(),
        Msg::McpAuthNotAuthenticated => "not authenticated".into(),
        Msg::McpActionTrust => "Trust this project".into(),
        Msg::McpActionUntrust => "Untrust".into(),
        Msg::McpActionLogin => "Authenticate".into(),
        Msg::McpActionLogout => "Sign out".into(),
        Msg::McpActionReconnect => "Reconnect".into(),
        Msg::McpActionEnable => "Enable".into(),
        Msg::McpPauseAll => "Pause all".into(),
        Msg::McpResumeAll => "Resume".into(),
        Msg::McpSessionPaused => "MCP paused (this session)".into(),
        Msg::McpSessionEnabled => "MCP enabled (this session)".into(),
        Msg::McpActionDisable => "Disable".into(),
        Msg::McpRefreshTimeout => "MCP status refresh timed out; press Ctrl+R to retry".into(),
        Msg::McpLegendList => "↑/↓ move · Enter details · Esc close · Ctrl+R refresh".into(),
        Msg::McpLegendDetail => "↑/↓ move · Enter run · Esc back · Ctrl+R refresh".into(),
        Msg::McpLegendBusy => "Esc cancel".into(),
        Msg::McpLegendBusyHide => "Esc hide".into(),
        Msg::McpLegendCancelling => "cancelling… · Esc hide".into(),
        Msg::McpSignInCancelled => "sign-in cancelled".into(),

        // ── the toolbox and the plugins (`commands.rs`) ──
        Msg::CmdTakesToolbox => "[off <name or mcp__server__*> | on <the same>]".into(),
        Msg::CmdAboutToolbox => "the toolbox: with no argument it opens the panel (what there is, and switching it); with one it switches directly".into(),
        Msg::NoToolCatalog => "this screen has no tool catalogue: the launcher provided no `tui-tools`".into(),
        Msg::ToolboxUnknownVerb { what } => format!("no such word `{what}` — there is `off` and `on`").into(),
        Msg::ToolboxNeedsPattern { verb } => format!("`{verb}` needs a name or a pattern, e.g. `mcp__github__*`").into(),
        Msg::ToolboxNothingMoved { pattern } => format!("no tool moved — either `{pattern}` matched nothing, or what it matched is excluded by the config").into(),
        Msg::ToolboxPutBack { names } => format!("put back: {names}").into(),
        Msg::ToolboxTurnedOff { names } => format!("turned off: {names}").into(),
        Msg::ToolboxNameJoiner => ", ".into(),
        Msg::CmdTakesPlugin => "[list | install <name> | uninstall <name> | update <name> | trust <name> | untrust <name> | marketplace …]".into(),
        Msg::CmdAboutPlugin => "plugins: with no argument it opens the panel (install, remove, add a marketplace); with one it does it directly".into(),
        Msg::PluginNoSuch { typed } => format!("there is no plugin called {typed}").into(),
        Msg::PluginAmbiguous { name, lines } => format!("there are several called {name}; say which one:\n{lines}").into(),
        Msg::NoPluginPort => "this screen has no plugins: the launcher provided no `tui-plugins`".into(),
        Msg::NoMcpPort => "this screen has no MCP port: the launcher provided no `tui-mcp`".into(),
        Msg::CmdTakesSetup => "[check|install <id>|cancel|automations|--force]".into(),
        Msg::CmdAboutSetup => "check project capabilities and review optional tool setup".into(),
        Msg::NoSetupPort => "this screen installs no seeds: the launcher provided no `tui-setup`, so there is nothing to unseal".into(),
        Msg::SetupJobDidNotStart { error } => format!("the seed installation did not start: {error}").into(),
        Msg::SetupFailed { error } => format!("installing the seeds failed: {error}").into(),
        Msg::SetupInstalling => "installing the seed files…".into(),
        Msg::SetupCapabilities => "Project capabilities".into(),
        Msg::SetupAutomations => "Automation recommendations".into(),
        Msg::SetupConfirm => "Confirm".into(),
        Msg::SetupWorking => "Applying the confirmed setup plan… /setup cancel stops it.".into(),
        Msg::SetupUsage => "Use /setup [check|--force|cancel|automations], or /setup install <ast-grep|context7>".into(),
        Msg::SetupRunningSkill => "the seeds are in place — having the model look over this project…".into(),
        Msg::PluginNothingInstalled => "nothing is installed yet".into(),
        Msg::PluginInstalledList { lines } => format!("installed:\n{lines}").into(),
        Msg::PluginInstallWhich => "install which one? `/plugin install <name>`".into(),
        Msg::PluginAlreadyInstalled { id } => format!("{id} is already installed. To install it again, `/plugin uninstall {id}` first").into(),
        Msg::PluginInstalling { plugin, market } => format!("installing {plugin}@{market} …").into(),
        Msg::PluginUninstallWhich => "remove which one? `/plugin uninstall <name>`".into(),
        Msg::PluginNotInstalled { typed } => format!("no plugin called {typed} is installed").into(),
        Msg::PluginUninstalling { id } => format!("removing {id} …").into(),
        Msg::PluginUpdateWhich => "update which one? `/plugin update <name>`".into(),
        Msg::PluginUpdating { id } => format!("updating {id} …").into(),
        Msg::MarketNoneYet => "there is no marketplace yet".into(),
        Msg::MarketRow { name, source, plugins, installed } => format!("  {name}  {source}  {plugins} plugins, {installed} installed").into(),
        Msg::MarketList { lines } => format!("marketplaces on the list:\n{lines}").into(),
        Msg::MarketAddWhich => "add which one? `/plugin marketplace add <address>`".into(),
        Msg::MarketFetching { what } => format!("fetching {what} …").into(),
        Msg::MarketRemoveWhich => "remove which one? `/plugin marketplace remove <name>`".into(),
        Msg::MarketRemoving { what } => format!("removing marketplace {what} …").into(),
        Msg::MarketUpdateWhich => "update which one? `/plugin marketplace update <name>`".into(),
        Msg::MarketUpdating { what } => format!("updating marketplace {what} …").into(),
        Msg::MarketUnknownAction { what } => format!("`/plugin marketplace` has no {what}; there is list, add, remove, update").into(),
        Msg::PluginUnknownAction { what } => format!("`/plugin` has no {what}; there is list, install, uninstall, update, trust, untrust, marketplace, reload — or no argument at all, which opens the panel").into(),
        Msg::ReloadFailedAfter { said, why } => format!("{said}\nbut the session could not be reloaded, so what arrived takes effect at the next start: {why}").into(),
        Msg::MarkdownUser => "## Me".into(),
        Msg::MarkdownAssistant => "## The model".into(),

        // ── the settings panel and what it shows about usage (`modules/settings.rs`) ──
        Msg::SettingsNoMatch => "  no setting matches".into(),
        Msg::FestiveNewYear => "Happy New Year 2027".into(),
        Msg::FestiveSpring => "Happy Lunar New Year".into(),
        Msg::FestiveLantern => "  ".into(),
        Msg::SettingsAbove { above } => format!("{above} more above").into(),
        Msg::SettingsBelow { below, arrow } => format!("{below} more below {arrow}").into(),
        Msg::SettingsTitle => "Settings".into(),
        Msg::AskingHost => "Loading…".into(),
        Msg::UsageThisSession => "this session".into(),
        Msg::UsageContextBar { percent, used, window } => format!("context {percent}% used · {used} / {window}").into(),
        Msg::UsageModelNote { model } => format!("model {model}").into(),
        Msg::UsageAllowanceHead => "allowance".into(),
        Msg::UsageCallsUsedOfLimit { used, limit } => format!(" · {used} / {limit} calls").into(),
        Msg::UsageSpentPercent { percent, counted } => format!("{percent}% spent{counted}").into(),
        Msg::UsageWindowNotReported => "this window reported no usage".into(),
        Msg::UsageSpent => "spent".into(),
        Msg::UsageResetsAtNote { at } => format!("resets {at}").into(),
        Msg::UsagePlanHead { plan, state } => format!("{plan} · {state}").into(),
        Msg::UsagePlanTermPercent { percent } => format!("{percent}%").into(),

        // ── what this build is running as (`modules/settings.rs`) ──
        Msg::StatusRowVersion => "version".into(),
        Msg::StatusRowSession => "session".into(),
        Msg::StatusRowSessionId => "session id".into(),
        Msg::StatusRowDirectory => "directory".into(),
        Msg::StatusRowSignedIn => "signed in".into(),
        Msg::StatusRowPlan => "plan".into(),
        Msg::StatusRowUsage => "usage".into(),
        Msg::StatusNoAccount => "no account (it uses the credentials in the config)".into(),
        Msg::StatusWhoDetail { who, detail } => format!("{who} · {detail}").into(),
        Msg::StatusModelEffort { model, effort } => format!("{model} · reasoning effort {effort}").into(),
        Msg::StatusPlanExpires { at } => format!(" · expires {at}").into(),
        Msg::StatusPlanDaysLeft { remaining, total } => format!(" ({remaining}/{total} days left)").into(),
        Msg::StatusWindowSpent { percent } => format!("{percent}% of this window spent").into(),
        Msg::StatusWindowNotReported => "this window reported no usage".into(),
        Msg::StatusWindowResetsIn { duration } => format!(" · resets in {duration}").into(),
        Msg::McpTallyFailed { n } => format!("{n} cannot connect").into(),
        Msg::McpTallyUntrusted { n } => format!("{n} awaiting trust").into(),
        Msg::McpTallyNeedsAuthentication { n } => format!("{n} awaiting authentication").into(),
        Msg::McpTallyConnecting { n } => format!("{n} connecting").into(),
        Msg::McpTallyConnected { n } => format!("{n} connected").into(),
        Msg::McpTallyOff { n } => format!("{n} not connected").into(),
        Msg::McpTallyDisabled { n } => format!("{n} disabled").into(),
        Msg::StatsNotKept => "No usage statistics are kept here".into(),
        Msg::StatsUnknown { why } => format!("Could not fetch the figures: {why}").into(),

        // ── the account's figures (`modules/settings.rs`) ──
        Msg::StatsNoDaily => "there is no daily record".into(),
        Msg::StatsDailyHead => "used per day".into(),
        Msg::StatsNoModels => "there is no per-model record".into(),
        Msg::StatsRange { from, to } => format!("{from} to {to}").into(),
        Msg::StatsDays { n } => format!("{n} days").into(),
        Msg::StatsNoneInPeriod => "nothing was used in this period".into(),
        Msg::StatsColTokens => "tokens".into(),
        Msg::StatsColRequests => "requests".into(),
        Msg::StatsColShare => "share".into(),
        Msg::SettingUnset => "(unset)".into(),
        Msg::SettingHintToggle => "enter toggles".into(),
        Msg::SettingHintEdit => "enter edits".into(),
        Msg::SettingsNotFound => " not created (optional)".into(),
        Msg::SourceSameFileAs { label } => format!("the same file as {label}").into(),
        Msg::LegendSave => "save".into(),
        Msg::LegendCancel => "cancel".into(),
        Msg::LegendChangePage => "change page".into(),
        Msg::LegendPagesHere => "the pages here".into(),
        Msg::LegendPageKeys => "page keys".into(),
        Msg::LegendScroll => "scroll".into(),
        Msg::LegendClose => "close".into(),
        Msg::LegendPressAgainToReset => "press again to restore the default".into(),
        Msg::LegendAnyOtherKey => "any other key".into(),
        Msg::LegendSelect => "select".into(),
        Msg::LegendEdit => "change".into(),
        Msg::LegendRestoreDefault => "restore the default".into(),
        Msg::LegendClearSearch => "clear the search".into(),

        // ── the host loop: what it says while it works (`plugin.rs`) ──
        Msg::TurnNotStored { message } => format!("this turn could not be stored: {message}").into(),
        Msg::McpServerNotConfigured { server } => format!("no MCP server named {server} is configured").into(),
        Msg::McpSignInLost => "the sign-in ended without an answer".into(),
        Msg::McpSignedInReloadLater { server } => format!(
            "signed in to {server} and saved the token; a turn is running, so run /mcp reload when it ends to connect it"
        )
        .into(),
        Msg::McpLoginUrl { server, url } => {
            format!("Authenticating MCP server {server}. If the browser did not open, open this link:\n{url}").into()
        }
        Msg::McpSignInAsking { host } => format!("connecting to {host}…").into(),
        Msg::McpSignInWaiting => "waiting for the browser…".into(),
        Msg::MouseTakenBackAuto => "the terminal took the mouse back; it has been asked for again. If it happens again, ctrl-g switches by hand".into(),
        Msg::ScreenNotConnectedProviders => "the screen is not connected; providers cannot be changed".into(),
        Msg::NoProviderPort => "this screen has no providers: the launcher provided no `tui-providers`".into(),
        Msg::ProviderEdited { id } => format!("{id} changed").into(),
        Msg::ProviderProbePassed => "✓ Connection check passed".into(),
        Msg::ProviderProbeFailed => {
            "✗ Connection check failed — the reason and the fix are in the conversation".into()
        }
        Msg::ProviderAddedAddModel { id } => format!("{id} added — now give it a model").into(),
        Msg::ProviderAdded { id } => format!("{id} added").into(),
        Msg::ProviderDeletedWithModels { id } => format!("{id} removed, and the models under it").into(),
        Msg::ProviderDeleted { id } => format!("{id} removed").into(),
        Msg::ConfigWrittenReloadFailed { error } => format!("the config was written, but the session could not be reloaded: {error}").into(),
        Msg::ToolCatalogUnreadable { why } => format!("cannot read the tool catalogue: {why}").into(),
        Msg::ScreenNotConnectedTools => "the screen is not connected; tools cannot be switched".into(),
        Msg::SwitchFailed { why } => format!("it did not work: {why}").into(),
        Msg::ScreenNotConnectedPlugins => "the screen is not connected; plugins cannot be changed".into(),
        Msg::PluginJobCancelled => "no longer waiting. It will clean up after itself once it lands".into(),
        Msg::PluginInstallingAt { plugin, marketplace } => format!("installing {plugin}@{marketplace} …").into(),
        Msg::PluginUpdatingAt { plugin, marketplace } => format!("updating {plugin}@{marketplace} …").into(),
        Msg::PluginUninstallingAt { plugin, marketplace } => format!("removing {plugin}@{marketplace} …").into(),
        Msg::ReloadFailedAfterPlugin { why } => format!("but the session could not be reloaded, so what arrived takes effect at the next start: {why}").into(),
        Msg::ScreenNotConnectedSettings => "the screen is not connected; settings cannot be changed".into(),
        Msg::NoSettingsPort => "this screen has no settings: the launcher provided no `tui-settings`".into(),
        Msg::SettingWrittenReloadFailed { why } => format!("the setting was written, but reloading failed: {why}").into(),
        Msg::NowViewing { name } => format!("viewing {name}").into(),
        Msg::PolicyBlockedNoWayOut => "the policy boundary stopped this step and offered no way on this time".into(),
        Msg::PolicyQuestion => "policy stopped this step. What now?".into(),
        Msg::PolicyAsker => "policy".into(),
        Msg::NotDelivered { error } => format!("not delivered: {error}").into(),
        Msg::Compacted => "folded".into(),
        Msg::NothingWorthCompacting => "there is nothing worth folding yet".into(),
        Msg::CompactStopped => "Folding stopped; the conversation is unchanged".into(),
        Msg::CompactFailed { error } => format!("folding did not work: {error}").into(),
        Msg::ClipboardHasNoImage => "there is no image on the clipboard".into(),
        Msg::OpeningLink { url } => format!("opening {url} in the browser").into(),
        Msg::OpenLinkFailed { reason } => format!("could not open the link: {reason}").into(),
        Msg::ImagePreviewFailed { reason } => format!("could not open the image: {reason}").into(),
        Msg::NoOpener => "this front end cannot open files".into(),
        Msg::ToolImage { ordinal } => format!("Image {ordinal} · click to open").into(),
        Msg::ImageGone => "that image is no longer available".into(),
        Msg::ImageCorrupt => "the image data is corrupt".into(),
        Msg::MouseHandedBackArrowScroll => "Mouse handed to terminal · ↑/↓ scroll · Ctrl+P/N history · Ctrl+G take mouse".into(),
        Msg::MouseTaken => "mouse taken back · ctrl+g hands it to the terminal".into(),
        Msg::RawTop => "── atomcode · the whole conversation ──".into(),
        Msg::RawBottom => "── the whole conversation, above: select, scroll and search it with the terminal · any key returns to atomcode ──".into(),
        Msg::MouseHandedBack => "mouse handed back · ctrl+g take it · /raw select across screens · wheel scroll · ↑↓/ctrl+p/n history · ctrl+t open · ctrl+o thinking".into(),
        Msg::MouseDisabledByTmux => "tmux mouse is off · run tmux set -g mouse on to scroll here · not taken beside other panes, where scrolling may recall old input".into(),
        Msg::MouseHandedBackArrowScrollAtStart => "↑/↓ scroll · Ctrl+P / Ctrl+N history · Ctrl+R search\nTerminal keeps mouse for selection · Ctrl+G take mouse".into(),
        Msg::MouseUnreportedAtStart => "Input history: Ctrl+P previous · Ctrl+N next · Ctrl+R search\n/keys for all shortcuts · terminal keeps mouse; drag to select".into(),
        Msg::MouseUnreported => "this terminal reports no mouse, so it keeps it · drag to select · wheel scroll · Ctrl+P/N input history".into(),
        Msg::MouseHandedBackAtStart => "Mouse handed to terminal · drag to copy, right-click to paste · Ctrl+T expands/collapses tool output".into(),
        Msg::ReasoningNotReceived => "No reasoning received yet; incoming content will appear live.".into(),
        Msg::NoProviderPanel => "this screen has no provider panel: the launcher provided no `tui-panel-providers`".into(),
        Msg::NoPluginPanel => "this screen has no plugin panel: the launcher provided no `tui-panel-plugins`".into(),
        Msg::NoToolPanel => "this screen has no tool panel: the launcher provided no `tui-panel-tools`".into(),
        Msg::CopiedSelection => "the selection was copied".into(),
        Msg::MenuCopySelection => "copy the selection".into(),
        Msg::MenuCopySelectionAbout => "put the selected text on the clipboard".into(),
        Msg::MenuCopy => "Copy".into(),
        Msg::MenuCopyNothingAbout => "select text with a drag first".into(),
        Msg::MenuCopyAll => "copy all of it".into(),
        Msg::MenuCopyAllAbout => "put the composer on the clipboard".into(),
        Msg::MenuPaste => "paste".into(),
        Msg::MenuPasteAbout => "insert from the clipboard".into(),
        Msg::MenuNewline => "new line".into(),
        Msg::MenuNewlineAbout => "insert a line break at the caret (Ctrl+J)".into(),
        Msg::MenuClear => "clear".into(),
        Msg::MenuClearAbout => "throw away the draft and what is attached".into(),
        Msg::MenuSend => "send".into(),
        Msg::MenuSendAbout => "hand this one to the model".into(),
        Msg::SelectionHasNoText => "the selection has no text to copy".into(),
        Msg::NothingToCopy => "there is nothing to copy".into(),
        Msg::ClipboardHasNoTextShort => "there is no text on the clipboard".into(),
        Msg::ClipboardUnresponsive => "the app that owns the clipboard is not answering; copy again and retry".into(),
        Msg::ModelCannotSeeImages { model } => format!("the model in use, `{model}`, cannot see images: pasting one would only drop it when the message is sent, so it was not pasted.\nSwitch to a model that can see images first.").into(),
        Msg::ModelUnknownForImages => "what model this agent uses is not known yet, so an image has nowhere to go and was not pasted.".into(),

        // ── installing a plugin: where it goes and what each action does (`plugins.rs`) ──
        Msg::ScopeUserName => "this machine".into(),
        Msg::ScopeProjectName => "this project".into(),
        Msg::ScopeLocalName => "only me".into(),
        Msg::ScopeUserAbout => "into {user_dir}/plugins — every project has it".into(),
        Msg::ScopeProjectAbout => "into {project_dir}/plugins — it travels with the repository, so colleagues have it too".into(),
        Msg::ScopeLocalAbout => "into {project_dir}/plugins/local — not in git, so only you have it".into(),
        Msg::ScopeUserShort => "machine".into(),
        Msg::ScopeLocalShort => "me".into(),
        Msg::PluginTabAll => "all".into(),
        Msg::PluginTabInstalled => "installed".into(),
        Msg::PluginTabMarkets => "marketplaces".into(),
        Msg::PluginHookTrustedShort => "hooks trusted".into(),
        Msg::PluginHookUntrustedShort => "hooks not trusted".into(),
        Msg::PluginHookIncompatibleShort => "hooks incompatible".into(),
        Msg::PluginHooksIncompatible { id } => format!("Hooks from `{id}` are incompatible. Update or repair the plugin; run atomcode hooks list for details. Reauthorization cannot fix this.").into(),
        Msg::DshUserScope => "DSH bundles are installed in your user profile.".into(),
        Msg::DshUpdateWithVersion => "Install the desired version with /plugin install dsh:<package>@<version>.".into(),
        Msg::DshTrustAction => "trust package".into(),
        Msg::DshUntrustAction => "revoke package trust".into(),
        Msg::DshTrustAbout => "allow this version to run Node code. Its external changes persist after conversation rewind".into(),
        Msg::DshUntrustAbout => "revoke approval for this installed package".into(),
        Msg::DshTrusted => "package trusted".into(),
        Msg::DshUntrusted => "approval required".into(),
        Msg::DshBrowserInWebUi => "Check WebUI plugin settings for available browser views.".into(),
        Msg::DshRuntimeMissing => "Pinned DSH runtime unavailable. Run `atomcode plugin install-dsh-runtime`.".into(),
        Msg::DshUnavailable => "package unavailable".into(),
        Msg::PluginActionTrust => "trust hooks".into(),
        Msg::PluginActionUntrust => "untrust hooks".into(),
        Msg::PluginActionTrustAbout => "allow this plugin's current hook commands to run".into(),
        Msg::PluginActionUntrustAbout => "stop this plugin's hook commands from running".into(),
        Msg::PluginActionUpdateAbout => "fetch it from the marketplace again: the old one out, the new one in".into(),
        Msg::PluginActionUninstallAbout => "take it away, and the skills and hooks it brought with it".into(),
        Msg::PluginTrustWhich => "which plugin? `/plugin trust <name>`".into(),
        Msg::PluginUntrustWhich => "which plugin? `/plugin untrust <name>`".into(),
        Msg::PluginHasNoHooks { id } => format!("plugin `{id}` has no hooks").into(),
        Msg::PluginHooksTrusted { id, count } => format!("trusted {count} hook(s) from `{id}`").into(),
        Msg::PluginHooksUntrustedNow { id } => format!("hooks from `{id}` are no longer trusted").into(),
        Msg::MarketActionBrowse => "see what it carries".into(),
        Msg::MarketActionRemove => "remove this marketplace".into(),
        Msg::MarketActionBrowseAbout => "back to the all page, filtered to its own".into(),
        Msg::MarketActionUpdateAbout => "pull it again and see whether it has new plugins".into(),
        Msg::MarketActionRemoveAbout => "take it away, and the plugins installed from it".into(),

        // ── how the conversation reads (`content.rs`) ──
        Msg::TrustTitle => "Trust this folder?".into(),
        Msg::TrustWarning => "Once you trust it, files here can run code on your computer.".into(),
        Msg::TrustAllow => "Trust and continue".into(),
        Msg::TrustQuit => "Quit".into(),
        Msg::TrustBrings => "The project brings the following. Trusting it turns them on:".into(),
        Msg::TrustNewTitle => "This project has new content to authorize".into(),
        Msg::TrustNewWarning => "Once authorized, it can run commands on your computer or skip approvals:".into(),
        Msg::TrustNewAllow => "Authorize and continue".into(),
        Msg::TrustNewSkip => "Not now".into(),
        Msg::TrustMore { count } => format!("{count} more lines, PgUp/PgDn to read").into(),
        Msg::TrustStandard => "Edits and ordinary commands in the project run directly. Risky actions still ask you first.".into(),
        Msg::TrustLimited => "Every command, debugging step and file change asks you first.".into(),
        Msg::TrustCovers => "Hooks, skill commands, allow rules and MCP servers the project brings are listed at startup and authorized together. You are asked again when they change.".into(),
        Msg::TrustTakenBack => "The hooks, skill commands, allow rules and MCP servers it brings are no longer authorized either.".into(),
        Msg::TrustStillLoaded => "This session could not be reloaded now and still uses what it had loaded. Run /reload when it is idle.".into(),
        Msg::TrustKeys => "↑↓ select   Enter confirm   Esc quit".into(),
        Msg::TrustStatusTrusted => "Trusted".into(),
        Msg::TrustStatusUntrusted => "Not trusted".into(),
        Msg::TrustAbout => "View or change project trust".into(),
        Msg::TrustUsage => "/trust allow · /trust revoke · /trust list".into(),
        Msg::TrustEmpty => "No project choices saved.".into(),
        Msg::TrustNoProject => "No project detected in this directory.".into(),
        Msg::TrustError { error } => format!("Cannot read or save project trust. No new permissions granted. {error}").into(),
        Msg::TrustSmall => "Enlarge the terminal to see everything. Esc quits.".into(),
        Msg::ProcessNote => "Thinking".into(),
        Msg::ThoughtLines { gutter, n } => format!("{gutter} thought, {n} lines").into(),
        Msg::ToolsRun { count } => format!("{count} tools were run").into(),
        Msg::BrowserActions { count } => format!("{count} browser actions").into(),
        Msg::ToolsFailed { failed } => format!(" · {failed} failed").into(),
        Msg::VerbSkill => "skill".into(),
        Msg::VerbMemory => "memory".into(),
        Msg::VerbAsk => "asked".into(),
        Msg::AskAttachedImages { count } => match count {
            1 => "1 image attached".into(),
            n => format!("{n} images attached").into(),
        },
        Msg::WebPageNeedsBrowser => "needs a browser to load; not read".into(),
        Msg::WebPageUnreadable => "no readable text on the page".into(),
        Msg::EditTextMismatch => "Original text did not match; file unchanged. Retry with current text · click for details".into(),
        Msg::OutcomeInterrupted => "stopped".into(),
        Msg::StepExitCode { code } => format!("exit code {code}").into(),
        Msg::OutcomeFailedWith { first } => format!("failed · {first}").into(),
        Msg::RunsInBackground => "in the background".into(),
        Msg::JobNamed { state, job } => format!("{state}: {job}").into(),
        Msg::JobWait => "Waiting for background task".into(),
        Msg::JobRunning => "Background task still running".into(),
        Msg::JobDone => "Background task finished".into(),
        Msg::JobFailed => "Background task failed".into(),
        Msg::JobStopped => "Background task stopped".into(),
        Msg::JobKill => "Stop background task".into(),
        Msg::TodoProgress { done, total } => format!("Todo {done}/{total}").into(),
        Msg::TodoDoing { done, total, doing } => format!("Todo {done}/{total}: {doing}").into(),
        Msg::TodoDid { done, total, did } => format!("Todo {done}/{total}, done: {did}").into(),
        Msg::TodoAllDone { total } => format!("Todo {total}/{total} done").into(),
        Msg::OutcomeLines { lines } => format!("{lines} lines").into(),
        Msg::RewindScopeConversation => "the conversation".into(),
        Msg::RewindScopeCode => "the workspace".into(),
        Msg::RewindScopeBoth => "the conversation and the workspace".into(),
        Msg::RewoundToTurn { what, turn } => format!("↶ {what} was taken back to before turn {turn}").into(),
        Msg::RewoundEarlier { what } => format!("↶ {what} was taken back to before an earlier turn").into(),
        Msg::AskRefuseChoice => "refuse".into(),
        Msg::TurnFiles { count } => format!("Files changed this turn: {count}").into(),
        Msg::TurnBinaryFiles { count } => format!("Binary files: {count}").into(),
        Msg::TurnFilesUnavailable => "File change statistics unavailable".into(),
        Msg::TurnRounds { steps } => format!("{steps} rounds").into(),
        Msg::TurnTools { tools } => format!("{tools} tools").into(),
        Msg::TurnCached { pct } => format!("{pct}% cached").into(),
        Msg::SessionCached { pct } => format!("cache {pct}%").into(),
        Msg::StatusTokens { input, output } => format!("{input} in / {output} out").into(),
        Msg::StatusTurns { turns } => match turns {
            1 => "1 turn".into(),
            n => format!("{n} turns").into(),
        },
        Msg::StopProviderError => "The model request failed".into(),
        Msg::StopContextFull => "Not enough context space · this request was not completed".into(),
        Msg::ContextFull => "The conversation no longer fits the model's context window.".into(),
        Msg::ContextFullAdvice => "Run /compact, start a new session, or switch to a model with a larger context window.".into(),
        Msg::ProviderBusy => "Model service is busy".into(),
        Msg::ProviderUnavailable => "Model service is unavailable".into(),
        Msg::ProviderAccessDenied => "The model service refused this account or this model".into(),
        Msg::ProviderAuthenticationFailed => "The model service's API key is unauthorized or no longer valid".into(),
        Msg::ProviderOutOfCredit => "The account is out of balance or quota".into(),
        Msg::ProviderNotFound => "The model or the service address does not exist".into(),
        Msg::ProviderRequestTooLarge => "This request is too large for the model service".into(),
        Msg::ProviderRequestRefused => "The model service did not accept this request".into(),
        Msg::ProviderCertificateFailed => "The model service's certificate did not pass the check".into(),
        Msg::ProviderAddressInvalid => "The model service address is not a complete URL".into(),
        Msg::ProviderRateLimitError => "The model service is limiting requests".into(),
        Msg::ProviderConnectionError => "Cannot connect to the model service".into(),
        Msg::ProviderModelProxyFailed => "Could not reach the model service through the model proxy.".into(),
        Msg::ProviderCheckModelProxy => "Check Model proxy and Model proxy address in /config.".into(),
        Msg::ProviderSystemProxyReadFailed => "Could not read the system proxy settings.".into(),
        Msg::ProviderCheckSystemProxy => "Check the system proxy address and port. If your network allows direct connections, run /proxy no_proxy and try again.".into(),
        Msg::ProviderResponseTimeout => "The model service did not respond in time".into(),
        Msg::ProviderConnectionTimeout => "Connection to the model service timed out".into(),
        Msg::ProviderTlsInterrupted => "The secure connection to the model service was cut off".into(),
        Msg::ProviderPartialReply => "Response interrupted; partial reply preserved".into(),
        Msg::ProviderContinueReply => "Reply “continue” in this conversation. Check completed file changes or tool actions before repeating them.".into(),
        Msg::ProviderUnknownError => "Model request failed".into(),
        Msg::ProviderTryAgain => "Send “continue” in a while, or switch with /model.".into(),
        Msg::ProviderCheckAccess => "Check that the account may use this model, or switch with /model.".into(),
        Msg::ProviderCheckCredentials => "Check the key of this service in /provider.".into(),
        Msg::ProviderTopUp => "Top up with the provider, or switch with /model.".into(),
        Msg::ProviderCheckModelAndAddress => "Check the model name and base_url in /provider, or switch with /model.".into(),
        Msg::ProviderShrinkRequest => "Shorten the conversation with /compact, or attach less.".into(),
        Msg::ProviderCheckCertificate => "Check the system clock. If your company network uses its own certificate, add it to the system store and try again, or point the ATOMCODE_CA_BUNDLE environment variable at its PEM file and restart.".into(),
        Msg::ProviderFixAddress => "base_url has to start with http:// or https://; correct it in /provider.".into(),
        Msg::ProviderOriginalError { error } => format!("Original error: {error}").into(),
        Msg::ProviderReasonQuoted { reason, words } => format!("{reason}: {words}").into(),
        Msg::ProviderCheckRequest => "Try again, or switch with /model.".into(),
        Msg::ProviderCheckConnection => "Check the network, the proxy (/proxy) and the service address (/provider), then try again.".into(),
        Msg::ProviderNoFallback => "The service has no backup route for this model.".into(),
        Msg::ProviderRetryProlonged => "model service unstable, retrying automatically · Esc to stop".into(),
        Msg::ProviderRetryAfter { secs } => format!("The service asked to wait {secs}s before trying again.").into(),
        Msg::ProviderRetryDetailsHint => "details: /errors".into(),
        Msg::ProviderErrorDetails => "Original error · click to show or hide, or /errors show".into(),
        Msg::ProviderErrorStatus { reason, status } => format!("{reason} ({status})").into(),
        Msg::TeamPanelEmpty => "No team members or background tasks; there is no team panel to show.".into(),
        Msg::TeamPanelExpanded => "Team panel expanded.".into(),
        Msg::TeamPanelCollapsed => "Team panel collapsed.".into(),
        Msg::StopCancelled => "stopped".into(),
        Msg::StopMaxRounds => "stopped · the rounds ran out".into(),
        Msg::StopByPolicy => "stopped · a stopping policy ended it (a deadline or a budget)".into(),
        Msg::StopRunawayFuse => "stopped · execution loop safety limit reached".into(),
        Msg::StopToolLoop => {
            "stopped · the model kept repeating the same step with no progress — send a new \
             message (rephrase or add a hint) to continue"
                .into()
        }
        Msg::StopPromptRejected => "stopped · the input was refused".into(),
        Msg::StopPolicyDenied => "stopped · a security policy blocked this step".into(),
        Msg::StopRateLimited => "paused · rate limited".into(),
        Msg::StopTimeout => "stopped · the model did not answer for a long time".into(),
        Msg::StopInternalError => "Stopped by a problem inside AtomCode".into(),
        Msg::StopUnfinished => "Interrupted · AtomCode closed before this turn finished".into(),
        Msg::StopInvariantViolated => "stopped · an internal invariant was broken; this session should not be carried on".into(),
        Msg::StopMaxContinuations => "stopped · the automatic continuations ran out".into(),
        Msg::StopAt { at } => format!("stopped {at}").into(),

        // ── the live strip and the folded-lines notes (`modules/live.rs`, `host.rs`) ──
        Msg::LiveWaitingForMember { n } => format!("Waiting for {n} sub-agents").into(),
        Msg::LiveStopping => "stopping".into(),
        Msg::LiveRecognizingImage => "recognizing image".into(),
        Msg::LiveCompacting => "compacting".into(),
        Msg::LiveWaitingForBackground { n } => match n {
            1 => "waiting for 1 background task to finish".into(),
            n => format!("waiting for {n} background tasks to finish").into(),
        },
        Msg::LiveWaiting => "waiting for the model".into(),
        Msg::LiveWaitingLong => "waiting for the model · Esc to stop".into(),
        Msg::LiveThinking => "thinking".into(),
        Msg::LiveThinkingReceiving => "thinking · Ctrl+O to view".into(),
        Msg::LiveThinkingExpanded => "thinking · Ctrl+O to hide".into(),
        Msg::LiveRetryWait { secs, attempt, max } => format!("request failed · retrying in {secs}s ({attempt}/{max})").into(),
        Msg::LiveRetryRequest { attempt, max } => format!("requesting the model again ({attempt}/{max})").into(),
        Msg::LiveWriting => "writing".into(),
        Msg::LiveSilentFor { secs } => format!("nothing new for {secs}s").into(),
        Msg::LivePendingTools { n } => format!("{n} tools pending").into(),
        Msg::LiveElapsed { took } => format!("{took} elapsed").into(),
        Msg::LiveIn { tokens } => format!("↑ {tokens}").into(),
        Msg::LiveOut { tokens } => format!("↓ {tokens}").into(),
        Msg::LiveCached { hit } => format!("cached {hit}").into(),
        Msg::LiveSpeed { rate } => format!("{rate} tok/s").into(),
        Msg::FoldedLines { hidden } => format!("⋯ {hidden} lines folded — click to open").into(),
        Msg::MoreBelow { arrow, lines } => format!(" {arrow} {lines} more lines · click to go back to the bottom ").into(),

        // ── the plugin panel (`modules/plugins.rs`) ──
        Msg::AddMarketNotesHead => "it can be:".into(),
        Msg::AddMarketNoteHttps => "  · atomgit.com/someone/some-repo (with or without https://)".into(),
        Msg::AddMarketNoteSsh => "  · git@atomgit.com:someone/some-repo.git".into(),
        Msg::AddMarketNoteGithub => "  · someone/some-repo (a repository on GitHub)".into(),
        Msg::AddMarketNoteLocal => "  · file:///a/local/repository".into(),
        Msg::PluginsNoMarketsYet => "  there is no marketplace yet — add one on the marketplaces page".into(),
        Msg::PluginsNoMatch => "  no plugin matches".into(),
        Msg::PluginsNothingInstalled => "  nothing is installed yet".into(),
        Msg::PluginsNoMatchInstalled => "  nothing installed matches".into(),
        Msg::PluginsNoMatchMarkets => "  no marketplace matches".into(),
        Msg::PluginFormScopeTitle { plugin, marketplace } => format!("installing {plugin}@{marketplace} — where should it go").into(),
        Msg::PluginFormAddMarketTitle => "add a marketplace".into(),
        Msg::MarketPluginCount { n } => format!("{n} plugins").into(),
        Msg::MarketInstalledCount { n } => format!("{n} installed").into(),
        Msg::ArmedRemoveMarket => "press ^d again to remove this marketplace".into(),
        Msg::ArmedRemoveMarketWithPlugins { n } => format!("press ^d again to remove it, and the {n} plugins installed from it").into(),
        Msg::ArmedUninstall => "press ^d again to remove it".into(),
        Msg::FieldAddress => "address".into(),
        Msg::LegendStopWaiting => "stop waiting".into(),
        Msg::LegendAdd => "add it".into(),
        Msg::LegendThisOne => "this one".into(),
        Msg::LegendBack => "back".into(),
        Msg::LegendPressAgain => "press again".into(),
        Msg::LegendInstallOrOpen => "install it / look at it".into(),
        Msg::LegendUpdateOrRemove => "update or remove".into(),
        Msg::LegendOpen => "open".into(),
        Msg::LegendAddMarket => "add a marketplace".into(),
        Msg::LegendTakeAway => "take it away".into(),

        // ── the provider panel (`modules/providers.rs`) ──
        Msg::ProvidersNoMatch => "  no provider matches".into(),
        Msg::ModelsNoMatch => "  no model matches".into(),
        Msg::ProviderFormEdit { id } => format!("change {id}").into(),
        Msg::ProviderFormAddAccount => "add a provider".into(),
        Msg::ProviderFormAddModelTo { account } => format!("add a model to {account}").into(),
        Msg::ProviderModelCount { n } => format!("{n} models").into(),
        Msg::ProviderHasKey => "has a key".into(),
        Msg::ProviderNoKey => "no key".into(),
        Msg::ProviderManaged => "managed by signing in".into(),
        Msg::ProviderVision => "vision".into(),
        Msg::FieldName => "name".into(),
        Msg::FieldProtocol => "protocol".into(),
        Msg::FieldKey => "key".into(),
        Msg::FieldVision => "sees images".into(),
        Msg::FieldEffort => "reasoning effort".into(),
        Msg::FieldLevels => "efforts it takes".into(),
        Msg::FieldWindow => "context budget".into(),
        Msg::ContextBudgetSource => "Budget source: current model configuration or defaults; not measured server capacity.".into(),
        Msg::AutoContextBudgetNote => "For auto routing, the actual window is unknown. Set a conservative budget; the last response model does not guarantee the next route.".into(),
        Msg::VisionYes => "yes".into(),
        Msg::VisionNo => "no".into(),
        Msg::EffortUnsupported => "unsupported".into(),
        Msg::YesWord => "yes".into(),
        Msg::NoWord => "no".into(),
        Msg::KeyLeaveBlankToKeep => "(leave blank to keep it)".into(),
        Msg::LegendNextField => "next field".into(),
        Msg::LegendChangeValue => "change".into(),
        Msg::LegendToggleLevel => "turn this level on/off (✓ is on)".into(),
        Msg::LegendPickLevel => "pick a level".into(),
        Msg::WindowAutomatic => "unspecified (protocol default)".into(),
        Msg::FieldOutputTokens => "Max output tokens".into(),
        Msg::OutputAutomatic => "automatic (clear output override)".into(),
        Msg::LegendTypeOutput => "positive tokens, e.g. 4096 or 32k; per-request output budget, automatic uses runtime defaults".into(),
        Msg::OutputInvalid => "invalid: enter 1–4294967295 tokens (k/m allowed), or use arrows for automatic".into(),
        Msg::WindowCustom => "custom".into(),
        Msg::LegendTypeWindow => "type the tokens, e.g. 200000, 200k, 1m".into(),
        Msg::LegendBackToPresets => "back to presets".into(),
        Msg::LegendPressAgainToDelete => "press again to delete".into(),
        Msg::LegendChange => "change".into(),
        Msg::ProviderSectionAdded => "Added".into(),
        Msg::ProviderSectionServer => "Also on the server".into(),
        Msg::ProviderConnectionRow => "Connection".into(),
        Msg::ProviderAddProviderRow => "+ Add provider".into(),
        Msg::ProviderAddModelRow => "+ Add model…".into(),
        Msg::ProviderManualRow => "+ Add a model by hand…".into(),
        Msg::ProviderManualRowWith { query } => format!("+ Add “{query}” by hand").into(),
        Msg::ProviderAdding => "adding…".into(),
        Msg::ProviderDiscoveryLoading => "Fetching models from the server…".into(),
        Msg::ProviderManagedHint => "Managed by sign-in · /login to sign in again · /logout to sign out".into(),
        Msg::ProviderConnectionChanged => "The connection changed; not added".into(),
        Msg::ProviderArmedDelete => "press Ctrl+D again to delete".into(),
        Msg::LegendEditIt => "edit".into(),
        Msg::LegendDelete => "delete".into(),
        Msg::LegendRemove => "remove".into(),
        Msg::LegendSwitch => "switch".into(),
        Msg::LegendAddIt => "add".into(),
        Msg::LegendEditThenAdd => "edit, then add".into(),
        Msg::LegendRetry => "retry".into(),
        Msg::LegendAddAndUse => "add and use".into(),
        Msg::ProviderMoreSettings => "More settings ▸".into(),
        Msg::ProviderEffortFailed { why } => format!("Setting the reasoning effort failed: {why}").into(),
        Msg::LegendShowAll => "show all".into(),
        Msg::ProviderSwitching => "switching…".into(),
        Msg::ProviderSwitchFailedOnRow { why } => format!("added; switching failed: {why}").into(),

        // ── the host side of the screen (`atomcode-cli`) ──
        Msg::HostConfigNotEditable => "Settings cannot be changed from here".into(),
        Msg::HostHeld => "held".into(),
        Msg::SourceConfigFile => "config file".into(),
        Msg::SourceSettings => "settings".into(),
        Msg::SourceLoaded => "loaded".into(),
        Msg::SourceShadowed => "shadowed, not loaded".into(),
        Msg::SourceEmpty => "empty, not loaded".into(),
        Msg::SourceUnreadable => "unreadable, not loaded".into(),
        Msg::SourceNotLoaded => "not loaded".into(),
        Msg::SourceDiskChanged => "disk changed; resume to refresh instructions".into(),
        Msg::SourceSkillDirs => crate::product::t_with(crate::Locale::En, crate::product::Msg::CmdCatalogSkillDirs),
        Msg::SourceSkills => "Loaded skills".into(),
        Msg::SourceSkillDiagnostics => crate::product::t_with(crate::Locale::En, crate::product::Msg::CmdCatalogSkillDiagnostics),
        Msg::SourceSkillSummary { loaded, directories, overridden, failed } => {
            let mut text = format!("{loaded} loaded · {directories} scan directories");
            if overridden > 0 { text.push_str(&format!(" · {overridden} overridden")); }
            if failed > 0 { text.push_str(&format!(" · {failed} loading failures")); }
            text.push_str("\nUse /skills for details."); text.into()
        },
        Msg::SourceInstructionFiles => "instruction files".into(),
        Msg::SourceMemoryFiles => "memory files".into(),
        Msg::HostNoEditableConfig => "There are no settings to change here".into(),
        Msg::HostNoModelCatalog => "No model list is available here".into(),
        Msg::NameCannotBeEmpty => "a name cannot be empty".into(),
        Msg::SettingThinking => "thinking".into(),
        Msg::RuntimeAlreadyStopped => "This session has already stopped. Open it again to go on.".into(),
        Msg::NoProviderConfigured => "No model is set up yet. Sign in with /login, or add one with /provider.".into(),
        Msg::LoginExpired => "Your sign-in has expired. Sign in again with /login, or choose another model service with /provider.".into(),
        Msg::ProviderUnsupportedByBuild => "This build cannot use AtomGit models. Install an official release, or switch with /model.".into(),
        Msg::ScreenNotConnectedAgent => "the screen is not connected to an agent".into(),
        Msg::HostHasNoControl => "The session cannot be controlled from here".into(),
        Msg::HostNotFoundShort => "not found: the session has been changed".into(),
        Msg::NoModelSelected => "no model is selected, so there is nowhere to write this".into(),
        Msg::RetryCountFor { selection } => format!("retries for {selection}").into(),
        Msg::NoSuchSetting { id } => format!("there is no setting called `{id}`").into(),

        // ── the provider forms' refusals (`atomcode-cli`) ──
        Msg::ProviderNameRules => "give it a name: letters, digits, `-`, `_`, `.`".into(),
        Msg::ProtocolNeedsEndpoint => "this protocol has no default address; one has to be given".into(),
        Msg::ManagedCannotEditUseLogin { id } => format!("{id} is managed by signing in and cannot be changed here; use /login").into(),
        Msg::ManagedCannotDeleteUseLogout { id } => format!("{id} is managed by signing in and cannot be removed here; use /logout").into(),
        Msg::NotInConfig { id } => format!("{id} is not in the config").into(),
        Msg::IdAlreadyInConfig { id } => format!("{id} is already in the config").into(),
        Msg::ModelAlreadyUnderAccount { model } => format!("{model} is already under this account").into(),
        Msg::LegacyHasNoDisplayName { id } => format!("{id} is a legacy entry and takes no display name").into(),
        Msg::AccountModelsManaged { account } => format!("{account}'s models are managed by signing in").into(),
        Msg::ModelNameCannotBeEmpty => "a model name cannot be empty".into(),
        Msg::ManagedCannotEdit { id } => format!("{id} is managed by signing in and cannot be changed here").into(),
        Msg::ManagedCannotDelete { id } => format!("{id} is managed by signing in and cannot be removed here").into(),

        // ── installing plugins, from the launcher's side (`atomcode-cli`) ──
        Msg::SeedPluginInstalled { plugin, marketplace } => format!("installed {plugin}@{marketplace}").into(),
        Msg::UpdatedToday => "updated today".into(),
        Msg::UpdatedYesterday => "updated yesterday".into(),
        Msg::UpdatedDaysAgo { days } => format!("updated {days} days ago").into(),
        Msg::PluginInstalledVerb => "installed".into(),
        Msg::PluginUpdatedVerb => "updated".into(),
        Msg::UninstallFailed { error } => format!("could not remove it: {error}").into(),
        Msg::Uninstalled { id } => format!("removed {id}").into(),
        Msg::MarketAddFailed { error } => format!("could not add it: {error}").into(),
        Msg::CancelledNothingLeft { what } => format!("cancelled — {what} was not left behind").into(),
        Msg::MarketCarriesNothing => "it carries no plugins".into(),
        Msg::MarketCarriesSome { n, names } => format!("it carries {n} plugins: {names} …").into(),
        Msg::MarketCarriesAll { n, names } => format!("it carries {n} plugins: {names}").into(),
        Msg::MarketFoundTitle => "Add this repository?".into(),
        Msg::MarketAdded { name, source, carries } => format!("added the marketplace {name} ({source}). {carries}. Installing is still one at a time: `/plugin install <name>`, or enter in the panel").into(),
        Msg::MarketUpdateFailed { error } => format!("could not update it: {error}").into(),
        Msg::MarketUpdated { name, commit, plugins } => format!("marketplace {name} updated to {commit}, carrying {plugins} plugins").into(),
        Msg::MarketRemoveFailed { error } => format!("could not remove it: {error}").into(),
        Msg::MarketRemoved { name } => format!("removed the marketplace {name}, and the plugins installed from it").into(),
        Msg::MarketRemovedWithLeftovers { name, failed } => format!("removed the marketplace {name}, but these were not cleaned up: {failed}").into(),
        Msg::PluginInstallFailed { error } => format!("it was not installed: {error}").into(),
        Msg::TallySkills { n } => format!("{n} skills").into(),
        Msg::TallyCommands { n } => format!("{n} commands").into(),
        Msg::TallyHooks => "hooks".into(),
        Msg::TallyBrought { what } => format!(", bringing {what}").into(),
        Msg::JobDidNotStart { error } => format!("the job did not start: {error}").into(),
        Msg::ListJoiner => ", ".into(),

        // ── signing in, from the screen (`atomcode-cli`) ──
        Msg::CmdAboutTuiLogin => "sign in and set up a provider; if already signed in, refresh the CodingPlan configuration".into(),
        Msg::SetupThreadDied => "the CodingPlan setup thread died".into(),
        Msg::QuotaRefreshCheckingCurrentConfig => "Plan refresh requested an allowance check. The current task keeps its existing configuration; reload changed settings after it finishes.".into(),
        Msg::GoalQuotaWaiting { secs } => format!("Goal waiting for quota · {secs}s").into(),
        Msg::GoalQuotaChecking => "Goal checking quota".into(),
        Msg::LoopQuotaWaiting { secs } => format!("Loop waiting for quota · {secs}s").into(),
        Msg::LoopQuotaChecking => "Loop checking quota".into(),
        Msg::LoopQuotaShort => "Loop quota wait".into(),
        Msg::GoalQuotaShort => "Goal quota wait".into(),
        Msg::QuotaAvailableContinueManually => "Quota is currently available. If the task is still paused, send “continue” to continue this conversation; restart an ended loop manually.".into(),
        Msg::ConfigWrittenReloadFailedCli { error } => format!("the config was written, but reloading failed: {error}").into(),
        Msg::CpRefreshSwitched { to } => format!("CodingPlan no longer offers the model you were using; switched to {to}").into(),
        Msg::CpRefreshReloadAfterTask => "run /reload when this task is done to start using it".into(),
        Msg::CpRefreshReloadFailed { error } => format!("but the switch did not work ({error}); choose a model with /model").into(),
        Msg::CpRefreshNoAnswer => "no answer from this session".into(),
        Msg::CpRefreshDetailJoiner => ", ".into(),
        Msg::SignedInSettingUpProvider => "signed in — setting up a provider…".into(),
        Msg::AlreadySignedInRefreshing => "already signed in — refreshing the CodingPlan configuration…".into(),
        Msg::TokenRejectedSigningInAgain => "the server no longer accepts this token — signing in again…".into(),
        Msg::SignedInAgainRerunningSetup => "signed in again — running setup once more…".into(),
        Msg::ConfigNotWritten { error } => format!("the config was not written: {error}").into(),
        Msg::LoginCouldNotStart { error } => format!("the login could not be started: {error}").into(),
        Msg::LoginAutoOpenFailed { reason } => {
            format!("  Could not open a browser automatically: {reason}").into()
        }
        Msg::LoginFailed { error } => format!("the login failed: {error}").into(),
        Msg::LoginNoAnswer => "the login went quiet".into(),
        Msg::TokenExchangeFailed { error } => format!("exchanging the token failed: {error}").into(),
        Msg::SignedInCredentialsNotSaved { error } => format!("signed in, but the credentials were not saved: {error}").into(),
        Msg::ScanOrOpen => "scan it with your phone, or open it in a browser:".into(),
        Msg::InternalError { error } => format!("internal error: {error}").into(),

        Msg::RecoveryTitle => "Sign-in expired. Choose how to continue".into(),
        Msg::RecoveryLogin => "Sign in to AtomGit again".into(),
        Msg::RecoveryProvider => "Switch or connect another model provider".into(),
        Msg::ModelSetupTitle => "Choose how to connect a model".into(),
        Msg::ModelSetupLogin => "Sign in with AtomGit".into(),
        Msg::ModelSetupLoginAbout => "Authorize to claim free Coding Plan credits.".into(),
        Msg::ModelSetupProvider => "Connect your own model provider".into(),
        Msg::ModelSetupProviderAbout => "Use a third-party or self-hosted service. Enter its API URL and key as needed.".into(),
        Msg::ModelSetupKeys => "↑/↓ Select · Enter Confirm · Esc Later (/login or /provider) · Browser setup in another terminal: atomcode webui --local".into(),
        Msg::ModelSetupWaiting => "Waiting for AtomGit authorization…".into(),
        Msg::ModelSetupOpenLink => "Open this link in your browser.".into(),
        Msg::ModelSetupCompleting => "Applying the sign-in result…".into(),
        Msg::LoginLinkKeys => "Click to open · c Copy link · Esc Cancel sign-in and go back".into(),
        Msg::LoginCancelKey => "Esc Cancel sign-in and go back".into(),
        Msg::LoginCancelled => "Sign-in cancelled.".into(),
        Msg::LoginAlreadyRunning => "Sign-in is already in progress.".into(),
        Msg::RollbackConfirmSwitch => "AtomCode switches to the previous version and starts again in this directory.".into(),
        Msg::RollbackConfirmNoUpdates => {
            "Automatic updates stay off afterwards; to go back to the newer version, run /upgrade (or `atomcode upgrade` on the command line).".into()
        }
        Msg::RollbackConfirmKeys => "enter roll back and restart · esc cancel".into(),
        Msg::RollbackNothingToRollBackTo { path } => format!(
            "There is no previous version to roll back to: {path} does not exist. One is kept after the first upgrade, automatic or `atomcode upgrade`."
        )
        .into(),
        Msg::ShareNoModel => "no model is configured yet — run /login or /model first".into(),
        Msg::CmdAboutWebui => "open locally, open to reopen the browser, setup for browser configuration, remote for relay access, lan for LAN access, or stop to end".into(),
        Msg::WebuiTakes => "[remote | lan | --host <addr>] [--port <port>] [--no-open] | open | setup | stop".into(),
        Msg::WebuiSetupStarted => "WebUI opened in standalone mode. Configure a model provider in Settings.".into(),
        Msg::WebuiInvalidArguments { argument } => format!("Invalid /webui argument near `{argument}`. Use /webui [remote | lan | --host <addr>] [--port <0-65535>] [--no-open], /webui open, /webui setup, or /webui stop.").into(),
        Msg::CmdAboutSync => "share this session without opening anything (off to stop)".into(),
        Msg::SyncTakes => "[off]".into(),
        Msg::CmdAboutDesktop => "open the desktop app".into(),
        Msg::CmdAboutApp => "share this session with the phone app (stop to end)".into(),
        Msg::AppTakes => "[stop]".into(),
        Msg::AppRelayDisabled => "remote access is off in this deployment (ATOMCODE_ENABLE_RELAY=0)".into(),
        Msg::AppRelayNotStarted { error, path } => {
            format!("the relay client would not start ({error}); tried `{path}`").into()
        }
        Msg::AppStopped => "The phone app can no longer reach this session.".into(),
        Msg::AppWasNotOn => "It was not reachable from the phone.".into(),
        Msg::AppPairTitle => "Pair the phone".into(),
        Msg::AppPairScan => "In the GitCode app: home → AtomCode → scan this code.".into(),
        Msg::AppPairType => "Or paste this pairing password into the app:".into(),
        Msg::AppPaired => {
            "The pairing code is out — once the app scans it, this session is on the phone; \
             `/app stop` ends it."
                .into()
        }
        Msg::CmdAboutAppPaired => "The pairing screen was closed.".into(),
        Msg::RelayNeedsLogin => {
            "the relay client is fetched from a signed-in release — run /login first".into()
        }
        Msg::RelayUnsupportedPlatform { os, arch, dir } => format!(
            "no relay client is published for {os}/{arch} — build one and put it in {dir}"
        )
        .into(),
        Msg::RelayDownloadOff { dir } => format!(
            "automatic download is off (ATOMCODE_RELAY_CLIENT_SKIP_DOWNLOAD=1) — put the relay client in {dir}"
        )
        .into(),
        Msg::RelayDownloadFailed {
            error,
            dir,
            releases,
            install,
        } => format!(
            "the relay client could not be downloaded: {error}\n\n\
             Get it yourself:\n\
             1. open {releases}\n\
             2. download the binary for this platform\n\
             3. save it as {dir}/atomcode-relay-client and make it executable\n\
             4. run /app again\n\n\
             Or in one line:\n{install}"
        )
        .into(),
        Msg::ShareStarted => "This session is shared — a browser or the phone app sees the same conversation.".into(),
        Msg::ShareStopped => "This session is no longer shared.".into(),
        Msg::ShareWasNotOn => "It was not being shared.".into(),
        Msg::DesktopOpening { name, path } => format!("Opening {name} ({path})").into(),
        Msg::DesktopLaunchFailed { path, error } => {
            format!("{path} would not start: {error}").into()
        }
        Msg::DesktopLaunchUnconfirmed { path, error, url } => format!(
            "{path} would not start: {error}. If the desktop app is not installed, download it here: {url}"
        )
        .into(),
        Msg::DesktopNotInstalled { url } => {
            format!("The desktop app is not installed here — {url}").into()
        }
        Msg::CmdAboutSchedule => "the scheduled tasks, and when each runs next".into(),
        Msg::CmdAboutOpenRouter => {
            "connect OpenRouter's free models (reuses the saved key once authorised; login authorises again)".into()
        }
        Msg::OpenRouterTakes => "[api key | login]".into(),
        Msg::OpenRouterUsingSavedKey => {
            "Using the key saved last time — no browser needed (to switch accounts: /openrouter login).".into()
        }
        Msg::OpenRouterSavedKeyRejected => {
            "The saved key is no longer valid; authorising again.".into()
        }
        Msg::OpenRouterSavedKeyUnchecked => {
            "Could not check whether the saved key still works (network or proxy?); using it anyway — if what follows fails, authorise again with /openrouter login.".into()
        }
        Msg::OpenRouterConnecting => "Connecting OpenRouter…".into(),
        Msg::OpenRouterAuthorise { url } => {
            format!("Authorise in the browser. If it did not open: {url}").into()
        }
        Msg::OpenRouterNoAnswer => "No answer from the browser — cancelled or timed out.".into(),
        Msg::OpenRouterNoFreeModels => "OpenRouter returned no free models.".into(),
        Msg::OpenRouterConnected {
            added,
            removed,
            default,
        } => match removed {
            0 => format!(
                "OpenRouter is connected: {added} free model(s) added, `{default}` is the default."
            )
            .into(),
            _ => format!(
                "OpenRouter is connected: {added} free model(s) added, {removed} earlier one(s) not in this recommendation removed (gone, no longer free, or outside the top five), `{default}` is the default. Models you configured yourself were not touched."
            )
            .into(),
        },
        Msg::OpenRouterDefaultRetired { from, to } => format!(
            "The default `{from}` is no longer offered by OpenRouter; it is now `{to}`."
        )
        .into(),
        Msg::OpenRouterRetired { names } => format!(
            "Also removed, because OpenRouter no longer offers them (whoever added them; kept, they only answer 404): {names}."
        )
        .into(),
        Msg::OpenRouterDefaultReplaced { from, to } => {
            format!("The default `{from}` is not in this recommendation; it is now `{to}`.")
                .into()
        }
        Msg::OpenRouterNotReloaded { error } => format!(
            "OpenRouter is connected and saved, but this session was not reloaded ({error}); it takes effect on the next launch."
        )
        .into(),
        Msg::OpenRouterFailed { error } => format!(
            "OpenRouter was not connected: {error}. Try again, or authorise again with /openrouter login."
        )
        .into(),
        Msg::ScheduleNone => {
            "Nothing is scheduled. `atomcode schedule add` sets one up.".into()
        }
        Msg::ScheduleTaskLine {
            id,
            title,
            next,
            last,
            state,
        } => format!("{id} · {title} · next {next} · last {last} · {state}").into(),
        Msg::ScheduleOn => "on".into(),
        Msg::ScheduleOff => "off".into(),
        Msg::ScheduleEditInTheCli => {
            "Adding and removing is `atomcode schedule add` / `remove`; the OS scheduler runs them."
                .into()
        }
        Msg::CmdAboutProxy => "outbound proxy: follow the system, pin the current one, or none".into(),
        Msg::GcAbout => "preview cleanup of old session history".into(),
        Msg::GcUsage => "Use /gc to preview or /gc --apply to run the previewed cleanup.".into(),
        Msg::GcBusy => "Session cleanup is already running.".into(),
        Msg::GcPreviewFirst => "Run /gc to preview the cleanup first.".into(),
        Msg::GcApplyHint => "Run /gc --apply to permanently delete these sessions and their attachments.".into(),
        Msg::GcLowSpace { free } => format!("The session disk has {free} free. Run /gc to preview cleanup.").into(),
        Msg::GcFailed { error } => format!("Session cleanup failed ({error}).").into(),
        Msg::GcPreview { used, count, empty, estimated, skipped } => format!("Session history size {used}. Eligible old sessions: {count}, including {empty} empty sessions. Estimated reclaimable file size: {estimated}. Skipped during inspection: {skipped}. Migration backups and separate Code Rewind stores are kept.").into(),
        Msg::GcApplied { deleted, skipped, failed, removed } => format!("Deleted {deleted} old sessions, skipped {skipped}, and could not finish {failed}. Removed {removed} of session files.").into(),
        Msg::ProxyTakes => "[follow_system | default_proxy | no_proxy]".into(),
        Msg::ProxyPickerTitle { current } => format!("Outbound proxy (now: {current})").into(),
        Msg::ProxyPickerModel { mode } => format!("; model requests use their own setting, {mode} (change it in /config)").into(),
        Msg::ProxyFollowSystemAbout => {
            "follow environment/system proxies; model requests go direct if a local proxy stops, and reconnect when it returns (default)".into()
        }
        Msg::ProxyDefaultProxyAbout { captured } => {
            format!("pin the proxy this launch started with into the config: {captured}").into()
        }
        Msg::ProxyNoProxyAbout => "no outbound request goes through a proxy".into(),
        Msg::ProxySet { summary } => {
            format!("Outbound proxy is now {summary}; the model connection was rebuilt.").into()
        }
        Msg::ProxySetNotReconnected { summary, error } => format!(
            "Outbound proxy is now {summary} and saved, but the model connection was not \
             rebuilt ({error}); it takes effect on the next connection."
        )
        .into(),
        Msg::ProxyUnknown { wanted } => format!(
            "No proxy mode called `{wanted}`: follow_system, default_proxy or no_proxy."
        )
        .into(),
        Msg::ProxySaveFailed { error } => {
            format!("The proxy setting was not written to the config file: {error}").into()
        }
        Msg::SteeringQueued => {
            "Steering — folded in after the next tool call (press Ctrl+X to interrupt and send now)"
                .into()
        }
        Msg::QueueDraftUsage => "Recovered drafts · /queue --send N or /queue --discard N".into(),
        Msg::QueueWaiting => "Queued — each runs as its own turn after this one ends".into(),
        Msg::CmdAboutQueue => {
            "Queue a message to run after the current turn, instead of steering it in".into()
        }
        Msg::QueueWhat => "Usage: /queue <message>".into(),
        Msg::QueueRefused { reason } => format!("Could not queue: {reason}").into(),
        Msg::RemoteRan { command } => format!("(the other end ran {command})").into(),
        Msg::RemoteDesktopOnly => {
            "That one has to be typed on this machine. From there you can use:".into()
        }
        Msg::UsageUnknown { why } => format!("Could not find out what is left: {why}").into(),
        Msg::BackgroundPolls { job, count } => format!("Waiting for background task: {job} · checked {count} times · click to expand").into(),
        Msg::CopySendFailed => "Copy request could not be sent. Press Ctrl+G, select again, and copy through the terminal.".into(),
        Msg::CopyTooLarge => "Selection exceeds the terminal copy limit (100,000 bytes); nothing sent. Select less text or use Ctrl+G to copy through the terminal.".into(),
        Msg::CopyRemoteHandedOver => "Remote copy is unconfirmed. If paste fails, press Ctrl+G, select again, and copy in the terminal (Mac: Cmd+C).".into(),
        Msg::ClipboardRemote => "Can't read your computer's clipboard from here: paste text with your terminal; upload a picture, then /paste <path>".into(),
        Msg::CopyHandedOver => "Copy request sent. Paste to confirm.".into(),
        Msg::CopyCouldNotStart => "Copy could not start. Please retry after the current copy finishes.".into(),
        Msg::CopyLocalUnavailable => "Could not confirm copying. On Ubuntu Wayland, install wl-clipboard (sudo apt install wl-clipboard), then retry; or use Ctrl+G to release the mouse and copy through the terminal.".into(),
        Msg::PersonaBuiltin => "Persona: built-in".into(),
        Msg::PersonaConfig => "Persona: model/provider configuration".into(),
        Msg::PersonaExplicit => "Persona: set at launch".into(),
        Msg::PersonaHost => "Persona: custom".into(),
        Msg::PersonaAppended => "Appended instructions: yes".into(),
        Msg::PersonaNotAppended => "Appended instructions: no".into(),
        Msg::HooksExit => "Exit code:".into(),
        Msg::HooksIncomplete => "Test timed out or script could not start".into(),
        Msg::HooksTitle => "Hooks configuration".into(),
        Msg::HooksNote => "Current disk configuration; reload after editing. Tests use synthetic payloads and execute scripts, with a 30-second cap.".into(),
        Msg::HooksTest => "Run script test (up to 30 seconds)".into(),
        Msg::HooksPaths => "Configuration paths, diagnostics and plugin trust".into(),
        Msg::HooksBack => "Back to hooks".into(),
        Msg::HooksChanged => "Session changed. Reopen /hooks.".into(),
        Msg::FollowUpAbout => "One-shot follow-up: set <prompt> / new <JSON> / show / clear / history [id]".into(),
        Msg::FollowUpNew { id, spec } => format!("New-session follow-up {id} (launches after normal task completion):\n{spec}").into(),
        Msg::FollowUpPending { prompt } => format!("One-shot follow-up after normal task completion:\n{prompt}").into(),
        Msg::FollowUpNone => "No follow-up is registered.".into(),
        Msg::FollowUpLeadOnly => "Return to the lead conversation to manage follow-ups.".into(),
        Msg::FollowUpCleared => "Pending follow-up cleared.".into(),
        Msg::PromptRetracted => "Message taken back; edit and resend".into(),
        Msg::PersonaUnavailable => "The persona in use cannot be shown here.".into(),
        Msg::PersonaAppendUnknown => "Appended instructions: unknown".into(),
        Msg::ContextNoPrompt => "There is no system prompt to show here.".into(),
        Msg::ComposerSuggested { text } => text.to_string().into(),
        Msg::ComposerContinueInterrupted => "Continue the unfinished task".into(),
        Msg::ComposerContinueTodo { title } => format!("Continue with {title}").into(),
        Msg::ComposerPlaceholder => "Ask AtomCode to do Anything".into(),
        Msg::WaitsForTheTurn { command } => format!(
            "A reply is in progress: /{command} has to wait for this turn to end; Esc stops the turn now"
        )
        .into(),
        Msg::CompactAfterTurn => "Will compact once this turn ends".into(),
        Msg::EffortPending { previous, effort, next_turn } => if next_turn {
            format!("Reasoning effort {previous} → {effort} from the next turn").into()
        } else {
            format!("Reasoning effort {previous} → {effort} from the next model request").into()
        },
        Msg::ModelNextTurn { model } => format!("{model} finishes this turn; new model applies next turn (Esc to switch now)").into(),
        Msg::RuntimeCancellationPending => "The previous turn is still stopping. Try again once it has stopped.".into(),
        Msg::RuntimeBusy => "Busy (a reply, a compaction or a rebuild is under way); try again shortly".into(),
        Msg::EffortNotForThisModel { wanted, levels } => {
            format!("this model does not take {wanted}; it takes {levels}, default (or auto)").into()
        }
        Msg::ClipboardImageUnsupportedHere => "The system clipboard cannot be read on this system (neither text nor pictures). To paste text, right-click or long-press in the composer and choose Paste; to add a picture, save it to a file and use /paste <path>, or type its absolute path in the composer".into(),
        Msg::CmdAboutChangelog => "What changed in each release".into(),
        Msg::ChangelogPickerTitle => "pick a release to read what changed".into(),
        Msg::ChangelogNewTag => "new".into(),
        Msg::ChangelogOverviewTab => "Overview".into(),
        Msg::ChangelogIssuesTab { count } => format!("Issues ({count})").into(),
        Msg::ChangelogThisBuild => "this build".into(),
        Msg::ChangelogNoSuchRelease { asked } => {
            format!("No notes for {asked}. Type /changelog to pick from the list.").into()
        }
        Msg::ChangelogEmpty => "This build ships no release notes.".into(),
        Msg::TranscriptInitAcknowledgement => {
            "Reading the repository to write its instruction file.".into()
        }
        Msg::TranscriptWorklogAcknowledgement => {
            "Put the recap of that day in the conversation.".into()
        }
        Msg::TranscriptSkillsStarted { names } => format!("Starting with {names}").into(),
        Msg::WhatsNewNotice {
            from,
            to,
            releases,
            highlights,
            more,
        } => {
            let highlights = highlights.join(", ");
            let more = if more { ", and more" } else { "" };
            match from {
                Some(from) if releases > 1 => format!(
                    "Updated from {from} to {to} ({releases} releases): {highlights}{more}. Type /changelog for the full notes"
                ),
                _ => format!("Updated to {to}: {highlights}{more}. Type /changelog for the full notes"),
            }
            .into()
        }
        Msg::FileTooBigToPaste { path, size, cap } => format!(
            "{path} is {size}, too big to paste (the limit is {cap}). What is in the              composer is re-sent every turn; ask the model to read the file itself and              it will read only the lines it needs."
        )
        .into(),

        Msg::CmdAboutImport => "Look at the assets another AI coding agent left behind".into(),
        Msg::NoMigrationPort => "No migration service is available".into(),
        Msg::MigrationReportTitle => "Assets another agent left behind".into(),
        Msg::MigrationNoAssets => "This source has no assets".into(),
        Msg::MigrationSourceUnavailable => "That agent has no assets in the current project.".into(),
        Msg::MigrationPickSource => "Which agent's assets do you want to see?".into(),
        Msg::MigrationAssetsCount => "assets".into(),
        Msg::MigrationSummaryLine { source, count } => {
            format!("{source}: {count} assets").into()
        }

        // ── reasoning thrown away ──
        Msg::ReasoningDiscarded => "[the reasoning was repeating itself and was discarded]".into(),
}
}

/// `team · 2 members · 1 background task`, leaving out a count that is zero.
fn team_en(count: usize, background: usize) -> String {
    let mut parts = vec!["team".to_string()];
    if count > 0 {
        parts.push(format!("{count} members"));
    }
    match background {
        0 => {}
        1 => parts.push("1 background task".into()),
        n => parts.push(format!("{n} background tasks")),
    }
    parts.join(" · ")
}
