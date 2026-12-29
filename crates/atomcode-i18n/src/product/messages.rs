#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg<'a> {
    RecapTaskCounts {
        completed: usize,
        active: usize,
        pending: usize,
    },
    RecapTasksUnavailable,
    // WelcomeWizard
    WelcomeBannerLine1,
    WelcomeBannerLine2,
    WelcomeOptionCodingPlan,
    WelcomeOptionCodingPlanHint,
    WelcomeOptionConfigureManually,
    WelcomeOptionConfigureManuallyHint,
    WelcomeOptionSkip,
    WelcomeOptionSkipHint,

    // ── /login (full setup flow) ──
    CodingPlanSetupFailed {
        error: &'a str,
    },
    /// Emitted inline by `/login` and `atomcode login` when the stored
    /// OAuth token comes back 401 from the CodingPlan API mid-flow.
    /// We re-run the OAuth dance, save the fresh token, and retry the
    /// whole setup once — this line tells the user that's what's about
    /// to happen so the second "Open this URL in any browser…" block
    /// isn't a surprise.
    CpReauthAfter401,
    /// Emitted by the OpenAI provider when an AtomGit-gateway chat
    /// request returns 401 and our one automatic refresh_token attempt
    /// either failed or the retried request still came back 401. The
    /// raw server message ("Gitcode auth: token rejected") is not
    /// useful to end users — this replaces it with an actionable hint
    /// pointing at `/login`. Non-atomgit gateways still surface the
    /// verbatim server error so user-supplied API keys (sk-...) get
    /// the diagnostic detail.
    ChatAuthExpired,
    /// A credential refreshed moments ago was refused as well (401), so the
    /// login itself is probably fine. Carries what the server said. `detail`
    /// comes last: a front end recognises the message by the part before it.
    ChatFreshAuthRejected {
        detail: &'a str,
    },
    /// An OpenAI-compatible request reached a path the server does not have
    /// (404 / 405): almost always a base_url missing its version path. Names
    /// the address that was asked, the version path to try when the base_url
    /// has none, and what the server said.
    ChatEndpointNotFound {
        code: u16,
        url: &'a str,
        suggestion: Option<&'a str>,
        detail: &'a str,
    },
    /// A 404 about the model rather than the address: the base_url is right and
    /// the server has nothing behind that model — taken down, renamed, no longer
    /// free, or unable to serve what the request asks (OpenRouter's
    /// "No endpoints found for …").
    ChatModelUnavailable {
        code: u16,
        detail: &'a str,
    },
    /// A streaming request answered with a JSON error instead of a stream — an
    /// overload or a rate limit sent as 200. The address is right; the error is
    /// passed on in the server's words.
    ChatUpstreamErrorBody {
        url: &'a str,
        detail: &'a str,
    },
    /// The provider's content moderation refused the request or the reply
    /// (DashScope `data_inspection_failed`, OpenAI `content_filter`, …).
    /// `output`: `Some(true)` the reply was flagged, `Some(false)` the request,
    /// `None` the provider did not say. `detail` is its own words, kept.
    ProviderContentBlocked {
        output: Option<bool>,
        detail: &'a str,
    },
    // ── provider probe (a saved account's endpoint, checked once) ──
    ProbeReachable {
        url: &'a str,
    },
    ProbeKeyRejected {
        url: &'a str,
        status: u16,
    },
    ProbeModelMissing {
        url: &'a str,
        model: &'a str,
    },
    ProbeWrongPath {
        url: &'a str,
        found: &'a str,
        fix: Option<&'a str>,
    },
    ProbeUnreachable {
        url: &'a str,
        reason: &'a str,
    },
    ProbeUnexpected {
        url: &'a str,
        status: u16,
        detail: &'a str,
    },
    /// A streaming request came back with a body that holds no event stream at
    /// all — a gateway's web page, a JSON error — which used to decode as an
    /// empty reply and be retried as an upstream flake.
    ChatNotAnEventStream {
        url: &'a str,
        content_type: &'a str,
        head: &'a str,
        suggestion: Option<&'a str>,
    },
    /// Hint appended to a login connection failure (connect/timeout): the
    /// endpoint is reachable from a browser but the client was reset — likely a
    /// proxy/firewall path difference. Points at the actionable knobs.
    NetworkConnectHint,
    LoginProxyRefused,
    /// Hint for a login connection failure when the resolver configuration is
    /// unreadable. Static musl builds fall back to `127.0.0.1` in that case, so
    /// name resolution — not a proxy — is what fails, and the hint names that.
    NetworkConnectHintNoResolver,
    // SetupReport renderer (core/coding_plan/setup.rs)
    CpSetupHeader,
    CpLoggedIn {
        who: &'a str,
        username: &'a str,
        email: &'a str,
    },
    CpStepSkipped {
        reason: &'a str,
    },
    CpLoginFailed {
        error: &'a str,
    },
    CpClaimed {
        message: &'a str,
        plan_type: &'a str,
    },
    CpClaimSuccessFallback,
    CpAlreadyClaimed {
        reason: &'a str,
    },
    CpClaimFailed {
        error: &'a str,
    },
    /// Same as `CpClaimFailed` but with no trailing detail body.
    /// Used in the rare edge case where every tier returned success=
    /// false with an empty server message AND no transport error
    /// text — there's nothing to put after `— `, so the line stops
    /// at the prefix.
    CpClaimFailedBare,
    /// Per-tier cascade row — winning tier, fresh claim. `plan` is the
    /// full plan label already including the "CodingPlan " prefix (the
    /// server's `plan_name`, e.g. "CodingPlan Pro", or "CodingPlan
    /// {tier}" fallback). Example (zh-CN): `  ✓ CodingPlan Pro 生效`
    CpClaimTierSucceeded {
        plan: &'a str,
    },
    /// Per-tier cascade row — winning tier, server reported the user
    /// already holds this tier or higher (`duplicate=true`). `plan` as
    /// above.
    CpClaimTierAlreadyHeld {
        plan: &'a str,
    },
    /// Per-tier cascade row — tier was refused (2xx with success=
    /// false / 5xx / transport). `reason` is the server's human-
    /// readable message (e.g. `额度已满`, `暂无开放`) or a short
    /// rendering of the transport error.
    CpClaimTierFailed {
        tier: &'a str,
        reason: &'a str,
    },
    CpAddedProviders {
        accounts: usize,
        models: usize,
    },
    /// Locked-model row. `name` is expected to be pre-decorated with
    /// U+0336 combining strikethrough by the caller (see
    /// `coding_plan::setup::strikethrough`), so the template itself
    /// stays a plain `format!` and survives every renderer's CSI
    /// scrubber without needing SGR escapes.
    CpLocked {
        name: &'a str,
    },
    CpProviderRow {
        provider: &'a str,
        model: &'a str,
        default_suffix: &'a str,
    },
    CpDefaultSuffix,
    CpVisionAuto {
        kind: &'a str,
    },
    CpVisionUserSupplied {
        kind: &'a str,
    },
    CpVisionCleared,
    CpModelsSkipped {
        reason: &'a str,
    },
    CpModelsFailed {
        error: &'a str,
    },
    CpPlanStatusAuthExpired,
    CpPlanStatusUnavailable,
    CpPlanNotActive,
    CpPlanUnknownTier,
    CpStatusHeader,
    CpPlanPending {
        plan: &'a str,
    },
    CpPlanActive {
        plan: &'a str,
        expires_at: &'a str,
        remaining_days: i32,
        total_days: i32,
    },
    CpUsageLine {
        usage: &'a str,
        reset_at: &'a str,
        duration: &'a str,
    },
    CpWindowQuotaExhausted,
    CpWindowQuotaHint {
        hint: &'a str,
    },
    CpStatusFetchSkipped {
        reason: &'a str,
    },
    CpStatusFetchFailed {
        error: &'a str,
    },
    /// Open-source build attempted to use a CodingPlan provider. The
    /// signing capability is not present in this build, so the request
    /// can't reach the AtomGit LLM gateway. Surface a clear hint
    /// pointing to the official Releases page.
    CpOfficialBuildRequired,
    /// Official build, but no stored auth (or auth has empty
    /// `user.id` / `access_token`). The signing path needs these
    /// fields to derive a per-user key; without them the request
    /// can't be signed. Surface a "please run `/codingplan` to log
    /// in" hint instead of the misleading "official build required"
    /// message — the user IS on an official build.
    CpAuthRequired,
    /// Server returned `ATOMCODE_SIG_STALE` — the request's signed
    /// timestamp is outside the ±5min window the gateway accepts.
    /// Typically caused by an unsynced local clock.
    CpSignStaleClockSkew,
    /// Server returned `ATOMCODE_SIG_REPLAY` even after the client's
    /// one automatic retry with a fresh nonce. Surface a "please retry
    /// the command" hint — usually self-heals on the next attempt.
    CpSignReplayPersisted,
    /// Server returned `ATOMCODE_SIG_INVALID` AND the alg_version is
    /// no longer in the server's `accepted_versions` set — the client
    /// binary is too old. Force-upgrade hint.
    CpSignVersionTooOld,
    /// Server returned `426 Upgrade Required` — emergency rotation
    /// playbook in progress; this build cannot continue without
    /// upgrading.
    CpUpgradeRequired,

    // i18n self-errors
    ErrUnsupportedLocale {
        input: &'a str,
    },

    // ── Status bar (build_status) ──
    StatusNoProvider,
    StatusRuntimeUnavailable,
    /// Open-source build with an AtomGit-gateway provider configured.
    /// Sending any chat will fail with `CpOfficialBuildRequired`; this
    /// hint surfaces the same diagnosis up-front so the user doesn't
    /// have to type a message to discover the dead-end.
    StatusOfficialBuildRequired,
    StatusUpgradeHint {
        version: &'a str,
    },
    StatusModelNotConfigured,
    /// Lowest-priority status-row fallback: nudge the user toward the
    /// `/webui` command (browser UI) when no higher-priority hint
    /// (warnings / usage / upgrade) is competing for the slot.
    StatusWebuiHint,

    // ── /status command body ──
    StatusBody {
        model: &'a str,
        dir: &'a str,
        config: &'a str,
    },
    /// `/status` login line — signed in, showing the account display name/username.
    StatusLoginLoggedIn {
        user: &'a str,
    },
    /// `/status` login line — not signed in.
    StatusLoginNotSignedIn,
    StatusCpNotSignedIn,
    StatusCpFetchFailed {
        error: &'a str,
    },
    /// `/status` CodingPlan line when the fetch failed specifically because auth
    /// expired (`is_auth_expired`) — a clear re-login prompt instead of the raw error.
    StatusCpAuthExpired,
    StatusCpNoActive,
    StatusCpLine {
        plan: &'a str,
        expires_at: &'a str,
        remaining_days: i32,
        total_days: i32,
    },
    StatusCpUsage {
        usage: &'a str,
        reset_at: &'a str,
        duration: &'a str,
    },
    StatusCpWindowExhausted,
    StatusCpWindowHint {
        hint: &'a str,
    },
    StatusInstructionFilesHeader,
    StatusInstructionScopeGlobal,
    StatusInstructionScopeProject,
    StatusInstructionScopeUser,
    StatusInstructionPresent {
        path: &'a str,
        label: &'a str,
        scope: &'a str,
    },
    StatusInstructionMissing {
        path: &'a str,
        label: &'a str,
        scope: &'a str,
    },
    StatusMemoryFilesHeader,
    StatusMemoryScopeGlobal,
    StatusMemoryScopeProject,
    StatusMemoryScopeLocal,
    StatusMemoryInjection,
    MemoryEntryCatalog,
    MemoryOriginalSource,

    MemoryReviewTitle,
    MemoryDiskPreview {
        budget: usize,
        chars: usize,
    },
    MemoryScopeSelection {
        scope: &'a str,
        path: &'a str,
        loaded: usize,
        selected: usize,
        omitted: usize,
        shortened: usize,
    },
    MemoryPartialRead,
    MemoryReadFailed {
        error: &'a str,
    },
    MemoryKnowledgeReview {
        path: &'a str,
        state: &'a str,
    },
    MemoryIndexIncluded,
    MemoryIndexNotIncluded,
    MemoryIndexLimited,
    MemorySessionLogged {
        present: bool,
        matches: bool,
    },
    MemoryInjectionDisabled,
    MemoryNotLoggedYet,
    MemoryNotLogged,
    MemoryEntrySelected,
    MemoryEntryOmitted,
    MemoryEntryInactive,
    MemoryEntryExpired,
    MemoryInvalidDays,
    MemoryExpiryConflict,
    MemoryFilteredDetails,
    MemoryArgUnclosedQuote,
    MemoryArgQuoteSpacing,
    MemoryArgNeedsValue {
        arg: &'a str,
    },
    MemoryArgUnknown {
        arg: &'a str,
    },
    MemoryCommandSyntax,
    MemoryIdKeywordConflict,
    MemoryUnexpectedContent,
    MemoryInvalidStatus,
    MemoryJsonListOnly,
    MemoryListFilters,
    MemoryIdRequired,
    MemoryRememberRequired,
    MemoryForgetRequired,

    MemoryEntryShortened,
    MemoryInjectionIncomplete,
    MemorySelectionWarning {
        omitted: usize,
        shortened: usize,
        failures: usize,
        partial: bool,
    },

    StatusMemoryPresent {
        path: &'a str,
        scope: &'a str,
    },
    StatusMemoryMissing {
        path: &'a str,
        scope: &'a str,
    },

    // ── Help / commands ──
    HelpAvailableCommands,
    /// Full keyboard-shortcuts reference dumped to scrollback by the
    /// `/keys` slash command. Carries every line of the panel as a
    /// single multi-line string so translators can adjust column
    /// alignment per locale without rebuilding rows in Rust.
    KeybindingsHelp,

    // ── Provider wizard ──
    ProviderWizardHeader,
    ProviderWizardCancelled,
    ProviderMenuAddDesc,
    ProviderMenuEdit,
    ProviderMenuEditDesc,
    ProviderMenuDeleteDesc,
    ProviderMenuSetDefault,
    ProviderMenuSetDefaultDesc,
    ProviderImportPrompt,
    ProviderImportParsed {
        base_url: &'a str,
        type_name: &'a str,
        model: &'a str,
    },
    ProviderImportFailed,
    ProviderNoProviders,
    ProviderDeleteConfirm {
        name: &'a str,
    },
    ProviderDeleted {
        name: &'a str,
    },
    ProviderDeleteKept,
    ProviderDefaultSet {
        name: &'a str,
    },
    ProviderAdded {
        name: &'a str,
    },
    ProviderUpdated {
        name: &'a str,
    },
    ProviderStepName,
    ProviderStepType,
    ProviderStepTypeWithHint {
        current: &'a str,
    },
    ProviderStepBaseUrl,
    ProviderStepBaseUrlWithHint {
        current: &'a str,
    },
    ProviderDefaultHint,
    ProviderStepApiKey,
    ProviderStepApiKeyWithHint {
        hint: &'a str,
    },
    ProviderStepApiKeySet,
    ProviderStepApiKeyUnset,
    ProviderStepModel,
    ProviderStepModelWithHint {
        current: &'a str,
    },
    ProviderStepContextWindow {
        default: usize,
    },
    ProviderStepContextWindowWithHint {
        current: usize,
    },
    ProviderContextWindowInvalid,
    ProviderNameEmpty,
    ProviderBaseUrlEmpty,
    ProviderUnknownType,
    ProviderUnknownTypeEdit,
    ProviderModelEmpty,
    ProviderEditKeep,
    ProviderTypeInferred {
        type_name: &'a str,
    },
    ProviderStepNameDefault {
        default: &'a str,
    },
    ProviderStepProgress {
        current: usize,
        total: usize,
    },
    // ── Provider panel ──
    ProviderPanelTabAccounts,
    ProviderPanelTabModels,
    ProviderPanelEmptyAccounts,
    ProviderPanelNoMatchingAccounts,
    ProviderPanelEmptyModels,
    ProviderPanelNoMatchingModels,
    ProviderPanelLegacyBadge,
    ProviderPanelDefaultBadge,
    ProviderPanelModelCount {
        count: usize,
    },
    ProviderPanelAddModelRow,
    ProviderPanelAccountsHint,
    ProviderPanelManagedAccountHint,
    ProviderPanelModelsHint,
    ProviderPanelManagedModelsHint,
    ProviderPanelFilteredModelsHint {
        account: &'a str,
    },
    ProviderPanelModelSaved {
        model: &'a str,
    },
    ProviderPanelAddTitle,
    ProviderPanelEditAccountTitle {
        account: &'a str,
    },
    ProviderPanelAddModelTitle,
    ProviderPanelEditModelTitle,
    ProviderPanelFieldVendor,
    ProviderPanelFieldAccount,
    ProviderPanelFieldBaseUrl,
    ProviderPanelFieldApiKey,
    ProviderPanelFieldModel,
    ProviderPanelFieldVision,
    ProviderPanelVisionAuto,
    ProviderPanelVisionEnabled,
    ProviderPanelVisionDisabled,
    ProviderPanelFieldEffort,
    ProviderPanelFieldEffortLevels,
    ProviderPanelFieldWindow,
    ProviderPanelFieldMakeDefault,
    ProviderPanelSwitchHint,
    ProviderPanelEnvHint {
        env: &'a str,
    },
    ProviderPanelDefaultValue,
    ProviderPanelKeepOriginal,
    ProviderPanelProviderFormHint,
    ProviderPanelAccountFormHint,
    ProviderPanelModelFormHint,
    ProviderPanelEffortLevelsHint,
    // ── Subagent / task fan-out progress ──
    /// Cumulative tool-call count on a member's primary row ("N tool uses").
    SubagentToolUses {
        count: u64,
    },
    /// Live footer panel header counts (`N/M finished · R running · P pending`).
    SubtaskPanelCounts {
        finished: usize,
        total: usize,
        running: usize,
        pending: usize,
    },
    /// Detail-row status words shown under a subagent/task member row.
    SubagentStatusRunning,
    SubagentStatusDone,
    SubagentStatusStopped,
    SubagentStatusFailed,
    SubagentStatusWaiting,
    /// Agent-group header once every member has reached a terminal state.
    /// `kind` is the product label (`SubAgents`/`Team agents`), left verbatim.
    SubagentGroupFinished {
        kind: &'a str,
        done: usize,
        total: usize,
        failed: usize,
    },
    /// Agent-group header while members are still running.
    SubagentGroupRunning {
        kind: &'a str,
        running: usize,
        total: usize,
    },
    // ── Model picker ──
    ModelSwitched {
        provider: &'a str,
        model: &'a str,
    },
    ModelSwitchedAndDefault {
        provider: &'a str,
        model: &'a str,
    },

    // ── Session picker ──
    SessionLoadFailed {
        error: &'a str,
    },
    SessionResumedLabel {
        name: &'a str,
    },
    SessionBusyForked {
        source_id: &'a str,
        fork_id: &'a str,
    },

    // ── Todo panel ──
    TodoPanelTitle,
    TodoSourceHint,
    TodoPanelCompleted {
        n: usize,
    },
    TodoPanelMore {
        n: usize,
    },

    // ── Approval panel ──
    ApprovalAllowOnce,
    ApprovalSaveProject,
    ContextSummaryCount {
        count: u64,
    },
    ContextSummaryRecorded {
        count: u64,
    },
    ApprovalAlwaysAllow {
        tool: &'a str,
    },
    /// "Always" for the single-file write tools, whose grant is scoped to the
    /// target's DIRECTORY (not the whole tool) — so the label names the folder.
    ApprovalAlwaysAllowFolder,
    /// "Always" for `bash`, whose grant is scoped to THIS COMMAND (not the whole
    /// tool) — so the label says "this command", not "Always allow bash".
    ApprovalAlwaysAllowCommand,
    /// Danger option shown ONLY for Bash: allow ALL Bash commands for this session,
    /// including destructive ones. Emits `{"decision":"allow","remember":true,"grant_scope":"all"}`.
    ApprovalAllowAllBash,
    ApprovalDeny,
    ApprovalHint,
    /// Appended to the approval hint for Bash: Tab toggles the full-command block so the
    /// user can read the exact command before deciding.
    ApprovalExpandHint,
    /// Header line above the interactive approval options, naming what is being
    /// approved (the `▸ Tool(detail)` scrollback row can be far above / hidden).
    ApprovalHeader {
        tool: &'a str,
        detail: &'a str,
    },
    /// Advisory line shown under a credential-suspected Bash approval, warning that
    /// allowing it may send secrets or sensitive content to the model provider.
    CredentialApprovalNote,

    // ── Tool result markers ──
    ToolDenied,
    /// The credential-aware Bash policy rejected a tool call. Fixed text only:
    /// never reflect the rejected command or model-controlled middleware output.
    ToolBlockedBySecurityPolicy,
    PolicyRecoveryHeader,
    PolicyRecoveryQuestion,
    PolicyRecoveryComplete,
    PolicyRecoveryCompleteDesc,
    PolicyRecoverySkip,
    PolicyRecoverySkipDesc,
    PolicyRecoveryInstructions,
    PolicyRecoveryInstructionsDesc,
    PolicyRecoveryEnd,
    PolicyRecoveryEndDesc,
    PolicyRecoverySafeInstructions,
    PolicyRecoveryCompletedLocally,
    PolicyRecoverySkippedLocally,
    PolicyRecoverySubmitError,

    // ── Execution mode ──
    CmdSwitchedAutoMode,
    CmdSwitchedAcceptEditsMode,

    SessionTimeJustNow,
    SessionTimeMinAgo {
        n: u64,
    },
    SessionTimeHourAgo {
        n: u64,
    },
    SessionTimeDayAgo {
        n: u64,
    },
    /// Older than a month. Added for the new front end's session list, which
    /// shows sessions further back than the picker tuix has — kept in this
    /// family rather than in the screen's own table so "how long ago" is one
    /// vocabulary and not two.
    SessionTimeMonthAgo {
        n: u64,
    },
    SessionMsgCount {
        count: usize,
    },
    SessionNameEmpty,
    SessionNameTooLong {
        max: usize,
    },
    SessionNameControlChars,
    SessionListFailed {
        error: &'a str,
    },
    SessionRenamed {
        old: &'a str,
        new: &'a str,
    },
    SessionSaveFailed {
        error: &'a str,
    },
    SessionDeleted {
        name: &'a str,
    },
    SessionDeleteConfirm {
        name: &'a str,
    },
    SessionDeleteFailed {
        error: &'a str,
    },
    HarnessJournalTooLarge {
        max_bytes: u64,
        max_mib: u64,
    },
    HarnessJournalExpectedFile,
    HarnessJournalExpectedDirectory,
    HarnessJournalChangedBeforeAppend,
    HarnessJournalRollbackFailed {
        error: &'a str,
        rollback: &'a str,
    },
    HarnessJournalInUse,
    HarnessJournalNativeConflict,
    HarnessJournalUnknownOwner,
    HarnessJournalLegacyConflict,
    SessionStoreDeleteUnsupported,
    HarnessJournalWriteStopped {
        error: &'a str,
    },
    HarnessJournalWriterStartFailed {
        error: &'a str,
    },
    HarnessJournalWriterTerminated,
    HarnessJournalNewerFormat {
        version: u32,
        supported: u32,
    },
    HarnessJournalInvalidHeader {
        error: &'a str,
    },
    SessionNoneSelected,
    /// Persistent footer hint in the `/resume` picker advertising the key
    /// actions (open / delete / search) so they're discoverable.
    SessionPickerHint,
    /// Status-row hint while the composer is a password field for `sudo` /
    /// `ssh` (askpass): says it IS a password field, that nothing typed is
    /// shown or kept, and the two ways out.
    PasswordPromptHint,
    /// Startup fails explicitly when the console cannot draw the sole TUI.
    DirectoryReviewRequired,
    ProjectCodeWarning {
        hooks: usize,
        skills: usize,
        rules: usize,
    },
    TrustRuns,
    TrustPreauthorizes,
    TrustAllows,
    TrustRemoved,
    TrustNothing,
    TrustNone,
    TrustFiles,
    TrustAuthorized,
    TrustNotAuthorized,
    TrustAll,
    TrustExplain,
    TrustNeedsTerminal,
    TrustConfirm,
    TrustCancelled,
    TrustGranted,
    AnsiTerminalRequired,
    ClassicScreenRetired,
    /// Title row of the `/resume` picker: current 1-based position in the
    /// filtered list, total sessions in the project, and the project name.
    SessionPickerTitle {
        n: usize,
        total: usize,
        project: &'a str,
    },
    /// Bare title of the `/resume` picker when the search box is focused —
    /// no position / total / project suffix, just the heading.
    SessionPickerTitleBare,
    /// Hint shown when the project has no sessions at all.
    SessionPickerEmptyProject,
    /// Hint shown when the filter matches no sessions (empty query).
    SessionPickerEmptyFilter,
    /// Hint shown when the filter matches no sessions for a specific query.
    SessionPickerEmptyFilterQuery {
        query: &'a str,
    },
    SessionRenameEditing {
        buffer: &'a str,
    },

    // ── Dir picker ──
    DirPickerTitle {
        n: usize,
        total: usize,
    },
    DirPickerHint,
    DirPickerEmptyPath {
        query: &'a str,
    },
    DirCurrent,
    DirNotExists {
        path: &'a str,
    },
    DirChanged {
        path: &'a str,
    },
    DirNotADirectory {
        path: &'a str,
    },

    // ── Language ──
    /// Confirmation rendered to scrollback after the user picks a
    /// locale via `/language` (modal or arg). Already includes the
    /// leading "  " indent and trailing "\n" so the call site is just
    /// `renderer.render(UiLine::CommandOutput(t(Msg::LanguageSwitched
    /// { ... }).into_owned()))`.
    LanguageSwitched {
        label: &'a str,
        locale: &'a str,
    },

    // ── Idle / onboarding hints ──
    /// "type something, or press " (text before the slash)
    IdleHintPrefix,
    /// "/" (the slash shortcut itself — kept separate for accent styling)
    IdleHintSlash,
    /// " to browse commands" (text after the slash)
    IdleHintSuffix,
    /// Complete plain-text version: "type something, or press / to browse commands"
    IdleHintFull,
    /// "/provider" command label
    IdleHintProvider,
    /// "to add a custom model" (text after /provider)
    IdleHintProviderSuffix,
    /// Complete plain-text version: "/provider  to add a custom model"
    IdleHintProviderFull,
    /// "/codingplan" command label
    IdleHintCodingplan,
    /// "to claim a free token quota" (text after /codingplan)
    IdleHintCodingplanSuffix,
    /// Complete plain-text version: "/codingplan  to claim a free token quota"
    IdleHintCodingplanFull,
    /// "/webui" command label
    IdleHintWebui,
    /// "open a synced session in the browser" (text after /webui)
    IdleHintWebuiSuffix,
    /// Complete plain-text version: "/webui  open a synced session in the browser"
    IdleHintWebuiFull,

    /// Said once, on the first launch of the row-assembled screen (`--tui`):
    /// the keys a person would not find on their own.
    TuiKeysHint,
    /// The same line where the terminal reports no mouse (HarmonyOS): no
    /// ctrl-g to name; wheel/Fn+Up/Down scrolls the conversation and Up/Down
    /// remains available for input history.
    TuiKeysHintNoMouse,

    // ── Welcome screen tips ──
    /// Heading above the tips list on the welcome screen.
    WelcomeTipsHeading,
    /// Welcome tip: /login command description.
    WelcomeTipLogin,
    /// Welcome tip: /provider command description.
    WelcomeTipProvider,
    /// Welcome tip: /model command description.
    WelcomeTipModel,
    /// Welcome tip: /resume command description.
    WelcomeTipResume,
    /// Welcome tip: /setup command description.
    WelcomeTipSetup,
    /// Welcome tip: /skills command description.
    WelcomeTipSkills,
    /// Welcome tip: /plugin command description.
    WelcomeTipPlugin,
    /// Welcome tip: /webui command description.
    WelcomeTipWebui,
    /// Welcome tip: /mcp command description.
    WelcomeTipMcp,
    /// Welcome tip: /plan command description.
    WelcomeTipPlan,
    /// Welcome tip: /session command description.
    WelcomeTipSession,
    /// Welcome tip: /loop command description.
    WelcomeTipLoop,
    /// Welcome tip: /goal command description.
    WelcomeTipGoal,
    /// Welcome tip: /init command description.
    WelcomeTipInit,
    /// Welcome tip: /language command description.
    WelcomeTipLanguage,
    /// Welcome tip: /usage command description.
    WelcomeTipUsage,
    /// Under a top-level error that a refused write caused: the product's data
    /// directory can be moved to one the person can write to.
    ErrorDataDirElsewhere {
        /// The command that sets the data directory, in the platform's shell.
        how: &'a str,
    },
    /// Welcome tip: /compact command description.
    WelcomeTipCompact,
    /// Welcome tip: /effort command description.
    WelcomeTipEffort,
    /// Welcome tip: /auto command description.
    WelcomeTipAuto,
    /// Welcome tip: /openrouter command description.
    WelcomeTipOpenrouter,
    /// Welcome tip: /review command description.
    WelcomeTipReview,
    /// Welcome tip: /bg command description.
    WelcomeTipBg,
    /// Welcome tip: /context command description.
    WelcomeTipContext,
    /// Welcome tip: /memory command description.
    WelcomeTipMemory,
    /// Welcome tip: /remember command description.
    WelcomeTipRemember,
    /// Welcome tip: /rename command description.
    WelcomeTipRename,
    /// Welcome tip: /help command description.
    WelcomeTipHelp,

    // ── Slash-command high-frequency messages ──
    CmdSwitchedPlanMode,
    CmdSwitchedBuildMode,
    CmdNewSession,
    CmdSessionTransitionPending,
    CmdSessionTransitionFailed {
        error: &'a str,
    },
    CmdCapabilityReloadFailed {
        error: &'a str,
    },
    CmdNoProviders,
    CmdSessionListLoading,
    CmdNoSessions,
    CmdUnknownCommand {
        name: &'a str,
    },
    /// /cmd with args: required but no arguments supplied.
    CmdCustomArgRequired {
        name: &'a str,
    },
    CmdLoginFailed {
        error: &'a str,
    },
    CmdLogoutDone,
    CmdLogoutFailed {
        error: &'a str,
    },
    CmdWhoamiNotSignedIn,
    CmdReloadDone {
        provider: &'a str,
        model: &'a str,
    },
    CmdReloadFailed {
        error: &'a str,
    },
    CmdUndoNotSupported,
    CmdUndoDone {
        target: usize,
        last: usize,
    },
    CmdUndoDiskWarning,
    CmdUndoNoTurns,
    CmdUndoOutOfRange {
        requested: usize,
        available: usize,
    },
    CmdUndoBusy,
    /// `/rewind` rejected because a turn is running (rewind mutates history +
    /// files, so it must not race an active turn).
    CmdRewindBusy,
    /// `/rewind` (or the double-Esc gesture) couldn't open the checkpoint
    /// picker — used as a `"{msg}: {error}"` prefix.
    CmdRewindUnavailable,
    CmdUndoBadArg,
    CmdNoChanges,
    CmdDiffTruncated,
    CmdCheckingUpdate,
    CmdNoActiveProvider,
    CmdProviderUnavailable,
    CmdProviderUnsupportedBuild,
    CmdProviderReloading,
    SubmitHeldUntilProviderReady,
    SubmitHeldUntilLogin,

    // ── Approval prompt ──
    ApprovalPromptAlt {
        tool: &'a str,
        detail: &'a str,
    },
    ApprovalWaitingLabel,
    ApprovalAllow,
    ApprovalAlways,

    // ── Cancelled / Error prefix ──
    Cancelled,
    ErrorPrefix {
        msg: &'a str,
    },

    // ── Upgrade messages ──
    UpgradeSuccess {
        from: &'a str,
        to: &'a str,
    },
    UpgradeManifestFetched {
        version: &'a str,
    },
    UpgradeDownloading {
        pct: i32,
        bytes: u64,
        total: u64,
    },
    UpgradeVerifying,
    UpgradeReplacing,
    UpgradeDone {
        version: &'a str,
        backup: &'a str,
    },
    UpgradeAlreadyLatest {
        current: &'a str,
        latest: &'a str,
    },
    UpgradeFailed {
        error: &'a str,
    },
    UpgradeManifestConnectionFailed,
    UpgradeRolledBack {
        exe: &'a str,
        backup: &'a str,
    },
    /// After a rollback: automatic updates are off, so the next launch does not
    /// undo it; a manual upgrade turns them back on.
    RollbackUpdatesPaused,
    /// After a rollback: the swap happened but `auto_update` could not be written.
    RollbackUpdatesNotPaused {
        error: &'a str,
    },
    /// After a rollback: sessions a newer build wrote may not open in this one.
    RollbackSessionsNote,
    /// After a manual upgrade that lifted a rollback's pause.
    UpgradeUpdatesResumed,
    /// After a manual upgrade that could not lift a rollback's pause.
    UpgradeUpdatesNotResumed {
        error: &'a str,
    },
    /// The `/upgrade` sub-menu rows.
    UpgradeOptLatest,
    UpgradeOptForce,
    UpgradeOptRollback,

    // ── /config command ──
    ConfigProviderLabel {
        provider: &'a str,
        path: &'a str,
    },

    // ── /cost command ──
    CostTokenReport {
        prompt: usize,
        completion: usize,
        cached: usize,
        cache_rate: usize,
        total: usize,
    },
    CostUnattributed {
        tokens: u64,
    },

    // ── /usage command ──
    /// Shown when the user runs /usage but has no stored CodingPlan auth.
    UsageCodingPlanOnly,

    // ── /think command ──
    ThinkStatus {
        status: &'a str,
        budget: u32,
        provider: &'a str,
    },
    ThinkEnabled {
        budget: u32,
    },
    ThinkDisabled,
    ThinkBudgetSet {
        n: u32,
    },
    ThinkBudgetTooSmall {
        n: u32,
    },
    ThinkBudgetUsage,
    ThinkUsage,

    // ── /remember, /forget ──
    RememberUsage,
    ForgetUsage,

    // ── /background ──
    BackgroundUsage,

    // ── /init ──
    InitKickoff,

    // ── /cd ──
    CdWorkingDir {
        cwd: &'a str,
    },

    // ── /diff ──
    DiffFailed {
        error: &'a str,
    },

    // ── /upgrade ──
    /// `/upgrade` again after one already installed a new binary whose restart
    /// was put off (the person chose to stay when asked about background
    /// sessions): nothing to download, only to restart.
    UpgradeRestartPending,
    InstalledBinaryChangedHint,
    InstalledBinaryChanged,
    UpgradeUnknownArg {
        arg: &'a str,
    },

    // ── /skills ──
    SkillsNone,
    SkillsAvailable,
    SkillUnknown {
        name: &'a str,
    },
    SkillsLoaded {
        names: &'a str,
    },

    // ── /mcp ──
    McpReloading {
        count: usize,
    },
    McpConnecting,
    McpConnectingServer {
        name: &'a str,
    },
    McpNoServersConfigured,
    McpClearedReconnecting,
    McpClearedNoServers,
    McpToolsUsage,
    McpServersHeader,
    /// `/mcp tools <name>` referenced a server key that is not configured.
    /// `available` is the comma-joined list of real server keys (never empty —
    /// the caller uses `McpNoServersConfigured` when nothing is configured).
    McpUnknownServer {
        name: &'a str,
        available: &'a str,
    },
    /// `/mcp help` — the full list of `/mcp` subcommands.
    McpHelp,
    /// A `/mcp` subcommand that is none of them. Said instead of showing the
    /// status list, which made a typo (`/mcp relaod`) look like it had worked.
    McpUnknownSubcommand {
        what: &'a str,
    },
    /// Over the list `/mcp tools <server>` answers with.
    McpToolsOf {
        server: &'a str,
    },
    /// `/mcp tools <server>` for a configured server with no tools: its state,
    /// so "connected, offers nothing" reads apart from "failed".
    McpServerNoTools {
        server: &'a str,
        status: &'a str,
    },
    /// A server's state in the status list and in `McpServerNoTools`.
    McpStatusConnecting,
    McpStatusConnected,
    McpStatusBlockedUntrusted,
    McpStatusFailed {
        error: &'a str,
    },
    McpStatusDisconnected,
    /// Discoverability hint appended to `/mcp` status when one or more
    /// project-source servers are withheld because the project is untrusted.
    McpBlockedTrustHint {
        count: usize,
    },
    McpReloadFailed {
        error: &'a str,
    },
    // /mcp login / logout
    McpOAuthLoginUsage,
    McpOAuthLogoutUsage,
    McpOAuthLoadConfigFailed {
        error: &'a str,
    },
    McpOAuthStarting {
        server: &'a str,
    },
    McpOAuthSaved {
        provider: &'a str,
        server: &'a str,
    },
    McpOAuthFailed {
        error: &'a str,
    },
    McpOAuthTokenRemoved {
        server: &'a str,
    },
    McpOAuthNoToken {
        server: &'a str,
    },
    McpOAuthLogoutFailed {
        error: &'a str,
    },
    // /mcp trust / untrust
    McpProjectTrusted,
    McpProjectUntrusted,
    McpProjectNotTrusted,
    LspServerStarted {
        name: &'a str,
        ext: &'a str,
    },
    LspServerFailed {
        name: &'a str,
        ext: &'a str,
        error: &'a str,
    },

    // ── /worktree ──
    WorktreeUsage,
    WorktreeCreateUsage,
    WorktreeCreated {
        branch: &'a str,
        base: &'a str,
        path: &'a str,
    },
    WorktreeCreateFailed {
        error: &'a str,
    },
    WorktreeNoActive,
    WorktreeListFailed {
        error: &'a str,
    },
    WorktreeActiveHeader,
    WorktreeHasChanges,
    WorktreeClean,
    WorktreeCurrent,
    WorktreeDoneBack {
        path: &'a str,
    },
    WorktreeDoneMergeHint {
        branch: &'a str,
    },
    WorktreeNoSession,
    WorktreeCleanupUsage,
    WorktreeCleaned {
        branch: &'a str,
    },
    WorktreeCleanedSwitched {
        path: &'a str,
    },
    WorktreeCleanupUncommitted {
        branch: &'a str,
    },
    WorktreeCleanupFailed {
        error: &'a str,
    },

    // ── /help commands (custom commands subcommand) ──
    HelpCustomCommandsHeader,
    HelpCustomNone,
    HelpCustomCreateHint,
    HelpSourceGlobal,
    HelpSourceProject,

    // ── /setup ──
    /// Header line: "✅ Setup complete — 3 installed, 1 skipped, 0 failed · 120ms"
    SetupHeader {
        installed: usize,
        skipped: usize,
        failed: usize,
        duration_ms: u64,
    },
    /// "Installed:" section label in setup report.
    SetupInstalledLabel,
    /// "Skipped:" section label in setup report.
    SetupSkippedLabel,
    /// "Failed:" section label in setup report.
    SetupFailedLabel,
    /// Per-item installed row: "  ✓ skill:atomcode-automation-recommender → /path"
    SetupInstalledRow {
        kind: &'a str,
        slug: &'a str,
        path: &'a str,
    },
    /// Per-item skipped row: "  - skill:xyz (hash match)"
    SetupSkippedRow {
        kind: &'a str,
        slug: &'a str,
        reason: &'a str,
    },
    /// Per-item failed row: "  × mcp:xyz — error message"
    SetupFailedRow {
        kind: &'a str,
        slug: &'a str,
        error: &'a str,
    },
    /// "💡 Tip: Run /setup …" — first-run hint shown above the prompt
    /// when the project has no setup state yet.
    CmdSetupTip,
    /// "Running atomcode setup..." — shown while setup is in progress.
    CmdSetupRunning,
    /// "Skills reloaded — N available" — after setup completes and skills are reloaded.
    CmdSetupSkillsReloaded {
        count: usize,
    },
    /// "setup error: {e}" — when setup::run returns an error.
    CmdSetupError {
        error: &'a str,
    },
    /// "Running setup skill..." — after seeds installed and skill is auto-invoked.
    CmdSetupRunningSkill,
    /// "Setup skill not found..." — when the setup skill cannot be resolved or expanded.
    CmdSetupSkillMissing,

    // ── /plugin ──
    PluginUsage,
    PluginMarketplaceUsage,
    PluginInstallUsage,
    PluginInstallNotFound {
        plugin: &'a str,
    },
    PluginInstallAmbiguous {
        plugin: &'a str,
    },
    PluginUninstallUsage,
    PluginUninstallNotFound {
        plugin: &'a str,
    },
    PluginUninstallAmbiguous {
        plugin: &'a str,
    },
    PluginNoMarketplaces,
    PluginMarketplacesHeader,
    PluginNoInstalled,
    PluginInstalledHeader,
    PluginMarketplaceCloning {
        url: &'a str,
    },
    PluginMarketplaceRemoved {
        name: &'a str,
    },
    PluginMarketplaceRemoveFailed {
        error: &'a str,
    },
    PluginMarketplaceUpdating {
        name: &'a str,
    },
    PluginMarketplaceListFailed {
        error: &'a str,
    },
    /// Calm one-line advisory (yellow) for a NON-FATAL startup marketplace
    /// auto-update failure. `detail` is the first line of the underlying error.
    /// Replaces the red multi-line git-stderr dump that reads like a crash.
    PluginAutoUpdateSkipped {
        detail: &'a str,
    },
    /// Calm one-line advisory shown once at startup when offline mode is active.
    /// Informs the user that web tools, telemetry, and auto-update are disabled.
    OfflineModeActive,
    /// Startup advisory: `count` installed plugins ship UNTRUSTED hooks that will
    /// not run until the user grants trust. `names` is a comma-joined plugin-name list.
    PluginHooksUntrusted {
        count: usize,
        names: &'a str,
    },
    /// Startup summary; detailed configuration errors belong in hooks list.
    PluginHooksIncompatible {
        count: usize,
    },
    PluginInstalling {
        plugin: &'a str,
        marketplace: &'a str,
    },
    PluginInstallingByName {
        plugin: &'a str,
    },
    PluginAlreadyInstalled {
        id: &'a str,
    },
    // Interactive `/plugin` manager modal.
    PluginMgrBrowse,
    PluginMgrAdd,
    PluginMgrRemove,
    PluginMgrInstalled {
        count: usize,
    },
    PluginMgrInstalledMark,
    PluginMgrInstalledStatus,
    PluginMgrInstallableStatus,
    PluginMgrInstallingStatus,
    PluginMgrUpdatingStatus,
    PluginMgrHintNav,
    PluginMgrHintToggle,
    PluginMgrHintRemove,
    PluginMgrHintUninstall,
    PluginMgrHintUrl,
    PluginMgrHintPending,
    PluginMgrHintUpdating,
    PluginMgrInstallingLabel,
    PluginMgrEmptyMarketplaces,
    PluginMgrEmptyPlugins,
    PluginMgrEmptyInstalled,
    PluginMgrCloning,
    PluginMgrInstalling {
        plugin: &'a str,
    },
    PluginMgrUpdating {
        plugin: &'a str,
    },
    PluginMgrEscToCancel,
    PluginMgrRemoveMarketplaceTitle,
    PluginMgrRemoveMarketplacePrompt {
        name: &'a str,
    },
    PluginMgrRemoveMarketplaceYes,
    PluginMgrRemoveMarketplaceNo,
    PluginMgrRemoveMarketplaceHint,
    // Scope selection screen.
    PluginScopeUser,
    PluginScopeUserDesc,
    PluginScopeProject,
    PluginScopeProjectDesc,
    PluginScopeLocal,
    PluginScopeLocalDesc,
    PluginScopeHint,
    PluginScopeUserShort,
    PluginScopeProjectShort,
    PluginScopeLocalShort,
    PluginActionUninstall,
    PluginActionUninstallDesc,
    PluginActionUpdate,
    PluginActionUpdateDesc,
    PluginActionDisable,
    PluginActionDisableDesc,
    PluginActionBack,
    PluginActionBackDesc,
    PluginUninstalled {
        plugin: &'a str,
        marketplace: &'a str,
    },
    PluginUninstallFailed {
        error: &'a str,
    },
    PluginListFailed {
        error: &'a str,
    },
    PluginReloadDone {
        skills: usize,
        warnings: usize,
    },
    /// Git not found on the system — marketplace auto-install and auto-update
    /// are disabled. Shown as a friendly hint (not an error) at startup.
    PluginGitNotFound,
    /// Marketplace `add` completion toast. Emitted by `handle_plugin_job_event`
    /// for both manual `/plugin marketplace add` and the detached
    /// startup-bootstrap auto-install. `count` is the number of plugins the
    /// marketplace exposes after cloning.
    PluginMarketplaceAdded {
        name: &'a str,
        commit: &'a str,
        count: usize,
        plugins: &'a str,
    },
    /// Marketplace `update` completion toast — HEAD actually moved. No-op
    /// pulls (HEAD unchanged) emit no toast at all so a quiet `git pull`
    /// doesn't spam the body region.
    PluginMarketplaceUpdated {
        name: &'a str,
        commit: &'a str,
    },
    /// Plugin `install` completion toast. `skipped` counts skills that the
    /// loader rejected (bad SKILL.md frontmatter, namespace collision, etc.);
    /// `show_details_hint` flips on the trailing "(Ctrl+O for details)"
    /// nudge when warnings exist and verbose mode is off.
    PluginInstallDone {
        plugin: &'a str,
        marketplace: &'a str,
        loaded: usize,
        skipped: usize,
        show_details_hint: bool,
    },
    PluginUpdateDone {
        plugin: &'a str,
        marketplace: &'a str,
        loaded: usize,
        skipped: usize,
        show_details_hint: bool,
    },
    SetupAutoReloaded {
        skills: usize,
        warnings: usize,
    },

    // ── Command descriptions (for help_text dynamic lookup) ──
    CmdDescWebui,
    CmdDescSetup,
    CmdDescResume,
    CmdDescRename,
    CmdDescLogin,
    CmdDescLogout,
    CmdDescWhoami,
    CmdDescModel,
    CmdDescProvider,
    CmdDescStatus,
    CmdDescConfig,
    CmdDescReload,
    CmdDescCd,
    CmdDescInit,
    CmdDescBg,
    CmdDescBackground,
    CmdDescDiff,
    CmdDescClear,
    CmdDescSession,
    CmdDescCost,
    /// `atomcode webui`: the server it was serving stopped, so the process exits.
    WebuiServerStopped,
    /// Description for the `/usage` slash command — opens the CodingPlan usage modal.
    CmdDescUsage,
    CmdDescContext,
    CmdDescWorklog,
    CmdDescCompact,
    CmdDescRemember,
    CmdDescForget,
    CmdDescMemory,
    CmdDescMcp,
    CmdDescUndo,
    /// Description for the `/rewind` slash command — opens the checkpoint
    /// picker (same as the double-Esc gesture) to restore an earlier point.
    CmdDescRewind,
    CmdDescWorktree,
    CmdDescUpgrade,
    CmdDescPlan,
    CmdDescBuild,
    CmdDescAuto,
    CmdDescThink,
    CmdDescEffort,
    CmdDescHelp,
    CmdDescKeys,
    CmdDescLanguage,
    CmdDescQuit,
    CmdDescSkills,
    CmdDescPlugin,
    /// Description for the `/paste` slash command — pulls a clipboard
    /// image and attaches it as `[Image #N]`. Exists for Windows
    /// users whose Ctrl+V is swallowed by Windows Terminal / conhost
    /// before reaching the app, but works on every platform.
    CmdDescPaste,
    /// Description for the `/copy` slash command — copies a code block from the
    /// last reply to the clipboard, or with `/copy msg` the full reply markdown.
    CmdDescCopy,
    /// `/copy`: confirmation after a code block lands on the clipboard.
    CopyOk {
        lines: usize,
        chars: usize,
    },
    /// `/copy msg`: confirmation after the full reply markdown lands on the
    /// clipboard. Distinct from `CopyOk` so the hint says "reply" not "code
    /// block" — the user copied the whole message, not a fenced block.
    CopyOkMsg {
        lines: usize,
        chars: usize,
    },
    /// `/copy`: the last reply has no fenced code block to copy.
    CopyNoCodeBlock,
    /// `/copy msg`: the reply is empty/whitespace-only, so there is no message
    /// body to copy. Distinct from `CopyNoCodeBlock` so the hint can say
    /// "reply is empty" rather than "no code block".
    CopyMsgEmpty,
    /// `/copy N`: the requested index is out of range; `count` blocks exist.
    CopyBadIndex {
        count: usize,
    },
    /// `/copy`: the clipboard write failed (no arboard backend — headless/SSH).
    CopyFailed,
    /// Description for the `/save` slash command — exports the current
    /// conversation to a local markdown file.
    CmdDescSave,
    /// `/save`: the conversation was written to a file; `path` is the resolved
    /// path (display-only).
    SaveOk {
        path: &'a str,
    },
    /// `/save`: there are no conversation turns to export yet.
    SaveEmpty,
    /// `/save`: the filesystem write failed; `error` carries the underlying
    /// error message.
    SaveIoError {
        error: &'a str,
    },
    /// `/save`: the requested path's parent directory does not exist.
    SaveInvalidPath {
        path: &'a str,
    },
    /// `/save`: the target already exists and is NOT a markdown file — refused
    /// to overwrite it (likely a typo that would clobber source/config/data).
    SaveRefuseOverwrite {
        path: &'a str,
    },
    /// Hint shown after a code block is auto-copied to clipboard (issue #699).
    CodeBlockCopied,
    /// Description for the `/guide` slash command — asks atomcode-guide a question.
    CmdDescGuide,
    /// Description for the `/view` slash command — opens an overlay modal showing file content.
    CmdDescView,
    /// Description for the `/app` slash command — expose the session to the mobile App via relay.
    CmdDescApp,
    /// Description for the `/sync` slash command — attach to a live webui session.
    CmdDescSync,
    /// Description for the `/review` slash command — code review the current changes.
    CmdDescReview,
    /// Description for the `/goal` slash command — set an autonomous completion goal.
    CmdDescGoal,
    /// Description for the `/proxy` slash command — switch the outbound proxy mode.
    CmdDescProxy,
    /// Description for the `/todo` slash command — reprint the current task list.
    CmdDescTodo,
    CmdDescTeam,
    /// Description for the `/schedule` slash command — list local scheduled tasks.
    CmdDescSchedule,
    /// Description for the `/desktop` slash command.
    CmdDescDesktop,
    /// Description for the `/openrouter` slash command — connect via OpenRouter.
    CmdDescOpenrouter,
    /// `/desktop` — launching the found app (`name` = app, `path` = its location).
    DesktopOpening {
        name: &'a str,
        path: &'a str,
    },
    /// `/desktop` — app not found; point the user at the download URL.
    DesktopNotInstalled {
        url: &'a str,
    },
    /// `/desktop` — the app was found but the OS launch call failed.
    DesktopLaunchFailed {
        path: &'a str,
        err: &'a str,
    },
    /// `/todo` output when no todowrite call exists in the transcript yet.
    TodoNoList,
    /// `/todo` header line printed before the task list.
    TodoListHeader,
    /// `/todo add` used without any task text after it.
    TodoAddUsage,
    /// `/guide` menu header: "📖 AtomCode Guide — type /guide <question>"
    GuideMenuHeader,
    /// `/guide` menu: "Common topics:" section label
    GuideMenuTopics,
    /// `/guide` menu topic: getting started
    GuideMenuGettingStarted,
    /// `/guide` menu topic: switching models
    GuideMenuSwitchModel,
    /// `/guide` menu topic: using MCP
    GuideMenuMcp,
    /// `/guide` menu topic: skills and plugins
    GuideMenuSkills,
    /// `/guide` menu topic: memory feature
    GuideMenuMemory,
    /// `/guide` menu topic: background tasks
    GuideMenuBackground,
    /// `/guide` menu topic: context management
    GuideMenuContext,
    /// `/guide` menu topic: keyboard shortcuts
    GuideMenuKeybindings,
    /// `/guide` menu topic: configuration
    GuideMenuConfig,
    /// /guide menu tip: hint for users to type a question
    GuideMenuTip,
    /// /guide menu: documentation URL
    GuideMenuDocUrl,
    /// `/guide`: ask skill install already in progress, please wait
    CmdGuideInstalling,
    /// `/guide`: ask skill not installed, triggering auto-install
    CmdGuideAutoInstall,
    /// `/guide`: auto-invoke completed, now answering
    CmdGuideAutoInvoke {
        topic: &'a str,
    },
    /// `/guide`: install succeeded but ask skill still not found
    CmdGuideSkillNotFound,
    /// `/guide`: install failed, suggest manual install
    CmdGuideInstallFailed {
        error: &'a str,
    },
    /// `/paste` failed because the clipboard holds no image. Shown
    /// in scrollback as an error line so the user isn't left
    /// wondering whether the command did anything.
    CmdPasteNoImage,
    /// `/paste` on HarmonyOS (ohos): the system clipboard is not
    /// readable at all (arboard has no ohos backend, and the
    /// `ohos-pasteboard` CLI ships only in unreleased 7.0), so "no
    /// image" is misleading — point the user at the file-path workaround.
    CmdPasteNoImageOhos,

    // ── reasoning effort ──
    /// Rendered when the user tries to set reasoning_effort on a
    /// model that doesn't support it (only DeepSeek V4 / reasoner).
    ReasoningEffortNoEffect,

    // ── config save failed ──
    ConfigSaveFailed {
        error: &'a str,
    },

    // ── OnboardingWizard (multi-step first-run + `/welcome`). Spec:
    //    docs/superpowers/specs/2026-05-11-welcome-wizard-redesign-design.md
    OnboardingStepHeaderWelcome,
    OnboardingStepHeaderLanguage,
    OnboardingStepHeaderSetup,
    OnboardingPanelTitle,
    OnboardingIntroVersionLine {
        v: &'a str,
    },
    OnboardingIntroBullet1,
    OnboardingIntroBullet2,
    OnboardingIntroBullet3,
    OnboardingIntroPressEnter,
    OnboardingIntroCtrlC,
    OnboardingIntroCompactTagline,
    OnboardingLanguageTitleBilingual,
    OnboardingLanguagePrompt,
    OnboardingLanguageOptionAuto,
    OnboardingLanguageOptionEn,
    OnboardingLanguageOptionZhCn,
    OnboardingSetupTitle,
    OnboardingNavHint,
    OnboardingConfirmClear,
    CmdWelcomeDescription,

    /// Vision preprocessor success banner. Shown as a body line right
    /// after a VL turn finishes, in the form
    ///   `✓ VL recognised image, returned N chars`
    /// (English) /
    ///   `✓ VL 识别图片成功，返回 N chars`
    /// (zh-CN). The model key trails as a dim suffix in the renderer
    /// — kept out of this message so the wrapper styling stays
    /// renderer-side.
    VisionPreprocessSuccess {
        char_count: usize,
    },

    /// The tail a lid's folded row ends with — `点击展开`, in the terminal's own
    /// foreground. A lid is a one-line stand-in for a detail — a thought, a VL
    /// caption, an injected block — and the ones with no identity of their own
    /// have to say that they open.
    LidExpandHint,
    /// The tail a lid's *open* row ends with — `点击收起`. The lid stays on top
    /// when the body is out (`ModelThought`), and it is still the thing to click
    /// to put that body away, so it says so rather than relying on the reader
    /// having watched it open.
    LidCollapseHint,

    /// VL preprocessing failed — shown as a warning. `reason` is the underlying
    /// error; the driver restores the images so the user can retry.
    VisionPreprocessFailed {
        reason: &'a str,
    },

    /// TurnComplete separator summary, e.g.
    ///   `✓ Shipped · 3 rounds · 2 tools · 6.8s · 285 tokens`
    /// `done` is a playful English verb from `DONE_LABELS` — kept
    /// English in every locale because translated cute verbs read
    /// awkward; the structural words (`rounds`/`tools`/`tokens`)
    /// localise. `duration` is a pre-formatted human string (e.g.
    /// "6.8s").
    TurnSummary {
        done: &'a str,
        turn_count: usize,
        tool_call_count: usize,
        duration: &'a str,
        total_tokens: usize,
        /// Cache-hit ratio over the turn's input, if reported. `Some(n)` appends
        /// `· n% cached`; `None` appends nothing.
        cached_pct: Option<u8>,
    },

    /// Turn-end summary when the turn terminated in an error (the red
    /// error line is rendered separately, just above this). Same stats
    /// as `TurnSummary` but with a ✗ marker and a neutral "stopped"
    /// label instead of a celebratory verb — otherwise an errored turn
    /// reads as `✓ Nailed it` right under its own error message.
    TurnSummaryError {
        turn_count: usize,
        tool_call_count: usize,
        duration: &'a str,
        total_tokens: usize,
        /// Short failure cause FOLDED into the separator (`✗ 已中断：<reason> · …`).
        /// Bound to the always-visible summary because the standalone mid-turn
        /// error line can be clobbered by a real terminal's Streaming→Idle redraw.
        /// `None` on resume replay (the reason is live-only, not persisted).
        reason: Option<&'a str>,
    },

    /// Turn-end summary for a hard local security-policy denial. This is
    /// intentionally distinct from cancellation and provider failure: the
    /// runtime stopped the turn deliberately and preserved a valid transcript.
    TurnSummaryPolicyDenied {
        turn_count: usize,
        tool_call_count: usize,
        duration: &'a str,
        total_tokens: usize,
        /// Optional driver-owned, sanitized reason folded into the terminal line.
        reason: Option<&'a str>,
    },

    // ── OAuth login chrome (/login + /codingplan share these) ──
    /// Header above the QR block when scanning with WeChat is the
    /// expected flow. Includes the leading "  " indent and trailing
    /// "\n\n" paragraph break that the caller used to inline.
    LoginQrHeader,
    /// Separator + URL prelude shown below the QR block when both
    /// QR and URL fallback are available. Leading "\n\n  " and
    /// trailing "\n  " are part of the template.
    LoginUrlAfterQr,
    /// QR + URL both unavailable (Unicode-incapable terminal AND a
    /// platform where URL-based login doesn't work, e.g. OHOS).
    LoginNoQrNoUrl,
    /// URL-only header when QR can't render but URL login works.
    /// Leading "  " indent and trailing "\n  " before the URL.
    LoginUrlOnly,
    /// Footer line: "Press ESC to cancel" with surrounding
    /// blank-line padding.
    LoginCancelHint,

    // ── /context report ──
    CtxUsageHeader,
    CtxUsageNoTurns,
    CtxUsageWaiting,
    CtxProvider,
    CtxCtxName,
    CtxLabelSystemPrompt,
    CtxLabelToolDefs,
    CtxLabelColdZone,
    CtxLabelMessages,
    CtxLabelFree,
    CtxMessagesInWindow {
        n: usize,
    },
    CtxSystemPromptHeader,
    CtxSystemPromptEmpty,
    /// Used in the "used/window tokens (pct)" line below the bar.
    CtxTokensSuffix,

    // ── /compact ──
    /// The request waits on a summary being written.
    CompactingHistory,
    /// A request that did not fit was made smaller, and by what.
    OverflowReduced {
        what: &'a str,
        action: &'a str,
        before: u64,
        after: u64,
        step: u32,
        max: u32,
    },
    OverflowWouldNotFit,
    OverflowRefused,
    OverflowToolOutputReduced,
    OverflowPartialExcerpts,
    OverflowSummaryDone,
    CompactSummaryFailed,
    CompactSummaryTimedOut,
    CompactSummaryContextExceeded,
    CompactSummaryIncomplete,
    CompactSummaryRequestFailed,
    CompactSummaryAuthenticationFailed,
    CompactSummaryRequestRejected,
    CompactSummaryRateLimited,
    CompactNotSmaller,
    /// `not_smaller` with nothing committed: says why nothing changed without
    /// asking the user to fix a cause they cannot act on.
    CompactNotSmallerRetained,
    CompactDiagnosticRetained {
        reason: &'a str,
        before: usize,
        after: usize,
    },
    /// `[compaction].summary_model` could not write this summary, and why.
    CompactSummaryModelReplaced {
        model: &'a str,
        reason: &'a str,
    },
    CompactDiagnosticReduced {
        reason: &'a str,
        before: usize,
        after: usize,
    },
    CompactNothingShort,
    CompactStarting,
    CompactInterrupted,
    CompactUnavailableDuringSync,
    CompactUnavailableDuringResync,
    LocalRuntimeRestorePending,
    LocalRuntimeRestoreTimedOut,
    CompactNothingNoSavings {
        before: &'a str,
        after: &'a str,
    },
    CompactDropped {
        messages: usize,
        before: &'a str,
        after: &'a str,
    },
    /// Footer spinner label while a compaction's LLM summary runs (slow tier).
    Compacting,
    /// Spinner label variant when the compaction summary has stalled (>20s).
    CompactingSlow,
    /// Scrollback marker for a committed drain+summarize compaction (auto or
    /// manual). `messages` = exact count summarized; `before`/`after` = raw
    /// token-estimate strings (e.g. "48.2K") — the `~` marker is added by the
    /// i18n format string, not by the caller.
    CompactMarkDrain {
        messages: usize,
        before: &'a str,
        after: &'a str,
    },
    /// Scrollback marker for a committed in-place stub fold (tool results
    /// collapsed, no messages dropped). `saved` = raw token-estimate string;
    /// the `~` marker is added by the i18n format string, not by the caller.
    CompactMarkStub {
        saved: &'a str,
    },
    /// Acknowledgement for a MANUAL `/compact` that committed but only shaved a
    /// negligible amount (a tiny stub fold). Reads as a clean "nothing to do"
    /// so it doesn't look like a "success" the way `CompactMarkStub` does, and
    /// avoids the misleading "conversation is short" wording.
    CompactNegligibleSavings,

    // ── /goal ──
    /// The full `/goal help` usage block (header + Usage + Notes).
    GoalHelp,
    /// `/goal` / `/goal status` while a goal is active. `condition` is the goal
    /// text; `round`/`mins`/`secs` are the live progress counters.
    GoalStatus {
        condition: &'a str,
        round: u32,
        mins: u64,
        secs: u64,
    },
    /// `/goal status` (or bare `/goal`) when no goal is active.
    GoalNoActive,
    /// Confirmation line after `/goal clear` (and its aliases).
    GoalCleared,

    // ── /loop ──
    /// `/loop` / `/loop status` while a loop is active. `label` is the loop
    /// description (e.g. "30s · /foo"), `round`/`mins`/`secs` are counters.
    LoopStatus {
        label: &'a str,
        round: u32,
        mins: u64,
        secs: u64,
    },
    /// `/loop status` (or bare `/loop`) when no loop is active.
    LoopNoActive,
    /// Confirmation line after `/loop stop` (and its aliases).
    LoopCleared,
    /// Mid-loop turn-separator banner: `⚡ loop round N · stats`.
    /// `round` is the 1-based round number; `stats` is the pre-formatted
    /// stats string (tools · duration · tokens · cached%).
    LoopRound {
        round: u32,
        stats: &'a str,
    },
    /// Emitted by `handle_loop_decision` when the consecutive-failure limit
    /// is reached and the interval loop auto-stops.
    LoopStopped,
    /// End-of-loop banner emitted by the `LoopUpdate { active: false }` handler
    /// when the loop ends with a non-cancellation reason.
    /// `reason` is the internal English identifier from CodingRuntime's loop controller
    /// (e.g. "completed", "round limit (10)") — kept English as-is.
    LoopEnded {
        reason: &'a str,
    },
    /// One-line hint shown when a `/loop` is armed: the loop is a live-only
    /// construct and does NOT survive a restart/resume (persistence deferred).
    LoopNoPersistHint,
    /// Description for the `/loop` slash command (shown in `/help`).
    CmdDescLoop,

    /// Surfaced when the user pastes/attaches an image but the active
    /// model can't accept images AND no `vision_preprocessor_provider`
    /// is configured. `model` is the current model identifier.
    ModelNoImageSupport {
        model: &'a str,
    },

    /// Like `ModelNoImageSupport`, but a `vision_preprocessor_provider` IS
    /// configured — it just doesn't resolve (typo'd / removed name). Names the
    /// offending value so the user fixes the name instead of thinking they
    /// never set it. `model` = current model; `provider` = unresolvable value.
    VisionPreprocessorUnresolvable {
        model: &'a str,
        provider: &'a str,
    },

    // ── --dangerously-skip-permissions / -y ──
    /// Scrollback warning banner when --dangerously-skip-permissions is active
    /// in TUI mode. Includes leading "⚠ " and trailing "\n".
    BypassWarningBanner,
    /// Headless-mode stderr warning when --dangerously-skip-permissions is active.
    BypassWarningHeadless,

    // ── admin / root privilege warning ──
    /// TUI scrollback warning when AtomCode is running as admin/root.
    /// Includes leading "⚠ " and trailing "\n".
    AdminWarningBanner,
    /// Headless-mode stderr warning when running as admin/root.
    AdminWarningHeadless,

    /// Confirmation hint after the first Ctrl+C on an empty buffer.
    /// "  (press Ctrl+C again to exit)\n" — leading indent + trailing
    /// newline are part of the template.
    CtrlCAgainToExit,

    /// Discovery hint after the first bare Esc on an empty idle buffer.
    /// A second Esc within the window rolls the conversation back a turn.
    /// "  (press Esc again to undo last turn)\n" — leading indent +
    /// trailing newline are part of the template.
    EscAgainToUndo,

    /// Footer discoverability hint shown while the input starts with `!` — a
    /// `!<cmd>` line runs a local shell command directly (user-invoked bash).
    BashInputHint,

    /// Footer affordance shown the instant the input is a BARE `!` (no command
    /// yet) — signals the user has entered `!` shell mode, before `BashInputHint`
    /// ("Enter to run…") takes over once a command is typed.
    ShellModeHint,

    /// Header for the transient list of mid-turn messages waiting for the next
    /// model/tool boundary. Also documents the Esc interrupt-and-send action.
    PendingMessagesTitle,
    /// Runtime termination prevented Esc-held messages from being replayed.
    PendingMessagesNotSent {
        count: usize,
    },

    /// Startup hint shown on terminals where Kitty CSI-u keyboard
    /// disambiguation isn't available, telling the user the
    /// guaranteed-works `\<Enter>` multi-line trick. Multi-line
    /// payload with leading indent + trailing paragraph break.
    HintMultiLineInput,

    // ── /bg (background sessions) ──
    /// Help text for `/bg help`. Multi-line string with leading indent
    /// and trailing newlines baked in.
    BgHelp,
    /// Prefix on the person's own line in a stored session's preview.
    /// 预览开头那一行:这个会话最后用的是哪个模型。
    PreviewModel {
        model: &'a str,
    },
    PreviewSaid,
    /// Prefix on the agent's line in the same preview.
    PreviewAnswered,
    /// Empty state for `/bg list`.
    BgListEmpty,
    /// Table header for `/bg list`. Trailing newline baked in.
    BgListHeader,
    /// Row format for `/bg list`. `state` is the localised state label,
    /// `age` is the humanised age string, `summary` is the session name.
    BgListRow {
        slot: usize,
        short_id: &'a str,
        state: &'a str,
        age: &'a str,
        summary: &'a str,
    },
    /// Localised label for `RuntimeState::Running`.
    BgStateRunning,
    /// Localised label for `RuntimeState::Idle`.
    BgStateIdle,
    /// Localised label for `RuntimeState::Done`.
    BgStateDone,
    /// Localised label for `RuntimeState::Cancelled`.
    BgStateCancelled,
    /// Localised label for `RuntimeState::Error`.
    BgStateError,
    /// Age string: less than 60 seconds.
    BgAgeNow,
    /// Age string: minutes. `n` is the number of minutes.
    BgAgeMinutes {
        n: u64,
    },
    /// Age string: hours. `n` is the number of hours.
    BgAgeHours {
        n: u64,
    },
    /// Age string: days. `n` is the number of days.
    BgAgeDays {
        n: u64,
    },
    /// Error: too many background slots. `max` is the slot limit.
    BgSlotLimitReached {
        max: usize,
    },
    /// Output after `/bg` sends the current session to background.
    /// `new_id` is the new foreground session short id,
    /// `slot` is the background slot number,
    /// `old_id` is the backgrounded session short id,
    /// `state` is the localised runtime state.
    BgBackgroundCurrent {
        new_id: &'a str,
        slot: usize,
        old_id: &'a str,
        state: &'a str,
    },
    /// Error: invalid slot number. `slot` is the requested slot,
    /// `available` is the number of available slots.
    BgInvalidSlot {
        slot: usize,
        available: usize,
    },
    /// Error: background slot has no runtime client.
    BgNoRuntimeClient,
    /// Output after `/bg <N>` resumes a background session.
    /// `slot` is the resumed slot, `short_id` is the session short id.
    BgResumed {
        slot: usize,
        short_id: &'a str,
    },
    /// When resuming moves the previous foreground into a background slot.
    /// `slot` is the new background slot number.
    BgPreviousForegroundMoved {
        slot: usize,
    },
    /// Output after `/bg drop <N>`. `slot` is the dropped slot,
    /// `short_id` is the session short id.
    BgDropped {
        slot: usize,
        short_id: &'a str,
    },
    /// Output after `/background <task>` starts a one-shot task.
    /// `slot` is the background slot, `short_id` is the session short id.
    BgTaskStarted {
        slot: usize,
        short_id: &'a str,
    },
    /// Background task timed out. `secs` is the timeout in seconds.
    BgTaskTimedOut {
        secs: u64,
    },
    /// Background task internal error. `error` is the error message.
    BgTaskError {
        error: &'a str,
    },
    /// Background task was cancelled.
    BgTaskCancelled,
    /// Background task finished but produced no summary text.
    BgTaskNoSummary,

    // CLI atomcode --help i18n
    CliAbout,
    CliAboutLogin,
    CliAboutLogout,
    CliAboutStatus,
    CliAboutUpgrade,
    CliAboutRollback,
    CliAboutMcp,
    CliAboutDaemon,
    CliAboutWebui,
    CliAboutTelemetry,
    CliAboutPlugin,
    CliAboutUninstall,
    CliAboutSetup,
    CliAboutHooks,
    CliAboutHooksList,
    CliAboutHooksTest,
    CliAboutHooksPaths,
    CliAboutPluginMarketplace,
    CliAboutPluginInstall,
    CliAboutPluginUninstall,
    CliAboutPluginList,
    CliAboutMarketplaceAdd,
    CliAboutMarketplaceRemove,
    CliAboutMarketplaceUpdate,
    CliAboutMarketplaceList,
    CliAboutMcpAdd,
    CliAboutMcpAddGithubOauth,
    CliAboutMcpLogin,
    CliAboutMcpLogout,
    CliAboutTelemetryStatus,
    CliAboutTelemetryEnable,
    CliAboutTelemetryDisable,
    CliAboutTelemetryDump,
    CliAboutTelemetryClear,
    CliHelpContinue,
    CliHelpProvider,
    CliHelpModel,
    CliHelpLang,
    CliHelpConfig,
    CliHelpDir,
    CliHelpPrompt,
    CliHelpPromptFile,
    CliHelpImage,
    CliHelpVerbose,
    CliHelpDev,
    CliHelpNoTelemetry,
    CliHelpDangerouslySkipPermissions,
    CliHelpForce,
    CliHelpPortDaemon,
    CliHelpClient,
    CliHelpIdleTimeout,
    CliHelpPortWebui,
    CliHelpHost,
    CliHelpUninstallYes,
    CliHelpUninstallPurge,
    CliHelpUninstallKeepData,
    CliHelpUninstallDryRun,
    CliHelpMcpGlobal,
    CliHelpMcpDir,
    CliHelpMcpName,
    CliHelpHooksTestName,
    CliHelpPluginSpec,
    CliHelpMarketplaceUrl,
    CliHelpMarketplaceName,
    CliHelpMcpCommand,
    /// About for the built-in help subcommand.
    CliAboutHelp,

    // ── /usage modal ──
    /// Tab label: current rate-limit window.
    UsageTabCurrent,
    /// Tab label: 60-day token/request overview.
    UsageTabOverview,
    /// Tab label: per-model breakdown.
    UsageTabModels,
    /// Title line on the Current tab ("Rate-limit window").
    UsageCurrentTitle,
    /// "Resets in HH:MM:SS". `hms` is the pre-formatted countdown string.
    UsageResetsIn {
        hms: &'a str,
    },
    /// "{hours}-hour rolling window" hint below the reset countdown.
    UsageWindowHours {
        hours: i32,
    },
    /// Shown on Current tab when window data is unavailable.
    UsageWindowUnavailable,
    /// Label: "Favorite model".
    UsageStatFavorite,
    /// Label: "Total tokens".
    UsageStatTotal,
    /// Label: "Requests".
    UsageStatRequests,
    /// Label: "Active days".
    UsageStatActiveDays,
    /// Label: "Most active day".
    UsageStatMostActive,
    /// Label: "Longest streak".
    UsageStatLongestStreak,
    /// Label: "Current streak".
    UsageStatCurrentStreak,
    /// Heat-map legend: "Less" (left side of ramp).
    UsageHeatLess,
    /// Heat-map legend: "More" (right side of ramp).
    UsageHeatMore,
    /// Title line on the Models tab.
    UsageModelsTitle,
    /// Shown when usage data is unavailable (Overview / Models tabs).
    UsageNoData,
    /// Footer navigation hint inside the /usage modal.
    UsageFooterHint,
    /// Shown when the fetch failed and we have an error string.
    UsageFetchFailed {
        error: &'a str,
    },
    /// Plan section title on the Current tab.
    UsagePlanTitle,
    /// Plan status label when active (status == 1).
    UsagePlanActive,
    /// Plan status label when expired (status != 1).
    UsagePlanExpired,
    /// "Claimed {claimed} · Expires {expires}" line.
    UsagePlanClaimedExpires {
        claimed: &'a str,
        expires: &'a str,
    },
    /// "Remaining {remaining}/{total} days" line.
    UsagePlanRemaining {
        remaining: i32,
        total: i32,
    },
    /// Brief confirmation shown after Ctrl+S copy.
    UsageCopied,

    // ── CodingRuntime provider init ──
    /// Frame for a provider/engine init failure surfaced to the driver.
    /// `detail` carries the underlying cause (often `GatewayAuthUnavailable`).
    ProviderInitFailed {
        detail: &'a str,
    },
    /// Calm advisory (yellow) when a provider build fails purely because the
    /// user isn't logged in — the expected state right after `/logout` or on a
    /// fresh launch before `/login`. Replaces the alarming red init-failure line.
    ProviderInitNeedsLogin,
    /// Calm advisory (yellow) for a SOURCE (open-source) build whose default
    /// provider is the AtomGit gateway: the request-signer is a placeholder, so
    /// no /login fixes it. Points at `/provider` (own api_key) or the official
    /// build. Replaces the red "模型初始化失败" that reads like a crash.
    ProviderInitSourceBuild,
    /// The configured `base_url` is an AtomGit gateway that this (open-source)
    /// build can't sign requests for. Points the user at the official binary
    /// or a plain OpenAI-compatible endpoint.
    GatewayAuthUnavailable {
        base_url: &'a str,
    },

    /// Short acknowledgement; the goal condition is already in the user message.
    GoalStarted,
    // ── streaming liveness (atomcode-tuix spinner) ──
    /// Spinner hint shown when a streaming response has gone silent past the stall
    /// threshold. A silent stretch is OFTEN legitimate (slow first-byte prefill or
    /// long high-effort reasoning at large context), so the text makes NO judgment
    /// about speed — labelling it "slow" reads as a malfunction ("is it stuck?")
    /// when it usually isn't. The elapsed timer already conveys duration; this adds
    /// only the one thing not otherwise surfaced mid-stream — that esc cancels.
    StreamStalled,
    StreamRecoveryRunning {
        attempt: u32,
        max_attempts: u32,
    },
    StreamRecoverySucceeded,
    StreamRecoveryRetry {
        attempt: u32,
        max_recoveries: u32,
        delay_secs: u64,
    },
    StreamRecoveryExhausted {
        max_recoveries: u32,
    },
    StreamRecoveryUnsafeTools,
    StreamRecoveryNoProgress,
    /// Notice when received output is preserved and bounded continuation begins.
    StreamRecoveryPreserved {
        max_recoveries: u32,
    },
    /// Labels for model-visible context the person did not type. The line they
    /// prefix is drawn muted, because the one thing it must never look like is
    /// the person speaking.
    ContextFromPeer,
    ContextFromMemory,
    ContextFromReminder,
    ContextFromContinuation,
    ContextFromCompaction,
    OutputTruncationRunning {
        attempt: u32,
        max_attempts: u32,
    },
    OutputTruncationHeader,
    OutputTruncationQuestion,
    OutputTruncationContinue,
    OutputTruncationContinueDesc,
    OutputTruncationStop,
    OutputTruncationStopDesc,

    // ── legacy Windows console (conhost) one-shot hint ──
    /// Shown once at startup ONLY on the classic Windows console host
    /// (`TerminalCaps::legacy_conhost`), never on Windows Terminal or any
    /// other terminal. Legacy conhost snaps the viewport back to the bottom
    /// on every write, so the live footer repaint during a running task
    /// makes scrolling up to read history impossible until the task ends.
    /// This is a conhost limitation we don't fix in-app — the hint tells the
    /// user that scrolling resumes when the task finishes, and that Windows
    /// Terminal has no such limitation.
    ConhostScrollHint,

    // ── the new front end's launcher (`atomcode-cli`) ──
    SettingAcceptsOptionalBool,
    AppliesNow,
    AppliesNextTurnCli,
    AppliesAgentReassemble,
    AppliesCapabilityReprepare,
    AppliesNextStartup,
    AppliesNextWebuiStart,
    NoSuchSettingCli {
        id: &'a str,
    },
    ConfigFileUnreadable {
        error: &'a str,
    },
    SettingValueRejected {
        value: &'a str,
        error: &'a str,
    },
    ApiErrorRetrying {
        reason: &'a str,
        seconds: u64,
        attempt: u32,
        max: u32,
    },
    VisionRecognised {
        model: &'a str,
        text: &'a str,
    },
    VisionFailed,
    TurnNotStoredCli {
        why: &'a str,
    },

    // ── resuming from the shell (`atomcode-cli`) ──
    ResumeHint {
        cmd: &'a str,
    },
    /// [`Msg::ResumeHint`] for a session the exit stopped in the background: the
    /// same command, said so that it is not read as the conversation in front.
    ResumeHintBackground {
        cmd: &'a str,
    },

    // ── the agent catalog's own commands, as a front end draws them ──
    //
    // The rows a runtime capability mounts
    // (`crates/atomcode-coding/src/host_rows.rs`,
    // `crates/atomcode-harness/src/plugins/capabilities.rs`) build their
    // `CommandDescription` at `describe()` time by reading these, so a slash
    // menu's gloss follows `/language` without a restart. The `…Usage` sibling
    // is the argument hint a menu draws beside the name.
    CmdCatalogWorktree,
    CmdCatalogWorktreeUsage,
    WorktreeReturned {
        path: &'a str,
    },
    WorktreeDirty {
        name: &'a str,
    },
    /// Other worktrees lie inside the one to be removed.
    WorktreeHoldsOthers {
        name: &'a str,
        others: &'a str,
    },
    /// The conversation moved to `path` and could not be moved back.
    WorktreeLeftFor {
        path: &'a str,
    },
    WorktreeHelp,
    CmdCatalogInit,
    CmdCatalogWorklog,
    CmdCatalogWorklogUsage,
    CmdCatalogGoal,
    CmdCatalogGoalUsage,
    CmdCatalogLoop,
    CmdCatalogLoopUsage,
    CmdCatalogQueue,
    CmdCatalogQueueUsage,
    CmdCatalogPolicy,
    CmdCatalogReview,
    CmdCatalogSkills,
    CmdCatalogSkillsUsage,
    CmdSkillsHelp,
    CmdSkillsListOption,
    CmdSkillsHistory,
    CmdSkillUsed {
        count: usize,
        turn: u64,
    },
    CmdSkillReload {
        name: &'a str,
        turn: u64,
    },
    CmdSkillUnknownExplicit {
        name: &'a str,
    },
    CmdSkillSpellingSuggestion {
        candidates: &'a str,
    },
    CmdSkillTaskSpelling {
        word: &'a str,
        candidates: &'a str,
    },
    CmdCatalogSkillsEmpty,
    CmdCatalogSkillDirs,
    CmdCatalogSkillDiagnostics,
    /// The hint on a user-invoked skill's own row; its gloss is the skill's.
    CmdCatalogSkillUsage,
    /// A disk command with its own template, separate from a same-named skill.
    CmdCatalogPromptCommandUsage,
    CmdCatalogMemory,
    CmdCatalogMemoryUsage,
    CmdCatalogRemember,
    CmdCatalogRememberUsage,
    CmdCatalogForget,
    CmdCatalogForgetUsage,
    /// The QR line for WebUI access through the relay: the URL, then whatever
    /// the launcher already said about the local address.
    RelayQrHint {
        url: &'a str,
        detail: &'a str,
    },
    /// The relay did not come up; the local address still works.
    RelayNotStarted {
        error: &'a str,
    },
    RelayInvalidAddress,
    RelayHttpsRequired,
    RelayStartCancelled,
    RelayConnectTimeout,
    RelayInitFailed,
    RelayUnreachable,
    RelayWebuiNotEnabled,
    RelayClientStartFailed,
    RelayClientExited {
        log: &'a str,
    },
    RelayGlibcMissing {
        symbols: &'a str,
        log: &'a str,
    },
    // External-agent asset migration (see
    // docs/plans/2026-11-17-external-agent-asset-migration-design.md).
    MigrationSkillActive,
    MigrationSkillRejected {
        reason: &'a str,
    },
    MigrationSkillOverridden {
        name: &'a str,
    },
    MigrationUnreadableFile {
        reason: &'a str,
    },
    MigrationSkillDepthLimit,
    MigrationSkillSymlinkCycle,
    MigrationSkillMdNotAFile,
    MigrationSkillCopyable {
        target: &'a str,
    },
    MigrationSkillNotInEffect,
    /// The file itself cannot be parsed, so copying it over would only move
    /// the failure — the registry never looked at this file.
    MigrationForeignUnparseable,
    /// The entry is a symlink whose target is gone.
    MigrationBrokenLink,
    /// The entry is there, but it is not a regular file (a FIFO, a socket).
    MigrationNotARegularFile,
    /// The tree root is there, but it is not a directory we can walk.
    MigrationNotADirectory,
    /// **The report's own walk** hit the grouping-depth limit — the skill
    /// loader never looked at this tree.
    MigrationReportDepthLimit,
    /// **The report's own walk** found a symlink cycle — the skill loader
    /// never looked at this tree.
    MigrationReportSymlinkCycle,
    /// The entry is there, but it is not something the loader can use. The
    /// loader never treated it as a skill at all.
    MigrationReportEntryUnusable {
        reason: &'a str,
    },
    // External-agent asset migration (see
    // docs/plans/2026-11-17-external-agent-asset-migration-design.md).
    MigrationInstructionsActive,
    MigrationInstructionsCopyable {
        target: &'a str,
    },
    MigrationInstructionsShadowed {
        by: &'a str,
    },
    MigrationInstructionsEmpty,
    MigrationPermissionsActive,
    MigrationPermissionsNeedTrust,
    MigrationPermissionsCopyable {
        target: &'a str,
    },
    MigrationMcpCopyable {
        count: usize,
        target: &'a str,
    },
    MigrationMcpActive {
        count: usize,
    },
    MigrationMcpAllDisabled {
        count: usize,
    },
    MigrationMcpRemoteNotCopyable,
    MigrationRulesRejected,
    MigrationHooksCopyable {
        target: &'a str,
    },
    MigrationProviderCopyable {
        base_url: &'a str,
        key: &'a str,
    },
    MigrationProviderNameUnusable {
        name: &'a str,
    },
    MigrationProviderProtocolUnsupported {
        protocol: &'a str,
    },
    MigrationProviderNothingToConnectTo,
    MigrationCredentialHasDollar,
    MigrationCredentialReferenceUnsupported,
    MigrationClaudeAuthAmbiguous,
    MigrationProjectConfirmationRequired,
    MigrationOpencodePlaintextCredentials,
    MigrationAgentsBlocked,
    MigrationPluginsBlocked,
    MigrationSessionsBlocked {
        count: usize,
    },
    MigrationUnreadableConfig,
    MigrationReportEmpty,
    MigrationSummary {
        total: usize,
        active: usize,
        imported: usize,
        actionable: usize,
        blocked: usize,
    },
    MigrationStatusActive,
    MigrationStatusImported,
    MigrationStatusActionable,
    MigrationStatusBlocked,
    MigrationAlreadyImported,
    MigrationImportDone {
        imported: &'a str,
    },
    MigrationImportSkipped {
        skipped: &'a str,
    },
    MigrationImportNone,
    MigrationProvidersUnreadable {
        reasons: &'a str,
    },
    MigrationImportAlreadyThere {
        already: &'a str,
    },
    MigrationImportConflict {
        id: &'a str,
    },
    MigrationImportConfirm {
        id: &'a str,
        protocol: &'a str,
        endpoint: &'a str,
        models: &'a str,
        /// What will happen to the credential: `plaintext`, `env:NAME`, or
        /// `none`. The prompt must say which — the person is agreeing to
        /// copy a literal secret into a file, not to "import a key".
        credential: &'a str,
        /// The file the account will be written into.
        destination: &'a str,
        source: &'a str,
    },

    // ── `atomcode webui --install-service` and its siblings ──
    //
    // Terminal output for the resident WebUI service. It lives here rather than
    // as literals in `cli/webui_service.rs` because the same switch behind
    // `/language` decides what a terminal prints, and the gate that keeps the
    // screen honest counts the launcher too.
    WebuiResidentNoRelay,
    WebuiForegroundHint,
    WebuiLegacyItemUnreadable {
        name: &'a str,
    },
    WebuiLockBusy,
    WebuiResidentRunning {
        url: &'a str,
    },
    WebuiResidentOpened {
        url: &'a str,
    },
    WebuiResidentRunningManually {
        url: &'a str,
    },
    WebuiCannotStopProcess {
        binary: &'a str,
        pids: &'a str,
    },
    WebuiCannotReplace {
        target: &'a str,
    },
    WebuiRolledBack,
    WebuiRestoredPort {
        port: u16,
    },
    WebuiRestoredNotStarted {
        port: u16,
        log: &'a str,
    },
    WebuiRollbackFailed {
        error: &'a str,
    },
    WebuiFixedPortRequired,
    WebuiPortInUse {
        port: u16,
    },
    WebuiReadLoginItemFailed,
    WebuiReadLegacyItemFailed,
    WebuiInstallFailed {
        note: &'a str,
    },
    WebuiNotListening {
        port: u16,
        log: &'a str,
    },
    WebuiInstalled {
        opened: &'a str,
    },
    WebuiStillRunning {
        dir: &'a str,
        login_item: &'a str,
    },
    WebuiLoginItemUnregistered,
    WebuiLoginItemNotUnregistered,
    WebuiCannotRemoveDir {
        dir: &'a str,
    },
    WebuiUnregisterFailed,
    WebuiUninstalled,
    WebuiStateRegistered,
    WebuiStateMissing,
    WebuiStateUnknown {
        why: &'a str,
    },
    WebuiStatusRunning {
        version: &'a str,
        url: &'a str,
    },
    WebuiVersionUnknown,
    WebuiStatusNotRunning,
    WebuiStatusWithLegacyItem {
        registered: &'a str,
    },
    WebuiStatusLegacyUnreadable {
        registered: &'a str,
        error: &'a str,
    },
    WebuiStatus {
        registered: &'a str,
        port: u16,
        running: &'a str,
        binary: &'a str,
        log: &'a str,
    },
    WebuiServiceLoopbackOnly,
    UninstallAborted {
        error: &'a str,
    },
    // ── CLI subcommands: cloud / git-auth / telemetry / review / grape ──
    CloudEnabled,
    CloudDisabled,
    CloudDoctorChecksOk,
    CloudDoctorBundledOk,
    CloudNpmMissing,
    CloudNodeMissing,
    CloudNpmUnavailable,
    CloudNodeTooOld,
    CloudDepsIncomplete,
    CloudNpmRunFailed,
    CloudDepsInstallFailed,
    CloudNotEnabled,
    /// The dependencies fragment of the `cloud status` output, already localized.
    CloudDependencies {
        dependencies: &'a str,
    },
    CloudStatus {
        state: &'a str,
        approval: &'a str,
        bundled: &'a str,
    },
    CloudStateNotEnabled,
    CloudStateDisabled,
    CloudStateEnabled,
    CloudDepsReady,
    CloudDepsNotReady,
    CloudApprovalGranted,
    CloudApprovalNone,

    GitAuthRemembered,
    GitAuthLoaded {
        count: usize,
    },
    /// The screen loads registered keys behind itself; said only on failure.
    GitAuthAutoLoadFailed,
    /// Registering a key needs an agent the system can identify.
    GitAuthAgentUnidentified,
    GitAuthForgotten,
    GitAuthPassphrasePrompt,
    /// Shown when `git-auth remember` is driven through a pipe instead of a
    /// real terminal — the passphrase is never accepted that way.
    GitAuthRememberTerminalOnly,
    GitAuthSshAgent {
        agent: &'a str,
    },
    GitAuthRegistered {
        registered: usize,
        pending_cleanup: usize,
    },
    GitAuthSockInherited {
        inherited: &'a str,
    },
    GitAuthCredHelper {
        helper: &'a str,
    },
    GitAuthLocalOnly,
    GitAuthHelperCaveat,
    GitAuthUnattendedSsh,
    GitAuthHttpsAdvice,

    TelemetryTracked {
        events: u64,
    },
    TelemetryDropped {
        mpsc: u64,
        disk: u64,
    },
    TelemetryStatusEnabled,
    TelemetryStatusDisabled {
        reason: &'a str,
    },
    TelemetryStatusConfig {
        enabled: &'a str,
        path: &'a str,
    },
    TelemetryStatusQueue {
        events: u64,
        segments: usize,
        kb: &'a str,
    },
    TelemetryStatusPartial {
        segments: usize,
        kb: &'a str,
    },
    TelemetryStatusQueueEmpty,
    TelemetryStatusEndpoint {
        endpoint: &'a str,
    },
    TelemetryStatusSchema {
        version: u32,
    },
    TelemetryStatusSent {
        segments: u64,
        kb: &'a str,
        last: &'a str,
    },
    TelemetryEnabled,
    TelemetryDisabled,
    TelemetryQueueEmpty,
    TelemetryQueueAlreadyEmpty,
    TelemetryClearedSkipped {
        removed: usize,
        skipped: usize,
    },
    TelemetryCleared {
        removed: usize,
    },
    TelemetryNoLegacy,
    TelemetryRecovered {
        recovered: usize,
    },

    ReviewNoChanges,
    ReviewTrace {
        label: &'a str,
        model: &'a str,
    },
    ReviewTraceSummary {
        calls: usize,
        profile: &'a str,
    },
    ReviewIncomplete,
    ReviewClean,
    ReviewerSummary {
        text: &'a str,
    },

    GrapeDisconnected,

    // ── atomcode uninstall (interactive flow) ──
    UninstallFound {
        count: usize,
    },
    UninstallKillPrompt,
    UninstallKillFailed {
        pid: u32,
        error: &'a str,
    },
    UninstallKillFailedContinuing {
        pid: u32,
        error: &'a str,
    },
    UninstallDryRun,
    UninstallGroupBinaryLabel,
    UninstallGroupCredentialsLabel,
    UninstallGroupStateLabel,
    UninstallGroupRestLabel,
    UninstallGroupBinaryQ,
    UninstallGroupCredentialsQ,
    UninstallGroupStateQ,
    UninstallWillRemove,
    UninstallKeep,
    UninstallGroupDeclined,
    UninstallBanner,
    UninstallNoTty,
    UninstallBinaryRequired,
    UninstallAbortedProcesses,
    UninstallLockFailed {
        error: &'a str,
    },
    ReviewTokens {
        prompt: u32,
        completion: u32,
        cached: u32,
    },
    TelemetryLastNever,
    TelemetryLastSeconds {
        secs: u64,
    },
    TelemetryLastMinutes {
        mins: u64,
    },
    TelemetryLastHours {
        hours: u64,
    },
    CloudNonRegularFile {
        path: &'a str,
    },
    CloudReadFailed {
        path: &'a str,
    },
    CloudMcpInvalidJson,
    CloudMcpServerExists,
    CloudMissingParentDir,
    CloudPathNotUtf8,
    CloudMcpChangedDuringPreinstall,
    CloudDepsNotInstalled,
    CloudCacheNotDirectory,
    UninstallProceed {
        suffix: &'a str,
    },
    UninstallSummaryHeader,
    UninstallContinuePrompt,
    UninstallSummaryLine {
        action: &'a str,
        count: usize,
        label: &'a str,
    },
    UninstallActionRemove,
    UninstallActionKeep,
    UninstallLabelBinary,
    UninstallLabelCredentials,
    UninstallLabelState,
    UninstallLabelRest,
    UninstallRemoved,
    UninstallKeptPurge,
    UninstallKeptOtherFolder,
    UninstallFailed,
    UninstallBackups,

    // ── plugin hook trust (CLI) ──
    UntrustedHooksHeader,
    UntrustedHooksInvalid {
        plugin: &'a str,
        hash: &'a str,
    },
    UntrustedHooksLine {
        plugin: &'a str,
        count: usize,
        events: &'a str,
    },
    UntrustedHooksUntrusted {
        name: &'a str,
    },
    UninstallPurgeConflict,
    ForkSessionIdentityMissing,
    PluginHooksTrusted {
        hooks: usize,
        name: &'a str,
        events: &'a str,
    },
    PluginDshTrustRevoked {
        package: &'a str,
    },
    CloudCacheModified,
    CloudSkillExists,
    CloudMcpChangedDuringInstall,
    CloudSkillChanged,
    UninstallWebuiServiceFailed {
        error: &'a str,
    },
    ReviewCoverageTrace {
        calls: usize,
        profile: &'a str,
    },
    CloudCacheDepsMissing,
    PluginDshModelRevoked {
        package: &'a str,
    },
    PluginDshModelAllowed {
        package: &'a str,
    },
    TelemetryStatusDefaultTrue,
    DaemonSessionNotFound {
        id: &'a str,
    },
    DaemonListening {
        addr: &'a str,
    },
    DaemonApiEndpoints,
    TelemetryTomlInvalid {
        path: &'a str,
        error: &'a str,
    },
    ReviewStdinConflict {
        names: &'a str,
    },
    PluginDshTrusted {
        package: &'a str,
        digest: &'a str,
    },
    ReviewDidNotComplete {
        why: &'a str,
    },
    ReviewEndedEarly {
        why: &'a str,
        findings: usize,
    },

    // ── daemon startup / fork ──
    IdleTimeoutMinutes {
        minutes: usize,
    },
    IdleTimeoutDisabled,
    ForkProjectionWarning,
    ForkUsage,
    ForkSessionIdRequired,
    ForkBusy,
    ForkStaleBinding,
    ForkRejected {
        reason: &'a str,
    },
    ForkUnavailable,
    ForkSessionNotFound,

    // ── commands a person types: skills, /todo, /toolbox ──
    CmdSkillEmpty {
        name: &'a str,
    },
    CmdSkillStarted {
        names: &'a str,
    },
    CmdSkillNameMissing,
    CmdSkillNotFound {
        name: &'a str,
    },
    /// Between the names in a list.
    ListSeparator,
    CmdCatalogTodo,
    CmdCatalogTodoUsage,
    TodoUnknownWord {
        word: &'a str,
    },
    TodoTurnRunning,
    TodoSavePending,
    TodoAdded {
        task: &'a str,
    },
    TodoCleared,

    // ── task specifications (`/spec`) ──
    CmdCatalogSpec,
    SpecUsage,
    SpecSelectFirst,
    /// A pinned message that is no longer in the conversation.
    SpecSourceMissing,
    SpecMessageMissing,
    SpecMessageTooLong,
    SpecBudgetExceeded {
        used: usize,
        budget: usize,
    },
    SpecTurnRunning,
    SpecSavePending,

    // ── reconnecting one MCP server ──
    McpToolsWithdrawn,
    McpReconnectFailed {
        server: &'a str,
        error: &'a str,
    },
    McpToolsListTimedOut {
        server: &'a str,
    },

    // ── team members ──
    CmdCatalogStopMember,
    TeamNotAMember {
        session: &'a str,
    },
    TeamLeadGone {
        name: &'a str,
    },
    TeamMemberStillStopping {
        name: &'a str,
    },
    TeamMemberStopped {
        name: &'a str,
    },
    TeamBranchKept {
        branch: &'a str,
    },
    TeamWorktreeNotRemoved {
        error: &'a str,
    },
    TeamWorktreeLeft,
    TeamMemberNotRestored {
        name: &'a str,
        error: &'a str,
    },

    /// The conversation has no plan, for the command and the panel alike.
    TodoNoPlan,
    TodoSourceNone,
    TodoSourceBatch {
        batch: u64,
        seqs: &'a str,
    },
    TodoSourceUsage,
    TodoSourceNotLinked,
    TodoSourcePage {
        seq: u64,
        text: &'a str,
    },
    TodoSourceNext {
        seq: u64,
        next: usize,
    },
    CmdCatalogToolbox,
    CmdCatalogToolboxUsage,
    ToolboxNeedsName {
        verb: &'a str,
    },
    ToolboxNoneYet {
        pattern: &'a str,
    },
    ToolboxTurnedOff {
        names: &'a str,
    },
    ToolboxExcluded {
        pattern: &'a str,
    },
    ToolboxNotOff {
        pattern: &'a str,
    },
    ToolboxTurnedOn {
        names: &'a str,
    },
    ToolboxUnknownWord {
        word: &'a str,
    },
    ToolboxAvailable {
        count: usize,
        names: &'a str,
    },
    ToolboxHeldBack {
        count: usize,
        names: &'a str,
    },
    ToolboxTurnedAway {
        count: usize,
        names: &'a str,
    },

    // ── a reply that was cut off, or went in circles ──
    /// Saved in sessions. Keep the Chinese as it is: older sessions hold it, and
    /// the screen recognizes them by this entry.
    ReasoningLoopRetry,
    ReasoningLoopStopped,
    ReasoningLoopBudgetSpent,
    ReplyLoopStopped,
    OutputLeftCutOff,
    OutputOnlyReasoning,
    OutputReasoningHitLimit,
    OutputHitLimitEmpty,
    OutputBudgetRefused {
        budget: u32,
    },
    OutputResuming {
        what: &'a str,
        attempt: u32,
        limit: u32,
    },
    OutputResumeRaised {
        budget: u32,
    },
    OutputResumeAnswerless,
    OutputResumeReasoningLimit,
    OutputResumeEmptyLimit,
    OutputResumeCutOff,

    // ── /goal, /loop, /queue, /policy ──
    GoalNeedsCondition,
    GoalCommandHelp,
    GoalStatusHint,
    GoalStopped,
    GoalRechecking,
    GoalNoQuestions,
    GoalQuestionUnreadable,
    GoalQuestion {
        id: u64,
        body: &'a str,
    },
    GoalAnswerUsage,
    GoalQuestionIdInvalid,
    GoalAnswerEmpty,
    GoalAnswerSent,
    GoalQuestionNotHere,
    GoalSetAside,
    GoalRecheckOnly,
    GoalRestoredPaused,
    GoalRestoredTimeSpent,
    GoalRestoredRoundsSpent,
    GoalRoundsSpentOf {
        max: u32,
    },
    GoalRoundsSpent,
    GoalTimeSpent,
    GoalStoppedFor {
        why: &'a str,
    },
    GoalRecheckNotMet {
        verdict: &'a str,
    },
    GoalNoReport,
    GoalNothingToRecheck,
    GoalAwaitingAnswers,
    GoalQuestionsFull,
    GoalQuestionKept {
        id: u64,
    },
    GoalKeptOnExit,
    GoalCheckpointUnavailable {
        error: &'a str,
    },
    GoalRestoreUnavailable {
        error: &'a str,
    },
    GoalCheckpointNotSaved {
        error: &'a str,
    },
    GoalCheckpointNotSavedOnLeave {
        error: &'a str,
    },
    GoalCheckpointMismatch,
    GoalReport {
        condition: &'a str,
        phase: &'a str,
        running: bool,
        rounds: &'a str,
        elapsed_secs: u64,
        tool_calls: u64,
        tokens: u64,
        recoveries: u32,
        evaluations: u32,
        waiting_secs: u64,
        reason: &'a str,
        recheck: bool,
    },
    GoalReportNoReason,
    LoopNeedsPrompt,
    LoopCommandHelp,
    LoopStatusHint,
    LoopEndedByPerson,
    LoopIntervalOnly {
        word: &'a str,
    },
    LoopNotItself,
    LoopStartedEach {
        prompt: &'a str,
    },
    LoopStartedEvery {
        every: &'a str,
        prompt: &'a str,
    },
    SpanHours {
        n: u32,
    },
    SpanMinutes {
        n: u32,
    },
    SpanSeconds {
        n: u32,
    },
    QueueNeedsText,
    QueueAdded,
    PolicyNothingPending,
    PolicyGoingOn {
        word: &'a str,
    },
    PolicyChoices {
        choices: &'a str,
    },
    PolicyNotAChoice {
        word: &'a str,
        choices: &'a str,
    },

    // ── /worktree ──
    WorktreeNeedsName {
        command: &'a str,
    },
    WorktreeEntered {
        name: &'a str,
        path: &'a str,
    },
    WorktreeNone,
    WorktreeHere,
    WorktreeUnknown {
        name: &'a str,
    },
    WorktreeRemoved {
        name: &'a str,
    },
    WorktreeRemovedBackIn {
        name: &'a str,
        path: &'a str,
    },
    WorktreeNotRemoved {
        name: &'a str,
        error: &'a str,
    },
    WorktreeNoMainCheckout,
    WorktreeBadName {
        name: &'a str,
    },
    WorktreeOtherBranch {
        path: &'a str,
        branch: &'a str,
        name: &'a str,
    },
    WorktreeDetached {
        path: &'a str,
    },
    WorktreeLeftoverStuck {
        path: &'a str,
        error: &'a str,
    },
    WorktreeGitRefused {
        error: &'a str,
    },
    WorktreeNotListed {
        name: &'a str,
        path: &'a str,
    },
    WorktreeGitFailed {
        error: &'a str,
    },

    // ── follow-ups, recovery and model switches ──
    FollowUpTitle,
    FollowUpLaunched {
        id: &'a str,
        state: &'a str,
    },
    FollowUpCleared,
    FollowUpSkipped,
    FollowUpUnconfirmed {
        id: &'a str,
        error: &'a str,
    },
    RecoveryTasksUnavailable,
    RecoveryTasks {
        completed: usize,
        active: usize,
        pending: usize,
    },
    RecoveryTaskActive {
        task: &'a str,
    },
    RecoveryTaskPending {
        task: &'a str,
    },
    RecoveryTasksMore {
        n: usize,
    },
    ModelWindowExceeded {
        percent: u64,
    },
    ModelWindowPastThreshold {
        percent: u64,
    },
    SessionKeepsNoSnapshots,

    // ── what the model provider answered, or did not ──
    ProviderApiKeyRejected,
    ProviderBalanceEmpty,
    ProviderCodingPlanMissing,
    ProviderHttpHeadline {
        headline: &'a str,
        code: u16,
        detail: &'a str,
    },
    ProviderHeadersLate {
        waited: &'a str,
    },
    ProviderHeadersBudgetSpent {
        waited: &'a str,
    },
    ProviderToolArgsTooLarge,
    ProviderToolDeltasTooMany,
    ProviderOutputFiltered,
    ProviderFinishUnknown,
    ProviderStreamEndedEarly {
        missing: &'a str,
    },
    ProviderNeedsResponses {
        model: &'a str,
    },
    ProviderEffortUnsupported,
    ProviderBodyTooLarge {
        actual: usize,
        limit: usize,
    },
    ProviderConnectionDropped,
    ProviderConnectionDroppedAfter {
        attempts: u32,
    },
    ProviderReplyInterrupted,
    ProviderTlsNotClosed,
    ProviderConnectionReset,
    ProviderErrorDetail {
        detail: &'a str,
    },
    ProviderProxyAt {
        address: &'a str,
    },
    ProviderProxyConfigured,
    ProviderProxyUnreachable {
        proxy: &'a str,
    },
    ProviderModelProxyUnreachable {
        address: &'a str,
    },

    // ── workspace, plugins and sessions ──
    BashOutsideWorkspace,
    BashSensitivePath,
    BashTargetUnknown,
    ParallelEditStarted {
        count: usize,
    },
    PluginCloneFailed {
        reason: &'a str,
        detail: &'a str,
    },
    PluginUpdateFailed {
        reason: &'a str,
        detail: &'a str,
    },
    PluginRepoNeedsAuth,
    PluginRepoLoginExpired,
    PluginRepoNeedsLogin,
    PluginRepoNoAccess,
    PluginGitSaidNothing,
    SessionRecovered {
        replies: usize,
        results: usize,
        unknown: usize,
    },
    SessionRecoveredLastTool {
        name: &'a str,
    },
    SessionRecoveredUnknown {
        names: &'a str,
        more: bool,
    },
    SnapshotUnavailableNow,
    SnapshotNone,
    SnapshotUntouched,

    // ── /git-auth ──
    GitAuthPathInvalid,
    GitAuthPathMissing,
    GitAuthNoHome,
    GitAuthNoKeys,
    GitAuthMenuTitle,
    GitAuthMenuNote,
    GitAuthMenuBusyNote,
    GitAuthRowKeys,
    GitAuthRowKeysAbout,
    GitAuthRowUnlock,
    GitAuthRowUnlockAbout,
    GitAuthRowStatus,
    GitAuthRowStatusAbout,
    GitAuthRowCancel,
    GitAuthKeyLoadsFor {
        minutes: u32,
    },
    GitAuthKeyLoads,
    GitAuthKeyOff,
    CmdCatalogGitAuth,
    CmdCatalogGitAuthUsage,
    GitAuthCancelAsked,
    GitAuthNothingRunning,
    GitAuthRegistryUnreadable {
        error: &'a str,
    },
    GitAuthPickKeyTitle,
    GitAuthPickKeyNote,
    GitAuthUsePanel,
    GitAuthLifetimeTitle,
    GitAuthLifetimeAgent,
    GitAuthLifetimeNote,
    GitAuthKeyTitle,
    GitAuthKeyForget,
    GitAuthForgetTitle,
    GitAuthForgetYes,
    GitAuthBack,
    GitAuthForgetNote,
    GitAuthNoScreen,
    GitAuthNoHiddenInput,
    GitAuthBusy,
    GitAuthAskPassphrase {
        key: &'a str,
    },
    GitAuthNotEntered,
    GitAuthCancelled,
    GitAuthTaskLost,
    GitAuthFailed {
        error: &'a str,
    },

    // ── /grape and `atomcode grape` ──
    CmdCatalogGrape,
    GrapeUsage,
    GrapeHelp {
        app: &'a str,
    },
    GrapeCancelAsked,
    GrapeNothingRunning,
    GrapeBusy,
    GrapeFailed {
        error: &'a str,
    },
    GrapeStatusConnected {
        account: &'a str,
        server: &'a str,
    },
    GrapeStatusNotConnected {
        app: &'a str,
    },
    GrapeAuthorize {
        code: &'a str,
        url: &'a str,
    },
    GrapeOpenByHand,
    GrapeNewKeyLeft,
    GrapeOldKeyLeft,
    GrapeConnected {
        account: &'a str,
        server: &'a str,
    },
    GrapeOffline,
    GrapeOtherService,
    GrapeCancelledUnchanged,
    GrapeCancelledKeyLeft,
    GrapeExpired,

    // ── the web page server ──
    DaemonRemoteNoAuthRefused {
        bound: &'a str,
        env: &'a str,
    },
    DaemonPortTaken {
        addr: &'a str,
        port: u16,
        marker: &'a str,
        error: &'a str,
    },
    DaemonBindFailed {
        addr: &'a str,
        error: &'a str,
    },
    WebuiPortHintWindows,
    WebuiPortHint,
    WebuiAlreadyAt {
        running: &'a str,
        wanted: &'a str,
    },
    WebuiBindFailed {
        addr: &'a str,
        error: &'a str,
    },
    WebuiStartedNoBrowser {
        url: &'a str,
    },
    WebuiOpenedInBrowser {
        url: &'a str,
    },
    WebuiOpenByHand {
        url: &'a str,
    },
    WebuiBoundElsewhere {
        bound: &'a str,
        wanted: &'a str,
    },
    WebuiLocalFallback {
        url: &'a str,
    },
    WebuiLanWarning,
    WebuiExposedWarning,
    WebuiStopped,
    WebuiNotRunning,
    WebuiRelayNotHere,
    ChatModeSwitchFailed {
        error: &'a str,
    },
    ChatSubmitFailed {
        error: &'a str,
    },
    PackageSourceInvalid,
    PackageSourceIsGit,
    PackageSourceNotHttps {
        location: &'a str,
    },
    PackageIndexUnreadable {
        error: &'a str,
    },
    PackageSourceUnset {
        config: &'a str,
        env: &'a str,
    },
    PackageSourceNotSaved,

    // ── texts that branched on the language where they were used ──
    RuntimeJobsInTheWay {
        jobs: &'a str,
    },
    RuntimeNothingToStop {
        controller: &'a str,
    },
    GoalPausedByReload,
    ModelTemporaryUntilModeChange,
    LoopRoundRetry {
        secs: u32,
        failed: u32,
        limit: u32,
    },
    LoopStoppedByProvider,
    InitReading,
    WorklogUsage,
    WorklogAsked,

    // ── reviews, sign-in pages and account errors ──
    ReviewTitle {
        scope: &'a str,
        depth: &'a str,
    },
    ReviewDepthDefault,
    ReviewScopeStaged,
    ReviewScopeRange,
    ReviewScopeWorktree,
    OpenRouterSignedIn,
    OpenRouterWaiting,
    OpenRouterHttpFailed {
        endpoint: &'a str,
        status: u16,
    },
    CodingPlanEndpointDown {
        status: u16,
        path: &'a str,
    },
    CodingPlanWindowUsed {
        percent: i64,
    },
    ConfigNoLegacyProvider {
        id: &'a str,
    },
}
