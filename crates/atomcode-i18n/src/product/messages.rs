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
    LoginCertificateNotTrusted,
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
    MemoryLinesSkipped {
        lines: &'a str,
    },
    /// Said once when a session starts, not only in `/memory`: until the person
    /// puts the file right, what it holds is not used.
    MemoryUnreadable {
        path: &'a str,
        error: &'a str,
    },
    MemoryLinesUnreadable {
        path: &'a str,
        lines: &'a str,
    },
    /// The answer to `/forget`; the entries follow, one a line.
    MemoryForgotten {
        count: usize,
    },
    MemoryForgetNoMatch {
        keyword: &'a str,
    },
    MemoryForgetKeptGlobal {
        count: usize,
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
    /// The names of the groups in `/help`.
    HelpGroupSession,
    HelpGroupTask,
    HelpGroupCode,
    HelpGroupMode,
    HelpGroupMemory,
    HelpGroupConfig,
    HelpGroupScreen,
    HelpGroupContent,
    HelpGroupDevices,
    HelpGroupInfo,
    HelpGroupExtension,
    /// The name of the page `/help` lists a person's own commands on.
    HelpGroupCustom,
    HelpGroupOther,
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
    ApprovalEditCommand,
    ApprovalReviewCommand,
    ApprovalCommandReplaced,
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
    InstructionsUnreadable {
        path: &'a str,
    },
    SpecTooLargeForModel,
    RoleLeftOut {
        role: &'a str,
        why: &'a str,
    },
    RoleBuiltInUsed {
        why: &'a str,
        role: &'a str,
    },
    RoleFileEmpty,
    RoleFileNoHeader {
        first: &'a str,
    },
    RoleHeaderNotClosed,
    RolePersonaMissing,
    RolePermissionInvalid {
        value: &'a str,
    },
    RoleDifficultyInvalid {
        value: &'a str,
    },
    RoleEffortInvalid {
        levels: &'a str,
        value: &'a str,
    },
    RoleListDuplicate {
        key: &'a str,
    },
    RoleListNotInline {
        key: &'a str,
    },
    RolePermissionMissing,
    RoleDifficultyMissing,
    RoleToolNotAllowed {
        permission: &'a str,
        tool: &'a str,
        allowed: &'a str,
    },
    TrustRuns,
    TrustPreauthorizes,
    TrustAllows,
    TrustServer {
        name: &'a str,
        runs: &'a str,
    },
    TrustServerEnv {
        names: &'a str,
    },
    TrustServerUnasked {
        tools: &'a str,
    },
    TrustServerUnaskedAll,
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
    /// Said once at a launch: turns of this project that were cut off.
    InterruptedTasks {
        count: usize,
    },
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
    OverflowKeptExcerpts,
    ResumedHeavy {
        percent: u32,
    },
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
    },
    /// `[compaction].summary_model` could not write this summary, and why.
    CompactSummaryModelReplaced {
        model: &'a str,
        reason: &'a str,
    },
    CompactDiagnosticReduced {
        reason: &'a str,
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
        missing: usize,
        unavailable: usize,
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
    /// `/compact` for a member in a turn, or being compacted already.
    TeamMemberBusyToCompact {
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
    TeamMemberBudgetSpent,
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
    ModelWindowExceeded {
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
    SessionRecovered,
    SessionStoppedUnfinished,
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
    GitAuthKeyMissing,
    GitAuthKeyUnavailable,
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

    CliSshAutomaticKeyLoadingFailedRun,
    CliAtomcodeErrorImageAppliesMainHeadless,
    CliAtomcodeError {
        error: &'a str,
    },
    CliUpgrading {
        version: &'a str,
    },
    CliUpgradeAppliedReExecFailedNew {
        error: &'a str,
    },
    CliNotePendingUpgradeAppliedContinuingCurrent {
        error: &'a str,
    },
    CliAtomcodeCrashed {
        info: &'a str,
    },
    CliAt {
        file: &'a str,
        line: &'a str,
        column: &'a str,
    },
    CliPleaseReportHttpsAtomgitComAtomgit,
    CliAtomcodeError2 {
        error: &'a str,
    },
    CliSeedInitialized {
        config_path: &'a str,
        src: &'a str,
    },
    CliWarningSeedConfigIgnoredValidConfig {
        error: &'a str,
    },
    CliWarningSeedConfigNotApplied {
        error: &'a str,
    },
    CliFailedInspectConfigFile {
        config_path: &'a str,
    },
    CliConfigFileNotFound {
        config_path: &'a str,
    },
    CliCodingplanAuthenticationUnavailableBuild,
    CliRootPromptFollowUpFlagsApply,
    CliStoreAbsoluteSchedulesFollowupsDirectory,
    CliScheduleStoreNoProductDirectory,
    CliCompositionConsistentEveryDeclaredRoleMatches,
    CliNoDefectsNoteSAbove {
        findings: &'a str,
    },
    CliProbeTerminalAsksTerminalItselfOutput,
    CliCodingplanLoginTaskFailed {
        error: &'a str,
    },
    CliLoginSetupFailed {
        error: &'a str,
    },
    CliStartingAtomcodeDaemonPort {
        port: &'a str,
    },
    CliPressCtrlCStop,
    CliWarningDaemonAuthenticationDisabledAllApi,
    CliFatalDaemonServerError {
        error: &'a str,
    },
    CliInvalidAcpConfiguration {
        config_path: &'a str,
    },
    CliSomeSettingsNotInEffect {
        config_path: &'a str,
        warning_list: &'a str,
    },
    CliFailedLoadUsingDefaultConfiguration {
        config_path: &'a str,
        error: &'a str,
    },
    CliResumedSessionAnotherProjectWorkingDirectory {
        dir: &'a str,
        working_dir: &'a str,
    },
    CliSessionBelongsWhichLongerExistsCd {
        sel: &'a str,
        dir: &'a str,
    },
    CliSessionMatchesIdNameAnyProject {
        sel: &'a str,
        bin_name: &'a str,
    },
    CliCannotOpenFollowUpSpecification,
    CliFollowUpSpecificationExceedsKib,
    CliFollowUpSpecificationUtf,
    CliErrorFailedReadPromptFile {
        path: &'a str,
        error: &'a str,
    },
    CliRolledBackPreviousVersionStartedRun {
        error: &'a str,
    },
    CliHeadlessPromptGivenTwicePassP,
    CliReadSystemPromptFile {
        path: &'a str,
        error: &'a str,
    },
    CliSystemPromptOverridesNotEmpty,
    CliModelBelongsAccountWhileActiveModel {
        model: &'a str,
        account: &'a str,
    },
    CliRateLimitedAutoContinuingS {
        secs_until_reset: &'a str,
    },
    CliRateLimitedHttpRetryLaterS {
        reason: &'a str,
        seconds: &'a str,
    },
    CliRateLimitedHttpPausedRetryLater {
        reason: &'a str,
    },
    CliRateLimitedHWindowExhaustedResets {
        reset_at_display: &'a str,
    },
    CliRateLimitedHWindowExhaustedResets2 {
        seconds: &'a str,
    },
    CliRateLimitedHWindowExhaustedPaused,
    CliHeadlessAutoApproved {
        tool: &'a str,
    },
    CliDeniedRequiresInteractiveApproval {
        tool: &'a str,
    },
    CliSetupCancelledInspectPackageManagerBefore,
    CliYouLoggedOut,
    CliLogged {
        username: &'a str,
        id: &'a str,
    },
    CliAuthFile {
        user: &'a str,
    },
    CliLogged2,
    CliRunAtomcodeLoginAuthenticate,
    CliHeaderRequiresTransportHttp,
    CliTransportHttpRequiresExactlyOneUrl,
    CliHttpHeadersStoredJsonUseEnvironment,
    CliMcpServerNotFoundConfig {
        name: &'a str,
    },
    CliAskingOauthMetadata {
        host: &'a str,
    },
    CliBrowserDidnTOpenOpenUrl {
        name: &'a str,
    },
    CliSavedOauthTokenMcpServerScope {
        provider: &'a str,
        name: &'a str,
        scopes: &'a str,
    },
    CliRemovedSavedOauthTokenMcpServer {
        name: &'a str,
    },
    CliSavedOauthTokenFoundMcpServer {
        name: &'a str,
    },
    CliNotFound {
        label: &'a str,
        path: &'a str,
    },
    CliCannotReadNoneHooksRun {
        label: &'a str,
        path: &'a str,
        error: &'a str,
    },
    CliParseErrorNoneHooksRun {
        label: &'a str,
        path: &'a str,
        error: &'a str,
    },
    CliSkippedUnknownEventNotRun {
        label: &'a str,
        path: &'a str,
        counts: &'a str,
        names: &'a str,
    },
    CliGlobalNoHomeDirectory,
    CliProjectHookSAuthorizedLoadedRun {
        withheld: &'a str,
    },
    CliHooksLoaded,
    CliHookMatchingFound {
        name: &'a str,
    },
    CliHooksLoadedCheckHooksJsonHooks,
    CliAvailableHooksTestEventNameCommand,
    CliExitCode {
        c: &'a str,
    },
    CliHookCompleteTimedOutMsFailed {
        timeout_ms: &'a str,
    },
    CliDocsHooksMdHookUsageGuide,
    CliPinnedDshRuntimeReady,
    CliAddMarketplace {
        error: &'a str,
    },
    CliMarketplaceAddFound {
        url: &'a str,
    },
    CliMarketplaceAddedPlugins {
        name: &'a str,
        source: &'a str,
        git_commit: &'a str,
        plugins: &'a str,
    },
    CliRemoveMarketplace {
        error: &'a str,
    },
    CliMarketplaceRemoved {
        name: &'a str,
    },
    CliUpdateMarketplace {
        error: &'a str,
    },
    CliMarketplaceUpdated {
        name: &'a str,
        git_commit: &'a str,
    },
    CliNoMarketplacesRegistered,
    CliInstalled {
        plugin: &'a str,
        marketplace: &'a str,
    },
    CliPluginFoundMultipleMarketplacesPleaseSpecify {
        plugin: &'a str,
    },
    CliPluginNotFoundAnyMarketplace {
        plugin: &'a str,
    },
    CliPluginShipsHookSTheyRun {
        plugin: &'a str,
        hook_count: &'a str,
        events: &'a str,
    },
    CliUninstalled {
        plugin: &'a str,
        mp: &'a str,
    },
    CliPluginNotInstalled {
        plugin: &'a str,
    },
    CliPluginInstalledMultipleMarketplacesPleaseSpecify {
        plugin: &'a str,
    },
    CliPluginNoHooksNotInstalled {
        name: &'a str,
    },
    CliPluginHooksMultipleInstallations {
        name: &'a str,
    },
    CliNoInstalledPlugins,
    CliDigest {
        digest: &'a str,
    },
    CliExpectedPluginPluginMarketplaceGotEmpty,
    CliPluginMarketplaceNameNotEmpty {
        s: &'a str,
    },
    CliDownloadingUpdate,
    CliReplacingBinary,
    CliUpgradedPreviousVersionKept {
        version: &'a str,
        backup: &'a str,
    },
    CliRunAtomcodeStartNewVersion,
    CliUpgradeFailed {
        msg: &'a str,
    },
    CliRolledBackExeBackup {
        exe: &'a str,
        backup: &'a str,
    },
    CliUpgradeTaskPanicked {
        error: &'a str,
    },
    CliRolledBackPreviousBinaryNowOther {
        exe: &'a str,
        backup: &'a str,
    },
    CliRunAtomcodeStartRolledBackVersion,
    CliCodingplanSignRequiresNetworkAccess,
    CliReAuthenticationFailed {
        error: &'a str,
    },
    CliCodingplanSignModelSetupFailed,
    CliFailedSaveConfig {
        path: &'a str,
        error: &'a str,
    },
    CliNoPersistentConfigurationEntryModel {
        selection: &'a str,
    },
    CliCannotResolvePersistentModel {
        selection: &'a str,
    },
    CliReasoningEffortNoLongerAllowedModel {
        effort: &'a str,
        selection: &'a str,
    },
    CliNoModelConfigured {
        model: &'a str,
    },
    CliPositionQueriesRequireLineCol,
    CliLocalLspDisabledSetLspEnabled,
    CliLocalLspUnavailableBuild,
    CliLspToolRegistrationFailed,
    CliLspInitializationProbeFailed,
    CliLspQueryFailedSeeProbeOutput,
    CliLspProbeCancelled,
    CliRefusingNonRegularFile {
        path: &'a str,
    },
    CliChangedRetryWithoutOverwriting {
        path: &'a str,
    },
    CliMissingConfiguration,
    CliInvalidProviderConfiguration,
    CliSaveDefaultModelCheckSelectionId,
    CliReadParseModelConfiguration,
    CliConfiguredDefaultModelMissingCatalog,
    CliReadSettingsCapabilityInspection,
    CliUnknownProjectCapability {
        id: &'a str,
    },
    CliAstGrepAlreadyAvailable,
    CliCapabilityRequiresManualConfiguration,
    CliContext7AlreadyConfiguredNameUseInspect,
    CliSetupPlanChangedReviewNewPlan,
    CliInstallerExitedSuccessfullyAstGrepAvailable,
    CliInstallationTimedOutInspectPackageManager,
    CliAstGrepInstallationFailed {
        status: &'a str,
        tail: &'a str,
    },
    CliAstGrepExecutableFailedIdentityVersion,
    CliSupportedInstallerFoundHomebrewMacosCargo,
    CliHttpClient {
        error: &'a str,
    },
    CliFetchingManifest {
        error: &'a str,
    },
    CliFetchingManifestHttp {
        status: &'a str,
    },
    CliReadingManifest {
        error: &'a str,
    },
    CliParsingManifest {
        error: &'a str,
    },
    CliInvalidRelayReleaseVersion,
    CliReleaseNoBinary {
        version: &'a str,
        target: &'a str,
    },
    CliCreatingCacheDirectory {
        error: &'a str,
    },
    CliDownloadRequest {
        error: &'a str,
    },
    CliDownloadHttpNoSuchReleaseNo {
        status: &'a str,
    },
    CliCreatingFile {
        error: &'a str,
    },
    CliReadingDownload {
        error: &'a str,
    },
    CliWritingFile {
        error: &'a str,
    },
    CliFlushingFile {
        error: &'a str,
    },
    CliSizeMismatchExpectedBytesGot {
        expected_size: &'a str,
        written: &'a str,
    },
    CliSha256MismatchExpectedGot {
        expected_sha256: &'a str,
        got: &'a str,
    },
    CliMakingVerifiedDownloadExecutable {
        error: &'a str,
    },
    CliPublishingVerifiedDownload {
        error: &'a str,
    },
    CliRepoNotFound {
        repo: &'a str,
    },
    CliCustomTaskChars {
        text: &'a str,
    },
    CliChangedLineS {
        lines: &'a str,
    },
    CliRulesInjectedChangedFileSChars {
        changed_files: &'a str,
        section: &'a str,
    },
    CliRulesLanguageRulesMatchedChangedFiles,
    CliMissingBaseUrlPassBaseUrl,
    CliMissingModelPassModelSetAtomcode,
    CliProviderBaseUrlAtomgitGitcodeSigning {
        base_url: &'a str,
    },
    CliSkillDirNotFound {
        d: &'a str,
    },
    CliScopeDroppedFindingSAnchoredOutside {
        dropped: &'a str,
        changed_files: &'a str,
    },
    CliCoverageChangedFileSFindingsRe {
        uncovered: &'a str,
        uncovered2: &'a str,
    },
    CliCoverageRecoveredFindingSReReview {
        added: &'a str,
    },
    CliCoverageSkippedInitialPassIncomplete {
        incomplete_reasons: &'a str,
    },
    CliRetryApiErrorRetryingS {
        reason: &'a str,
        backoff_secs: &'a str,
        attempt: &'a str,
        max_attempts: &'a str,
    },
    CliFailedParseConfigToml,
    CliCannotReadConfigFile {
        path: &'a str,
    },
    CliMalformedConfigFile {
        path: &'a str,
    },
    CliFailedReadTaskStdin,
    CliFailedReadTaskFile {
        f: &'a str,
    },
    CliTaskFileEmpty {
        f: &'a str,
    },
    CliFailedReadSystemPromptStdin,
    CliFailedReadSystemPromptFile {
        f: &'a str,
    },
    CliFailedReadDiffStdin,
    CliFailedReadDiffFile {
        path: &'a str,
    },
    CliFailedRunGhInstallGithubCli,
    CliGhPrDiffFailed {
        pr: &'a str,
        stderr: &'a str,
    },
    CliCoverageCappedReReviewHighestPriority {
        max_coverage_rereview_files: &'a str,
        dropped: &'a str,
    },
    CliDailyExpectsValidHhMmTime,
    CliWeeklyExpectsNHhMmFormat {
        w: &'a str,
    },
    CliWeeklyWeekdayGot {
        n_str: &'a str,
    },
    CliWeeklyWeekdayGot2 {
        weekday: &'a str,
    },
    CliWeeklyExpectsNHhMmValid,
    CliEveryExpectsFormatLikeMGot {
        error: &'a str,
    },
    CliEveryMinutesValuePositiveIntegerGot {
        minutes_str: &'a str,
    },
    CliEveryMinutes,
    CliCronSupportedOsAdaptersUseDaily,
    CliOneFrequencyFlagRequiredDailyHh,
    CliCannotDetermineCurrentDirectoryPassCwd,
    CliAddedTask {
        id: &'a str,
        title: &'a str,
    },
    CliScheduleSavedRegistrationFailed {
        error: &'a str,
    },
    CliUpdatedTask {
        id: &'a str,
        revision: &'a str,
    },
    CliScheduledTasksUseAtomcodeScheduleAdd,
    CliRemovedTask {
        id: &'a str,
    },
    CliScheduleRegistrationFailed {
        id: &'a str,
        error: &'a str,
    },
    CliScheduleRegistrationFailed2 {
        error: &'a str,
    },
    CliOneShotFollowUpRequiresOriginal,
    CliScheduleRunTaskDisabledSkipping {
        id: &'a str,
    },
    CliNotRecordAdmissionRejection,
    CliNotRecordExecutionFailure,
    CliCannotLoadScheduledTaskConfiguration,
    CliScheduleWorkingDirectoryNotExistTask {
        cwd: &'a str,
        id: &'a str,
    },
    CliWorkingDirectoryNotExist {
        cwd: &'a str,
    },
    CliOneShotFollowUpAlreadySession,
    CliCannotResolveAutomationConversationDirectory {
        previous_cwd: &'a str,
    },
    CliCannotResolveTaskWorkingDirectory {
        cwd: &'a str,
    },
    CliAutomationConversationBelongsCreateNewTask {
        previous_cwd: &'a str,
    },
    CliAutomationRuntimeNoPersistentSession,
    CliResolveSessionWorkingDirectoryFilter,
    CliReadSessionCatalog {
        root: &'a str,
        message: &'a str,
    },
    CliSessionCatalogReportedIssueSWhile {
        diagnostics: &'a str,
    },
    CliReadSessionCatalog2,
    CliSavedSessionNotFound,
    CliAmbiguousSessionIdAcrossProjects,
    CliSessionRequiresNewerVersionAtomcode,
    CliSessionNoNativeEventLog,
    CliReadSessionEventHeader,
    CliSessionHeaderIdentifyRequestedStandaloneSession,
    CliReadSessionEventLog,
    CliSessionEventLogMissingInheritedRecords,
    CliSkillCheckCannotEncodeReport {
        error: &'a str,
    },
    CliCannotReadConfig {
        error: &'a str,
    },
    CliCannotParseConfig {
        message: &'a str,
    },
    CliSkillCheckCheckedLoadedErrorS {
        checked: &'a str,
        loaded: &'a str,
        errors: &'a str,
        warnings: &'a str,
    },
    CliInfoTrustShellSnippetsToolGrants {
        path: &'a str,
    },
    CliEstimatedNext {
        at: &'a str,
        time_zone: &'a str,
    },
    CliHostControlUnavailable,
    CliWorkingDirectoryUnavailable,
    CliOpenSession {
        at: &'a str,
    },
    CliPermissionsDefaultHostModel {
        permission_mode: &'a str,
    },
    CliTaskEditorOpen,
    CliTaskEditorReplaced,
    CliTaskEditorNotConfirmed,
    CliMissingTaskRevision,
    CliRepeatRuleMissing,
    CliDailyTimeRequired,
    CliWeeklyDayTimeRequired,
    CliIntervalRequired,
    CliUnknownRepeatRule,
    CliPermissionModeMissing,
    CliUnknownWebSearchProvider,
    CliModelsSelected,
    CliModelsBelongOneAccount,
    CliServerReconnectAlreadyBeingManaged,
    CliSetupAlreadyRunningUseSetupCancel,
    CliSetupCancelledInspectCapabilityStateBefore,
    CliSetupOperationRunning,
    CliCannotReadImage {
        path: &'a str,
    },
    CliCannotReadImageExpectedRegularFile {
        path: &'a str,
    },
    CliImageExceedsMib {
        path: &'a str,
    },
    CliInvalidImage {
        path: &'a str,
        reason: &'a str,
    },
    CliVlProviderNotFoundConfig {
        vl_name: &'a str,
    },
    CliVlProviderBuildFailed {
        vl_name: &'a str,
    },
    CliServiceDirectoryNoParent,
    CliTimedOut {
        tool: &'a str,
    },
    CliOutputPathUtf,
    CliRefusingNonDirectoryBrowserArtifactsPath,
    CliMcpConfigObject,
    CliMcpServerMapObject,
    CliMcpServerBrowserUseManagedIntegration,
    CliDuplicateManagedBrowserUseEntriesKeep,
    CliBrowserUseBackendExternalPlaywrightMcp {
        state: &'a str,
        scope: &'a str,
        version: &'a str,
    },
    CliBrowserUseConfiguredNativeMcpApprovals {
        summary: &'a str,
    },
    CliNodeBackendContractCheckPassedBrowser {
        reason: &'a str,
        summary: &'a str,
    },
    CliNotStartBrowserDiagnostic,
    CliMissingDiagnosticStdout,
    CliBrowserDiagnosticExceededOutputLimit,
    CliBrowserDiagnosticFailedConfigurationUnchanged,
    CliBrowserDiagnosticTimedOutConfigurationUnchanged,
    CliNodeLaterRequiredPinnedPlaywrightRuntime,
    CliBackendPathUtf,
    CliUnsupportedBrowserBackendVersionExpectedPlaywright {
        version: &'a str,
    },
    CliBrowserMcpConfigurationChangedDuringDiagnosis,
    CliExplicitUnrestrictedOriginsRequiredRemoveSaved,
    CliBrowserUseSkillLocalChangesPreserve,
    CliNodePathUtf,
    CliDuplicateBrowserToolRestrictions,
    CliInvalidSavedBrowserToolRestrictions,
    CliBrowserEntryObject,
    CliManagedBrowserConfigurationDisappeared,
    CliMissingConfiguration2,
    CliControlledUnauthenticatedHttpSDownloadsOrigin {
        scope: &'a str,
        downloads: &'a str,
        uploads: &'a str,
    },
    CliControlledUnauthenticatedHttpSDownloadsOrigin2 {
        scope: &'a str,
        downloads: &'a str,
    },
    CliMostBrowserOriginsPermitted,
    CliUseExactHttpSOriginsWithout,
    CliInvalidBrowserOrigin,
    CliBrowserOriginPolicyExceedsKib,
    CliSavedBrowserOriginPolicyExceedsKib,
    CliInvalidBrowserOriginPolicy,
    CliInvalidV1BrowserOrigins,
    CliBrowserPermissionValuesAllowDeny,
    CliInvalidVersionedBrowserPermissions,
    CliUnsupportedInconsistentBrowserOriginPermissions,
    CliDuplicateCanonicalBrowserOrigin,
    CliUnsupportedBrowserOriginPolicyVersion,
    CliCannotReadBrowserPolicyFile,
    CliAbsolutePath {
        label: &'a str,
    },
    CliNotFound2 {
        label: &'a str,
    },
    CliRegularFile {
        label: &'a str,
    },
    CliNodeNotInstalledInstallNodeExplicitly,
    CliDuplicateRequiredCapabilityFieldsBrowserConfiguration,
    CliInvalidSavedBrowserCapabilityRequirements,
    CliUnrecognizedSavedOriginRestrictionInspectConfiguration,
    CliInvalidManagedOriginScopeVersion,
    CliUnsupportedManagedOriginScopeVersion,
    CliSavedOriginScopeRequiresExactVersion,
    CliInvalidSavedScopedBrowserArguments,
    CliUnrecognizedSavedScopedBrowserArgumentsInspect,
    CliSavedScopedBrowserPathsAbsolute,
    CliMissingSavedBrowserOriginPolicy,
    CliSavedPolicyManagedScopeVersionsDiffer,
    CliOriginScopeConfigured {
        summary: &'a str,
    },
    CliBrowserOriginOptionsMutuallyExclusive,
    CliServerSelectsStockBackendUseOrigin,
    CliFirstScopedSetupRequiresOriginBackend,
    CliFirstScopedSetupRequiresBackendRoot,
    CliFirstScopedSetupNeedsAllowOrigin,
    CliBackendRootAbsolute,
    CliBrowserBackendRootNotFound,
    CliBrowserBackendRootDirectory,
    CliBackendConfiguredUseServerStockSetup,
    CliBackendRootUtf,
    CliArtifactPathUtf,
    CliOriginScope {
        summary: &'a str,
    },
    CliUnsupportedScopedBrowserDoctorReport,
    CliUnsupportedScopedBrowserDoctorContractConfiguration,

    // ── errors and notices of scheduled tasks ──
    ScheduleInvalidHistoryCursorIncompleteJournalRefresh,
    ScheduleRunMetadataEventExceedsOneMib,
    ScheduleInvalidTaskId,
    ScheduleCannotReadScheduledTask,
    ScheduleInvalidScheduledTaskData,
    ScheduleTaskIdentityNotMatchFilename,
    ScheduleInvalidTaskFilename,
    ScheduleTaskChangedReloadBeforeEditing,
    ScheduleTaskAlreadyExists,
    ScheduleTaskChangedReloadBeforeDeleting,
    ScheduleHistoryLimit,
    ScheduleInvalidHistoryCursorRefreshRunHistory,
    ScheduleInvalidRequestId,
    ScheduleInvalidRunRequestId,
    ScheduleTaskAlreadyRunning,
    ScheduleTaskChangedBeforeExecutionReloadBefore,
    ScheduleTaskDisabled,
    ScheduleRunRequestAlreadyAcceptedInspectHistory,
    ScheduleInvalidAutomationSessionId,
    ScheduleAutomationBindingBelongsAnotherTask,
    ScheduleAutomationSessionNoMatchingRunAdmission,
    ScheduleRunMetadataPersistenceUncertain,
    ScheduleAutomationAlreadyBoundAnotherSession,
    ScheduleCannotDetermineHomeDirectory,
    ScheduleCannotDetermineConfigDirectory,
    ScheduleScheduledTaskRunsAtomcodeCliSeparate,
    ScheduleAtomcodeCliExecutableRequiredBesideDaemon,
    ScheduleSchedulerCommandTimedOut {
        program: &'a str,
    },
    ScheduleCronTasksRunProcessSchedulerYet,
    ScheduleBadTime {
        s: &'a str,
    },
    ScheduleManualTasksCannotRegisteredOsScheduler,
    ScheduleCronSchedulesSupportedSystemdTimersUse,
    ScheduleBadWeekday {
        wd: &'a str,
    },
    ScheduleBadWeekday2 {
        weekday: &'a str,
    },
    ScheduleCronSchedulesSupportedMacosLaunchdUse,
    ScheduleCronSchedulesSupportedWindowsTaskScheduler,
    ScheduleLaunchdAvailableMacosUnix,
    ScheduleTaskRunningRegisteringNewRuleEnd,
    ScheduleTaskDefinitionDeletedOsRegistrationCleanup {
        error: &'a str,
    },
    ScheduleInvalidOperationId,
    ScheduleCancelledBeforeAutomationMutation,
    ScheduleOperationIdAlreadyUsedDifferentRequest,
    ScheduleRunRequestIdAlreadyBelongsAnother,
    ScheduleTaskChangedReloadBeforeRunning,
    ScheduleSchedulePathValidUnicode,
    ScheduleWorkerExitedBeforeRunInitialization {
        result: &'a str,
    },
    ScheduleTitleContainCharacters,
    ScheduleInstructionContainBytes,
    ScheduleWorkingDirectoryAbsolute,
    ScheduleInvalidPermissionMode,
    ScheduleInvalidNotificationLevel,
    ScheduleInvalidOneShotFollowUpExecution,
    ScheduleWeekday,
    ScheduleIntervalLeastOneMinute,
    ScheduleCronSupportedOsAdaptersChooseDaily,
    ScheduleTimeBetween,

    // ── errors and notices of upgrades ──
    UpdaterNotResolveCurrentExecutablePath,
    UpdaterExecutableNoParentDirectory {
        exe: &'a str,
    },
    UpdaterWritableCurrentUserReRunElevated {
        dir: &'a str,
        error: &'a str,
    },
    UpdaterFetchingLatestJsonReturnedHttp {
        status: &'a str,
    },
    UpdaterReadingLatestJsonBody,
    UpdaterParsingLatestJsonBody {
        body: &'a str,
    },
    UpdaterDownloadingReturnedHttp {
        url: &'a str,
        status: &'a str,
    },
    UpdaterReadingResponseChunk,
    UpdaterLargerBinaryShouldHold {
        url: &'a str,
    },
    UpdaterUnpackingDownload,
    UpdaterReadingArchive,
    UpdaterArchiveHoldsBytesExpected {
        size: &'a str,
        expected_size: &'a str,
    },
    UpdaterCreating {
        dest: &'a str,
    },
    UpdaterUnpackingArchive,
    UpdaterWritingDownloadDisk,
    UpdaterArchiveChecksumMismatchExpectedGot {
        expected_sha256: &'a str,
        got: &'a str,
    },
    UpdaterArchiveHoldsNoFile,
    UpdaterDownloadingReturnedHttpReleaseExistPlatform {
        url: &'a str,
        status: &'a str,
    },
    UpdaterFlushingDownloadDisk,
    UpdaterShortDownloadGotBytesExpected {
        written: &'a str,
        expected_size: &'a str,
    },
    UpdaterChecksumMismatchPossibleCorruptionTamperingExpected {
        expected_sha256: &'a str,
        got: &'a str,
    },
    UpdaterStat {
        new_bin: &'a str,
    },
    UpdaterChmod {
        new_bin: &'a str,
    },
    UpdaterRenamingCurrentBinarySwapStep {
        exe: &'a str,
        rolling: &'a str,
    },
    UpdaterMovingNewBinaryPlaceFailedPrevious {
        error: &'a str,
    },
    UpdaterNotePreservePreviousVersionBackupRollback {
        error: &'a str,
    },
    UpdaterNoteRemoveOldBackupRollbackPoint {
        backup: &'a str,
        rolling: &'a str,
    },
    UpdaterPlatformNoPublishedAtomcodeRelease {
        os: &'a str,
        arch: &'a str,
    },
    UpdaterManifestNoEntryTargetPlatformNot {
        target: &'a str,
    },
    UpdaterCreating2 {
        dir: &'a str,
    },
    UpdaterClearing {
        path: &'a str,
    },
    UpdaterBlocking {
        path: &'a str,
    },
    UpdaterNotBlockUpdatesPointerKeptChanging {
        path: &'a str,
    },
    UpdaterUnblocking {
        path: &'a str,
    },
    UpdaterReading {
        path: &'a str,
    },
    UpdaterParsing {
        path: &'a str,
    },
    UpdaterSerializingPendingJson,
    UpdaterWriting {
        path: &'a str,
    },
    UpdaterStat2 {
        staged_path: &'a str,
    },
    UpdaterStagedBinarySizeChangedBetweenSessions {
        size: &'a str,
        actual_size: &'a str,
    },
    UpdaterOpening {
        staged_path: &'a str,
    },
    UpdaterHashingStagedBinary,
    UpdaterStagedBinarySha256DriftedBetweenSessions {
        sha256: &'a str,
        got: &'a str,
    },
    UpdaterReExecFailed {
        error: &'a str,
    },
    UpdaterSpawningNewBinary {
        exe: &'a str,
    },
    UpdaterNoBackupFoundNothingRollBack {
        backup: &'a str,
    },
    UpdaterRenamingSwapStep {
        exe: &'a str,
        rolling: &'a str,
    },
    UpdaterRollbackFailedStepStateRestored {
        error: &'a str,
    },
    UpdaterRollbackSucceededTmpFileMovedDelete {
        rolling: &'a str,
        backup: &'a str,
        error: &'a str,
    },

    // ── errors and notices of sign-in, SSH keys and Grape ──
    AuthSshAgentSocketConfigured,
    AuthConnectSshAgent,
    AuthVerifySshAgentOwnership,
    AuthIdentifySshAgentProcess,
    AuthSshAgentBelongsDifferentOsUser,
    AuthAgentIdentityVerificationUnavailablePlatform,
    AuthSavedCredentialsLoadSystemOpensshAgent,
    AuthSshAgentExecutableSystemOwnedProtected,
    AuthInspectSystemSshAgentJob,
    AuthAgentSocketMatchProtectedMacosOpenssh,
    AuthLocateWindowsSystemDirectory,
    AuthWindowsOpensshAgentServiceUnavailable,
    AuthIdentifyWindowsSshAgent,
    AuthInspectWindowsSshAgent,
    AuthIdentifyWindowsSshAgentExecutable,
    AuthSavedCredentialsRequireSystemWindowsOpenssh,
    AuthInspectWindowsOpensshService,
    AuthWindowsOpensshAgentServiceNotConfigured,
    AuthAgentPipeBelongRunningWindowsOpenssh,
    AuthAgentVerificationUnsupported,
    AuthSystemOpensshSshAddUnavailable,
    AuthCreatePrivateSshKeyLoadingTerminal,
    AuthInvalidSystemDirectory,
    AuthInvalidSystemPath,
    AuthReadKeyLoadingTerminal,
    AuthWriteKeyLoadingTerminal,
    AuthStartSystemSshAdd,
    AuthSshAddRejectedKeyReachAgent,
    AuthInspectSshAddCompletion,
    AuthSupplySshPassphrase,
    AuthSshPassphraseRejectedNoAutomaticRetry,
    AuthSshKeyLoadingTimedOut,
    AuthPassphraseNonemptySingleLineMostBytes,
    AuthInspectSshRegistrations,
    AuthInvalidSshRegistrationFile,
    AuthInvalidSshRegistrationMetadata,
    AuthUnsupportedSshRegistrationMetadata,
    AuthSshRegistrationDirectoryCannotSymlink,
    AuthInvalidSshRegistrationLock,
    AuthSshRegistrationsBusy,
    AuthCommitSshRegistrations,
    AuthSshKeyLifetimeSeconds,
    AuthSshKeyRegularFileMostKib,
    AuthSshKeyTooLarge,
    AuthRegisteredSshKeyChangedForgetRegister,
    AuthSshRegistrationCancelled,
    AuthSshKeyAlreadyRegisteredForgetBefore,
    AuthMostEightSshKeysRegistered,
    AuthSshRegistrationCancelledAgentKeyRemain,
    AuthSshRegistrationCancelledAutomaticLoadingDisabled,
    AuthOsKeyringSaveFailedAutomaticLoading,
    AuthSshRegistrationCancelledAutomaticLoadingDisabled2,
    AuthSshKeyNotRegistered,
    AuthSshKeyRegisteredUseAbsoluteRegistered,
    AuthAutomaticLoadingDisabledKeyringDeletionFailed,
    AuthSshRegistrationNoLongerExists,
    AuthSshLoadingCancelledAlreadyLoadedIdentities,
    AuthStartSshKeyLoadingWorker,
    AuthSshKeyLoadingFailedCheckAgent,
    AuthSaveSshPassphraseOsKeyring,
    AuthDisableKeyringInteraction,
    AuthOsKeyringLockedUnavailableSavedPassphrase,
    AuthDeleteSshPassphraseOsKeyring,
    AuthSecretServiceRequiresSystemLibsecretSecret,
    AuthStartSystemSecretServiceClient,
    AuthProvidePassphraseSecretService,
    AuthInvalidSecretServiceResponse,
    AuthSecretServiceUnavailableLockedReturnedInvalid,
    AuthInvalidStoredPassphrase,
    AuthSecretServiceItemLockedMissing,
    AuthAmbiguousSecretServiceEntries,
    AuthOsKeyringUnsupportedPlatform,
    AuthGrapeUrlTooLong,
    AuthGrapeRequiresHttpsHttpAllowedLiteral,
    AuthInvalidGrapeCredentialFileReconnect,
    AuthGrapeCredentialsPrivateChmod,
    AuthInvalidGrapeCredentialsReconnect,
    AuthAnotherGrapeConnectionOperationAlreadyProgress,
    AuthGrapeResponseExceedsLimit,
    AuthInvalidGrapeAuthorizationResponse,
    AuthReachGrapeAuthorizationService,
    AuthGrapeAuthorizationAvailableServiceYetServer {
        cloud_app: &'a str,
    },
    AuthGrapeAuthorizationUnavailableHttp {
        status: &'a str,
    },
    AuthGrapeReturnedInvalidAuthorizationGrant,
    AuthGrapeAuthorizationPollingFailedPreviousConnection,
    AuthGrapeAuthorizationFailedHttp {
        status: &'a str,
    },
    AuthGrapeAuthorizationDenied,
    AuthGrapeAuthorizationExpiredAlreadyConsumed,
    AuthGrapeReturnedInvalidCredential,
    AuthGrapeRevocationFailedLocalConnectionRetained,
    AuthGrapeRevocationFailedHttpLocalConnection {
        status: &'a str,
    },
    AuthRefreshSystemProxySettingsCheckProxy,
    AuthInvalidProxyConfigurationCheckProxy,
    AuthFailedBuildHttpClient,
    AuthFailedCreateTempAuthFile {
        tmp_path: &'a str,
    },
    AuthFailedWriteAuthContent,
    AuthFailedSyncAuthFile,
    AuthFailedAtomicallyReplaceAuthFile {
        tmp_path: &'a str,
        path: &'a str,
    },
    AuthFailedChmod {
        path: &'a str,
    },
    AuthInvalidAuthFilePathPleaseUse,
    AuthFailedCreateTempAuthFileBeside {
        path: &'a str,
    },
    AuthFailedAtomicallyReplaceAuthFile2 {
        path: &'a str,
    },
    AuthFailedWriteAuthFile {
        path: &'a str,
    },
    AuthFailedChmod2 {
        path: &'a str,
    },
    AuthFailedCreateParentDirectory {
        path: &'a str,
    },
    AuthFailedCreateAuthDirectory {
        path: &'a str,
    },
    AuthInvalidAuthCheckResponse,
    AuthOauthLoginCheckFailedAfterConsecutive {
        consecutive_failures: &'a str,
    },
    AuthPollOnceThreadPanicked,
    AuthFailedParseAuthTokenResponse,
    AuthFinishThreadPanicked,
    AuthTlsFallbackAlsoFailed,
    AuthStartLoginThreadPanicked,
    AuthFailedParseAuthLoginResponse,
    AuthBrowserDidnTOpenOpenUrl,
    AuthPressEscCancel,
    AuthLoginPollerStoppedUnexpectedly,
    AuthLoginCancelledUser,
    AuthFailedOpenBrowser,
    AuthAndroidOpenAuthorizationUrlShownScreen,
    AuthRefusingOpenNonWebAuthorizationUrl,
    AuthNotOpenBrowserShellexecutewReturned {
        code: &'a str,
    },
    AuthUnsupportedPlatformBrowserAutoOpen,
    AuthFailedReadBrokerResponseBody,
    AuthRefreshAccessTokenThreadPanicked,
    AuthInvalidAuthTomlPleaseUseLogin,
    AuthLoggedPleaseUseLoginFirst,
    AuthLoginAccountChangedPleaseRetryRequest,
    AuthTokenExpiredRefreshFailed,
    AuthFailedRemoveAuthFile,
    AuthFailedReadAuthFile {
        auth_path: &'a str,
    },
    AuthFailedParseAuthFile {
        auth_path: &'a str,
    },
    AuthFailedCreateAuthDirectory2,
    AuthFailedOpenAuthRefreshLock,
    AuthFailedAcquireAuthRefreshLock,
    AuthFailedSerializeAuthInfo,
    AuthFailedWriteAuthFile2,
    AuthFailedSetAuthFilePermissions,
    AuthParseAuthKeysResponse,
    AuthAuthKeysResponseMissingKey,
    AuthParseModelsResponse,
    AuthBindLoopbackCallbackPort,
    AuthSetCallbackListenerNonBlocking,
    AuthAcceptCallbackConnection,

    // ── errors and notices of the configuration file ──
    ConfigCannotReadProjectSearchConfig {
        path: &'a str,
        error: &'a str,
    },
    ConfigCannotReadProjectSearchConfig2 {
        path: &'a str,
    },
    ConfigProjectSearchConfigTooLarge {
        path: &'a str,
    },
    ConfigInvalidProjectSearchConfig {
        path: &'a str,
        message: &'a str,
    },
    ConfigProjectSearchConfigTable,
    ConfigUnknownProjectSearchSetting {
        key: &'a str,
    },
    ConfigInvalidProjectSearchSettingType {
        path: &'a str,
    },
    ConfigProviderAccountMissingProvider {
        id: &'a str,
    },
    ConfigProviderAccountUsesWhichDefaultEndpoint {
        id: &'a str,
        provider: &'a str,
    },
    ConfigModelMissingModel {
        id: &'a str,
    },
    ConfigModelMissingAccount {
        id: &'a str,
    },
    ConfigModelReferencesUnknownAccount {
        id: &'a str,
        account: &'a str,
    },
    ConfigModelContextWindow {
        id: &'a str,
    },
    ConfigModelMaxTokens {
        id: &'a str,
    },
    ConfigDefaultModelMatchAnyModelProfile {
        sel: &'a str,
    },
    ConfigProviderAccountCollidesLegacyProviderSame {
        id: &'a str,
    },
    ConfigModelCollidesLegacyProviderSameName {
        id: &'a str,
    },
    ConfigLegacyProviderNotFound {
        name: &'a str,
    },
    ConfigUpgradeNewSchemaAccountModelAlready {
        name: &'a str,
    },
    ConfigModelSelectedSetDefaultModelDefault,
    ConfigModelNotFound {
        selection_id: &'a str,
    },
    ConfigModelReferencesUnknownAccount2 {
        selection_id: &'a str,
        account: &'a str,
    },
    ConfigFailedReadConfig {
        path: &'a str,
    },
    ConfigFailedParseConfig {
        path: &'a str,
    },
    ConfigProvidersIgnored {
        name: &'a str,
        error: &'a str,
    },
    /// The file `ATOMCODE_CA_BUNDLE` names cannot be read.
    ConfigCaBundleUnreadable {
        path: &'a str,
        error: &'a str,
    },
    /// The file `ATOMCODE_CA_BUNDLE` names holds no certificate to trust.
    ConfigCaBundleEmpty {
        path: &'a str,
    },
    /// A key of `[lsp.servers.<extension>]` nothing reads, by name only: its
    /// value may be private.
    ConfigUnknownLspServerOption {
        extension: &'a str,
        key: &'a str,
        meant: Option<&'a str>,
    },
    ConfigDefaultProviderUnavailableUsing {
        unavailable: &'a str,
        fallback: &'a str,
    },
    ConfigDefaultProviderUnavailableValidProvidersRemain {
        unavailable: &'a str,
    },
    ConfigProvidersConfiguredRunLoginProvider,
    ConfigSeedConfigDefaultProviderMatchAny {
        default_provider: &'a str,
    },
    ConfigQualityConfiguredGatesConfigureQualityGates,
    ConfigQualitySupportsMostGates,
    ConfigQualityGatesNeedUniqueNonemptyNames,
    ConfigQualityTimeoutSecsBetween,
    ConfigModelEffectiveWindowIgnored {
        id: &'a str,
    },
    ConfigModelEffectiveWindowAboveContextWindow {
        id: &'a str,
        budget: &'a str,
        context_window: &'a str,
    },
    ConfigUnknownColourUseAutoRrggbb {
        value: &'a str,
        roles: &'a str,
    },
    ConfigUnknownStatusFieldExpected {
        id: &'a str,
        segments: &'a str,
    },
    ConfigStatusFieldListedTwice {
        id: &'a str,
    },
    ConfigExpectedFieldColourGot {
        pair: &'a str,
    },
    ConfigUnknownStatusFieldExpected2 {
        id: &'a str,
        separator: &'a str,
        segments: &'a str,
    },
    ConfigStatusFieldColouredTwice {
        id: &'a str,
    },
    ConfigModeModelSelectionCannotEmpty,
    ConfigConfigFileNotTable {
        parent: &'a str,
    },
    ConfigConfigFileNotTable2 {
        parent: &'a str,
        id: &'a str,
    },
    ConfigCannotPreserveHeaderNotStored,
    ConfigProviderNotFound {
        provider_name: &'a str,
    },
    ConfigSerializeProviderConfigurationFailed {
        error: &'a str,
    },
    ConfigInvalidHttpHeaderName,
    ConfigTransportProxyHeadersCannotOverridden,
    ConfigInvalidHttpHeaderValue,
    ConfigDuplicateHttpHeaderName,
    ConfigInvalidScheduledTaskId {
        id: &'a str,
    },
    ConfigExpectedTrueFalse,
    ConfigExpectedOneAutoEnabledDisabled,
    ConfigExpectedInteger,
    ConfigValueBetween {
        min: &'a str,
        max: &'a str,
    },
    ConfigExpectedOne {
        values: &'a str,
    },
    ConfigThereProxyPinNoneSetWhen,
    ConfigEnterAccountFullShownAddressHides,
    ConfigActiveModelSelectionTemporaryPersistedConfig {
        selection: &'a str,
    },
    ConfigExpectedIntegerBetween {
        max: &'a str,
    },
    ConfigValueLeastUseDisableAutomaticRetries,
    ConfigFailedReadConfigDocument {
        path: &'a str,
    },
    ConfigFailedParseConfigDocument {
        path: &'a str,
    },
    ConfigFailedOpenConfigLock {
        lock_path: &'a str,
    },
    ConfigFailedLockConfig {
        lock_path: &'a str,
    },
    ConfigFailedUnlockConfig {
        lock_path: &'a str,
    },
    ConfigFailedCreateConfigDirectory {
        parent: &'a str,
    },
    ConfigConfigNotUtf {
        path: &'a str,
    },
    ConfigFailedCreateTemporaryConfig {
        parent: &'a str,
    },
    ConfigFailedWriteTemporaryConfig {
        path: &'a str,
    },
    ConfigFailedSyncTemporaryConfig {
        path: &'a str,
    },
    ConfigFailedAtomicallyReplaceConfig {
        path: &'a str,
    },
    ConfigFailedSyncConfigDirectory {
        parent: &'a str,
    },
    ConfigVisionPreprocessingModelNotResolve,

    // ── errors and notices of CodingPlan ──
    PlanLoggedRunAtomcodeLoginCodingplanFlow,
    PlanFailedBuildCodingplanHttpClient,
    PlanParseClaimV2ResponseBody {
        body: &'a str,
    },
    PlanParseModelsV3ResponseBody {
        body: &'a str,
    },
    PlanParseStatusV2ResponseBody {
        body: &'a str,
    },
    PlanParseUsageResponseBody {
        body: &'a str,
    },
    PlanCodingplanReturned {
        descriptor: &'a str,
        status: &'a str,
        body: &'a str,
    },
    PlanBuildClient {
        error: &'a str,
    },
    PlanAlreadyLogged {
        username: &'a str,
    },
    PlanPlanForce {
        plan_type: &'a str,
    },
    PlanAlreadyLogged2 {
        display: &'a str,
    },
    PlanLoginFailed {
        error: &'a str,
    },
    PlanAlreadyClaimedUnderReviewUsing {
        tier: &'a str,
    },
    PlanClaimed {
        tier: &'a str,
    },
    PlanClaimRefused {
        tier: &'a str,
    },
    PlanClaimRequest {
        tier: &'a str,
        error: &'a str,
    },
    PlanListModelsV3 {
        error: &'a str,
    },
    PlanServerReturnedEmptyModelListSet,
    PlanModelsAvailablePlanServerReturnedLocked {
        plan_type: &'a str,
        all_models: &'a str,
    },
    PlanCodingplanModelRefreshNotComplete,
    PlanPreparedProviderMissing {
        name: &'a str,
    },
    PlanBuildClient2,

    // ── errors and notices of the terminal screen ──
    TuiBothDefineDisableOne {
        id: &'a str,
        other: &'a str,
        name: &'a str,
    },
    TuiUnexpectedHostReply {
        value: &'a str,
    },
    TuiExpectedReadableRegularFile {
        full: &'a str,
    },
    TuiUnexpectedRewindReply {
        value: &'a str,
    },
    TuiUnknownStatusField {
        id: &'a str,
    },
    TuiUnknownColour {
        value: &'a str,
    },
    TuiEmptyShortcut,
    TuiUnknownModifier {
        modifier: &'a str,
    },
    TuiDuplicateModifier {
        modifier: &'a str,
    },
    TuiUnsupportedShortcut {
        text: &'a str,
    },
    TuiTextShortcutNeedsCtrlAltCmd,
    TuiReservedQuestions {
        key: &'a str,
    },
    TuiDuplicateShortcut {
        key: &'a str,
    },
    TuiConflictsCustomNewline {
        press: &'a str,
    },
    TuiBothBindDisableOne {
        owner: &'a str,
        id: &'a str,
        press: &'a str,
    },
    TuiReservedNavigationCancellation {
        key: &'a str,
    },
    TuiAlreadyAssignedAnotherAction {
        key: &'a str,
    },
    TuiGoalPausedGoalReport {
        duration: &'a str,
    },
    TuiGoalRetryingS {
        secs: &'a str,
    },
    TuiGoalContinuing {
        duration: &'a str,
    },
    TuiGoalActive {
        duration: &'a str,
    },
    TuiFullScreenTerminal {
        describe: &'a str,
    },
    TuiConnectionAgentLauncherProvidesAgentConnection,
    TuiTerminalInputFailed {
        error: &'a str,
    },
    TuiColorsNotNoneTrue {
        value: &'a str,
    },
    TuiCannotTakeTerminal {
        error: &'a str,
    },
    TuiDshIndexUnavailable,
    TuiDshInstallOptionsUnavailable,
    TuiBatchModelSavingUnavailable,
    TuiPaletteKeyNotSingleCharacter {
        key: &'a str,
    },
    TuiDuplicateShortcut2 {
        name: &'a str,
    },
    TuiCapabilityInstallationUnavailable,
    TuiAtomcodeEarlierShellLinesOmitted {
        omitted: &'a str,
    },
    TuiSetWindowsConsoleUtfCodePages {
        input: &'a str,
        output: &'a str,
    },
    TuiThemeNotAutoDarkLight {
        value: &'a str,
    },

    // ── errors and notices of the coding runtime ──
    RunProjectPolicyChangedProposalStale,
    RunMissingProjectSettingsDirectory,
    RunProjectSettingsDirectorySymlink,
    RunInvalidPermissionWriterLock,
    RunSettingsRegularNonSymlinkJsonFile,
    RunSettingsContainMalformedPermissionRules,
    RunFileAllowRulesAuthorizedReviewThem,
    RunExpectedExactBashRule,
    RunProjectSaveCannotBroadenCommandWildcard,
    RunEmptyCommand,
    RunDenyRuleNowBlocksCommand,
    RunSettingsObject,
    RunPermissionsObject,
    RunPermissionsAllowArray,
    RunPermissionsAllowContainsNonStringRule,
    RunCannotReadPermissions {
        path: &'a str,
        error: &'a str,
    },
    RunInvalidPermissionSettingsExpectedRegularFile {
        path: &'a str,
    },
    RunInvalidPermissionSettings {
        path: &'a str,
        error: &'a str,
    },
    RunInvalidPermissionSettingsExpectedJsonObject {
        path: &'a str,
    },
    RunInvalidPermissionSettingsPermissionsObject {
        path: &'a str,
    },
    RunInvalidPermissionRuleExpectedToolTool {
        path: &'a str,
    },
    RunQualityEvidenceExceedsReadLimit,
    RunQualityEvidenceBelongsDifferentSession,
    RunCompletedQualityAttemptWaive,
    RunUnverifiedFailedStaleResultExplicitlyWaived,
    RunUsageQualityOffStatusEvidenceWaive,
    RunQualityRequiresReadableGitWorktreeInitial,
    RunQualitySnapshotExceedsMibLimit,
    RunQualityFileSnapshotExceedsMibTotal,
    RunQualityFileGrewBeyondMibWhile,
    RunQualityCannotSnapshot {
        path: &'a str,
    },
    RunQualityEvidencePathUnavailable,
    RunQualityEvidenceDirectoryUnavailable,
    RunQualityEvidenceNotSaved {
        error: &'a str,
    },
    RunEvidencePersistenceFailed {
        error: &'a str,
    },
    RunQualityChecking {
        name: &'a str,
    },
    RunAtomgitToolSetupFailed {
        error: &'a str,
    },
    RunGrapeToolSetupFailed {
        error: &'a str,
    },
    RunMcpToolDiscoveryStillRunningTry,
    RunMcpServerNotConfigured {
        server: &'a str,
    },
    RunMcpServerNoConfigFileEdit {
        server: &'a str,
    },
    RunSessionSnapshotVersionUnsupportedKernelSupports {
        version: &'a str,
        snapshot_version: &'a str,
    },
    RunFailedReadCustomInitPrompt {
        path: &'a str,
        error: &'a str,
    },
    RunFailedInspectCustomInitPrompt {
        path: &'a str,
        error: &'a str,
    },
    RunCustomInitPromptUtf {
        path: &'a str,
        error: &'a str,
    },
    RunCustomInitPromptEmpty {
        path: &'a str,
    },
    RunCustomInitPromptTooLargeBytes {
        path: &'a str,
        actual: &'a str,
        max_custom_init_prompt_bytes: &'a str,
    },
    RunSessionChangedWhileAcquiringLease {
        id: &'a str,
    },
    RunSessionEarlierWriteFailedNothingMore {
        session_id: &'a str,
    },
    RunSessionWritingLogFailed {
        session_id: &'a str,
        error: &'a str,
    },
    RunSessionEarlierWriteFailedNothingMore2 {
        id: &'a str,
    },
    RunSessionWritingLogFailed2 {
        id: &'a str,
        error: &'a str,
    },
    RunSessionRuntimeHoldsNoLease {
        session_id: &'a str,
    },
    RunSessionLogCannotKeptNotRun {
        session_id: &'a str,
        error: &'a str,
    },
    RunStopping {
        error: &'a str,
    },
    RunOriginalImagesNotKeptDisplay {
        error: &'a str,
    },
    RunPermissionsIgnoringMalformedRuleExpectedTool {
        raw: &'a str,
    },
    RunModeModel {
        selection: &'a str,
        error: &'a str,
    },
    RunModelNotSupportReasoningEffort {
        provider_name: &'a str,
        effort: &'a str,
    },
    RunModelNotSupportRestoredReasoningEffort {
        provider_name: &'a str,
        effort: &'a str,
    },
    RunInvalidQueueCheckpoint,
    RunInvalidDuplicateQueueReceipt,
    RunQualityUnavailableHost,
    RunGoalRecheckUnavailable,
    RunGoalReportUnavailable,
    RunGoalQuestionsUnavailable,
    RunMcpServerDisabledEnableFirst {
        server: &'a str,
    },
    RunChangeMcpServerSavedTurnStarted {
        server: &'a str,
    },
    RunRewindCompensationFailed {
        error: &'a str,
        compensation: &'a str,
    },
    RunScheduledS {
        delay_seconds: &'a str,
        reason: &'a str,
    },
    RunStoppedNewToolEvidenceConsecutiveRounds {
        no_progress: &'a str,
    },
    RunGoal {
        note: &'a str,
    },
    RunEndedModelFailed,
    RunEndedModelSilent,
    RunEndedLimited,
    RunEndedRepeating,
    RunEndedAtLimit,
    RunEndedCancelled,
    RunEndedEarly,
    RunBoundedLoggedEvidenceRemainsInsufficientGoal {
        detail: &'a str,
    },
    RunEvaluationRecoveryBudgetExhaustedGoalRetained {
        detail: &'a str,
    },
    RunEvaluatorFailedGoalRetained {
        error: &'a str,
    },
    RunAccountChanged,
    RunQuotaAccountChanged,
    RunMcpReconnectTaskFailed {
        error: &'a str,
    },
    RunSessionLogReadUndoRuntimeStopped {
        error: &'a str,
        health: &'a str,
    },
    RunRewindCheckpointUpdateFailed {
        error: &'a str,
    },
    RunRewindCheckpointTaskFailed {
        error: &'a str,
    },
    RunRewindFailed {
        recover: &'a str,
        error: &'a str,
    },
    RunRewindTaskFailed {
        recover: &'a str,
        error: &'a str,
    },
    RunProviderReconfigureRollbackFailed {
        rollback_error: &'a str,
    },
    RunCandidateCleanupFailed {
        error: &'a str,
        cleanup_error: &'a str,
    },
    RunCanonicalNativeSessionHealthCheckFailed {
        health: &'a str,
    },
    RunUndoPersistenceProvenSafeRuntimeStopped {
        error: &'a str,
        detail: &'a str,
    },
    RunUndoRollbackPersistenceFailed {
        error: &'a str,
    },
    RunUndoRollbackPersistenceFailedRuntimeStopped {
        error: &'a str,
    },
    RunUndoRollbackFailed {
        rollback_error: &'a str,
    },
    RunSnapshotRestoreFailed {
        error: &'a str,
    },
    RunConversationRestorePersistenceFailedRuntimeStopped {
        reason: &'a str,
    },
    RunConversationRestoreRollbackFailed {
        rollback_error: &'a str,
    },
    RunCompactionPersistenceBecameUncertainRuntimeStopped {
        error: &'a str,
    },
    RunSessionPersistenceBecameUncertainRuntimeStopped {
        error: &'a str,
    },
    RunTurnFailedGoalRetainedSendMessage {
        reason: &'a str,
    },
    RunResumedPromptPreparedReplayStaysPending {
        error: &'a str,
    },
    RunCannotForkSession {
        error: &'a str,
    },
    RunPreparedSessionLeaseNot {
        id: &'a str,
        other: &'a str,
    },
    RunSessionWorkingDirectoryNotAbsolute {
        working_dir: &'a str,
    },
    RunSessionWorkingDirectoryNotDirectory {
        working_dir: &'a str,
    },
    RunCannotChangeDirectory {
        target: &'a str,
        error: &'a str,
    },
    RunWorkingDirectoryNotDirectory {
        canonical: &'a str,
    },
    RunFailedDiscardUncommittedSession {
        id: &'a str,
        error: &'a str,
    },
    RunQuotaCheckTimedOut,
    RunSnapshotRollbackPersistenceFailed {
        error: &'a str,
    },
    RunFollowupNotStartNewTurn,
    RunNotReadSessionLog {
        error: &'a str,
    },
    RunSessionPersistenceBecameUncertainWhileStopping {
        error: &'a str,
    },
    RunSessionPersistenceBecameUncertainWhileStopping2 {
        error: &'a str,
    },

    // ── errors and notices of the web service ──
    WebFailedLoadConfig {
        error: &'a str,
    },
    WebProviderNameCannotEmpty,
    WebProviderNameCannot,
    WebProviderNameContainNulNewlineCarriage,
    WebFailedUpdateConfig {
        error: &'a str,
    },
    WebModePreferencesSavedLiveApplicationFailed {
        error: &'a str,
    },
    WebModelSelectionIdEmptyContainsInvalid,
    WebSelectBetweenModels,
    WebProviderAccountNotFound {
        account_id: &'a str,
    },
    WebRuntimeProviderAccountsCannotModified,
    WebModelCannotEmpty,
    WebContextWindowGreaterZero,
    WebMaxTokensGreaterZero,
    WebDuplicateModelRequest {
        model: &'a str,
    },
    WebModelAlreadyExistsAccount {
        model: &'a str,
        account_id: &'a str,
    },
    WebDuplicateModelSelectionRequest {
        selection_id: &'a str,
    },
    WebModelSelectionAlreadyExists {
        selection_id: &'a str,
    },
    WebModelEndpointReturnedHttp {
        status: &'a str,
        suffix: &'a str,
    },
    WebProviderAccountNotFound2,
    WebManagedCodingplanProviderAccount,
    WebManagedCodingplanProvider,
    WebModelSelectionAlreadyExists2 {
        name: &'a str,
    },
    WebProviderAlreadyExists {
        name: &'a str,
    },
    WebProviderAlreadyExists2 {
        final_name: &'a str,
    },
    WebAccountModelNotFound {
        name: &'a str,
    },
    WebProviderNotFound {
        name: &'a str,
    },
    WebProviderNotFound2 {
        name: &'a str,
    },
    WebProviderAlreadyExists3 {
        final_name: &'a str,
    },
    WebProviderVanishedAfterUpdate {
        final_name: &'a str,
    },
    WebProviderNotFound3 {
        requested: &'a str,
    },
    WebProviderVanishedAfterUpdate2 {
        name: &'a str,
    },
    WebManagedLoginCannotChangedHere {
        id: &'a str,
    },
    WebNotConfiguration {
        id: &'a str,
    },
    WebAlreadyConfiguration {
        id: &'a str,
    },
    WebAlreadyUnderAccount {
        model: &'a str,
    },
    WebLegacyEntryDisplayNameAddModel {
        id: &'a str,
    },
    WebUnknownReasoningLevel {
        level: &'a str,
    },
    WebReasoningLevelNotOneModelOffers {
        error: &'a str,
        allowed: &'a str,
    },
    WebUnknownProvider {
        provider: &'a str,
    },
    WebUnknownProvider2 {
        protocol: &'a str,
    },
    WebReasoningHistoryNotPreserveExcludeInclude {
        value: &'a str,
    },
    WebSwitchTaskSProjectBeforeChanging,
    WebWorkingDirectoryNotDirectory,
    WebTranscriptionPackageFailed {
        package: &'a str,
        error: &'a str,
    },
    WebRecordingDirectoryNotAvailable {
        root: &'a str,
        error: &'a str,
    },
    WebCannotReadRecording {
        path: &'a str,
        error: &'a str,
    },
    WebRecordingOutside {
        root: &'a str,
    },
    WebCannotReadRecording2 {
        resolved: &'a str,
        error: &'a str,
    },
    WebRecordingBytesTooShortWavFile {
        size: &'a str,
    },
    WebRecordingBytesLimit {
        size: &'a str,
        max_recording_bytes: &'a str,
    },
    WebRecordingGrewPastByteLimitWhile {
        max_recording_bytes: &'a str,
    },
    WebRecordingNotWavFile,
    WebTranscriptionTaskPanicked {
        error: &'a str,
    },
    WebProviderNoLongerConfigured {
        provider: &'a str,
    },
    WebProviderNoBaseUrl {
        provider: &'a str,
    },
    WebProviderNoUsableCredential {
        provider: &'a str,
    },
    WebCannotBuildHttpClient {
        error: &'a str,
    },
    WebCannotReach {
        url: &'a str,
        error: &'a str,
    },
    WebAnswered {
        url: &'a str,
        status: &'a str,
        detail: &'a str,
    },
    WebTranscriptionEndpointReturnedUnreadableJson {
        error: &'a str,
    },
    WebInvalidProjectSessionBucket,
    WebProviderNotFound4 {
        resolved: &'a str,
    },
    WebProviderBuildTaskPanicked {
        error: &'a str,
    },
    WebProviderConstructionFailed {
        error: &'a str,
    },
    WebSessionIdRequiredUndo,
    WebSessionNotFound {
        sid: &'a str,
    },
    WebSessionIdRequiredContext,
    WebMemoryDeletionFailedAfterEntriesRemoved {
        removed: &'a str,
        path: &'a str,
        error: &'a str,
    },
    WebSessionIdRequiredCompact,
    WebModelProxy {
        mode: &'a str,
    },
    WebSessionIdRequiredCost,
    WebSessionIdRequiredTodo,
    WebQualityCommandRequiresCurrentLiveSession {
        error: &'a str,
    },
    WebSessionIdRequiredQuality,
    WebUnknownCommand {
        value: &'a str,
    },
    WebHomeSetGitSCredentialStore,
    WebUnsupportedSchemeGiveHttpsDefaultHttp {
        value: &'a str,
    },
    WebCannotReadLeftUntouched {
        path: &'a str,
    },
    WebLinkFileCannotReachedLeftUntouched {
        path: &'a str,
    },
    WebHostNameGiveAtomgitComRepository {
        host: &'a str,
    },
    WebEmpty {
        what: &'a str,
    },
    WebOneLine {
        what: &'a str,
    },
    WebCloneDestinationRelativePathInsideProject {
        dir: &'a str,
    },
    WebDeriveDestinationDirectoryPassOneExplicitly {
        url: &'a str,
    },
    WebCloneDestinationAlreadyExists {
        dir: &'a str,
    },
    WebGitStatusFailed {
        error: &'a str,
    },
    WebPathRelativeInsideRepository {
        path: &'a str,
    },
    WebCannotInspectUntrackedFile {
        relative: &'a str,
        error: &'a str,
    },
    WebUntrackedDiffRequiresRegularFileInside,
    WebCannotResolveRepositoryRoot {
        error: &'a str,
    },
    WebCannotResolveUntrackedFile {
        relative: &'a str,
        error: &'a str,
    },
    WebUntrackedFileResolvesOutsideRepository,
    WebGitDiffExited {
        status: &'a str,
    },
    WebFailedRunGit {
        error: &'a str,
    },
    WebGitTimedOutAfterS {
        what: &'a str,
        seconds: &'a str,
    },
    WebGitExited {
        status: &'a str,
    },
    WebFailedWaitGit {
        error: &'a str,
    },
    WebFailedReadGitDiff {
        error: &'a str,
    },
    WebFailedStopOversizedGitDiff {
        error: &'a str,
    },
    WebFailedReadGitDiffError {
        error: &'a str,
    },
    WebGitDiffTimedOutAfterS {
        seconds: &'a str,
    },
    WebNoPathsGiven,
    WebPathRelativeInsideRepository2 {
        raw: &'a str,
    },
    WebAutoModeNotSavedStartupDefault,
    WebModelSwitchedSavingDefaultFailed {
        error: &'a str,
    },
    WebCompactCompletedWithoutResumableSessionSnapshot,
    WebCompactFailed {
        error: &'a str,
    },
    WebProviderReloadFailed {
        error: &'a str,
    },
    WebProviderDeactivationFailed {
        error: &'a str,
    },
    WebSnapshotRestoreFailed {
        error: &'a str,
    },
    WebUndoFailed {
        error: &'a str,
    },
    WebProviderLongerConfiguredSelectAvailableModel {
        provider: &'a str,
    },
    WebConfigSavedLiveProviderSynchronizationFailed {
        error: &'a str,
    },
    WebConfigSavedLiveProviderReloadFailed {
        error: &'a str,
    },
    WebLiveEventSerializationFailed {
        error: &'a str,
    },
    WebLiveStreamLaggedEventsReconnect {
        skipped: &'a str,
    },
    WebUnknownQueueAction {
        value: &'a str,
    },
    WebVlProviderNotFoundConfig {
        vl_name: &'a str,
    },
    WebNoVisionModelConfigured {
        image_rejected: &'a str,
    },
    WebVisionModelNotFound {
        image_rejected: &'a str,
    },
    WebSelectedVisionModelNotAcceptImages {
        image_rejected: &'a str,
    },
    WebCannotReadConfiguration {
        image_rejected: &'a str,
    },
    WebModelNotFound {
        image_rejected: &'a str,
    },
    WebLoadProviderConfigFailed {
        error: &'a str,
    },
    WebProviderReloadRejected {
        error: &'a str,
    },
    WebDetermineImageInputModel {
        error: &'a str,
    },
    WebLiveSubmitRejected {
        error: &'a str,
    },
    WebRequestBodyNotRead {
        error: &'a str,
    },
    WebSessionIdNot {
        field: &'a str,
        named: &'a str,
    },
    WebSessionSwitchRejected {
        error: &'a str,
    },
    WebProviderNotFound5 {
        provider: &'a str,
    },
    WebProviderSessionRejected {
        error: &'a str,
    },
    WebStopCurrentTaskBeforeChangingMode,
    WebInvalidReasoningEffort {
        value: &'a str,
    },
    WebReasoningEffortNotSupported {
        level: &'a str,
        target: &'a str,
    },
    WebProviderNotFound6 {
        target: &'a str,
    },
    WebReasoningEffortNotSupported2 {
        target: &'a str,
    },
    WebSaveProviderConfigFailed {
        error: &'a str,
    },
    WebProviderReloadRejectedConfigRollbackFailed {
        error: &'a str,
        rollback: &'a str,
    },
    WebUserInputRequestNotAccepted {
        error: &'a str,
    },
    WebPolicyInterventionResolutionNotAccepted {
        error: &'a str,
    },
    WebCannotBuildHttpClient2 {
        error: &'a str,
    },
    WebCannotFetch {
        url: &'a str,
        error: &'a str,
    },
    WebReturned {
        url: &'a str,
        status: &'a str,
    },
    WebCannotRead {
        url: &'a str,
        error: &'a str,
    },
    WebMarketDocumentOverByteLimit {
        max_document_bytes: &'a str,
    },
    WebCannotReadNotValidUtf {
        url: &'a str,
    },
    WebCannotRead2 {
        file: &'a str,
        error: &'a str,
    },
    WebCannotRead3 {
        path: &'a str,
        error: &'a str,
    },
    WebCannotWrite {
        path: &'a str,
        error: &'a str,
    },
    WebMarketNotPublishProviderCalled {
        name: &'a str,
    },
    WebMarketEntryNoDownloadLocation,
    WebDownloadFailed {
        error: &'a str,
    },
    WebDownloadFailedHttp {
        status: &'a str,
    },
    WebArtifactOverByteLimit {
        max_artifact_bytes: &'a str,
    },
    WebFileOverByteLimit {
        cap: &'a str,
    },
    WebCannotCreate {
        dir: &'a str,
        error: &'a str,
    },
    WebMarketPublishesNoSha256 {
        name: &'a str,
    },
    WebSha256MismatchExpectedGot {
        expected: &'a str,
        actual: &'a str,
    },
    WebInstallTaskFailed {
        error: &'a str,
    },
    WebCannotCreate2 {
        parent: &'a str,
        error: &'a str,
    },
    WebCannotEncodeDataDirRegistry {
        error: &'a str,
    },
    WebInvalidPackageName {
        package: &'a str,
    },
    WebNoCommandBuildPluginhostInstalled {
        package: &'a str,
    },
    WebCannotRun {
        package: &'a str,
        error: &'a str,
    },
    WebPrintedNoTranscript,
    WebExited {
        status: &'a str,
    },
    WebCannotRemove {
        name: &'a str,
        error: &'a str,
    },
    WebProbeTaskFailed {
        error: &'a str,
    },
    WebPluginhostNotInstalledBuild,
    WebCannotRunPluginhost {
        error: &'a str,
    },
    WebPluginhostExited {
        status: &'a str,
    },
    WebInvalidPackageName2 {
        name: &'a str,
    },
    WebNotInstalled {
        name: &'a str,
    },
    WebNoPreviousVersionRollBack {
        name: &'a str,
    },
    WebCannotMoveAside {
        current: &'a str,
        error: &'a str,
    },
    WebCannotRestorePreviousVersion {
        error: &'a str,
    },
    WebCannotKeepCurrentVersion {
        error: &'a str,
    },
    WebRollbackTaskFailed {
        error: &'a str,
    },
    WebRemoveTaskFailed {
        error: &'a str,
    },
    WebCannotReadBundle {
        path: &'a str,
        error: &'a str,
    },
    WebBundleOverSizeLimit,
    WebBundlePathLinkNameFilePoints {
        path: &'a str,
    },
    WebBundlePathNotRegularFile {
        path: &'a str,
    },
    WebBundleBytesOverByteLimit {
        size: &'a str,
        max_bundle_bytes: &'a str,
    },
    WebBundleUrlHttpsDigestTravelsPlaintext {
        url: &'a str,
    },
    WebBundleUrlHttps {
        url: &'a str,
    },
    WebEitherUrlPathRequired,
    WebBundleBytesOverByteLimit2 {
        length: &'a str,
        max_bundle_bytes: &'a str,
    },
    WebCannotCreate3 {
        root: &'a str,
        error: &'a str,
    },
    WebCannotCreateStagingDir {
        error: &'a str,
    },
    WebCannotReplace {
        destination: &'a str,
        error: &'a str,
    },
    WebCannotInstall {
        destination: &'a str,
        error: &'a str,
    },
    WebCannotEncodePythonLinkRegistry {
        error: &'a str,
    },
    WebPythonPackagesDirectoryMissingBundle {
        python_packages: &'a str,
    },
    WebCannotCreate4 {
        target_root: &'a str,
        error: &'a str,
    },
    WebCannotRead4 {
        source: &'a str,
        error: &'a str,
    },
    WebAlreadyProvidedPackage {
        name: &'a str,
        owner: &'a str,
    },
    WebAlreadyExistsPythonPackages {
        name: &'a str,
    },
    WebCannotLink {
        name: &'a str,
        error: &'a str,
    },
    WebCannotEncodeDataLinkRegistry {
        error: &'a str,
    },
    WebInvalidLinkName {
        name: &'a str,
    },
    WebLinkTargetMissingBundle {
        relative: &'a str,
        name: &'a str,
    },
    WebAlreadyLinkedPackage {
        name: &'a str,
        owner: &'a str,
    },
    WebAlreadyExistsProductDirectory {
        name: &'a str,
    },
    WebBundleBytesOverByteLimit3 {
        total: &'a str,
        max_bundle_bytes: &'a str,
    },
    WebReadTaskFailed {
        error: &'a str,
    },
    WebBundleNotValidTarGz {
        error: &'a str,
    },
    WebCorruptBundleEntry {
        error: &'a str,
    },
    WebBundleMoreEntriesOverLimit {
        max_entries: &'a str,
    },
    WebCorruptBundlePath {
        error: &'a str,
    },
    WebBundleEntryEscapesPackageRoot {
        path: &'a str,
    },
    WebCannotCreate5 {
        target: &'a str,
        error: &'a str,
    },
    WebCorruptBundleLink {
        error: &'a str,
    },
    WebBundleLinkNoTarget {
        path: &'a str,
    },
    WebBundleEntryRegularFileDirectorySymlink {
        path: &'a str,
    },
    WebBundleEntryBytesOverByteLimit {
        path: &'a str,
        declared: &'a str,
        max_entry_bytes: &'a str,
    },
    WebBundleUnpacksMoreBytes {
        max_unpacked_bytes: &'a str,
    },
    WebCannotReadBundleEntry {
        error: &'a str,
    },
    WebBundleEntryUnpacksPastByteLimit {
        path: &'a str,
        cap: &'a str,
    },
    WebCannotWrite2 {
        target: &'a str,
        error: &'a str,
    },
    WebBundleLinkNoTargetCopy {
        relative: &'a str,
        link: &'a str,
    },
    WebBundleSymlinkEscapesPackageRoot {
        relative: &'a str,
        link: &'a str,
    },
    WebCannotCreateSymlink {
        target: &'a str,
        error: &'a str,
    },
    WebCannotResolveSymlinkWithoutSymlinkSupport {
        relative: &'a str,
        link: &'a str,
    },
    WebCannotResolveSymlinkWithoutSymlinkSupport2 {
        relative: &'a str,
        link: &'a str,
        copy_error: &'a str,
    },
    WebBundleHardLinkNoSourcePath {
        relative: &'a str,
    },
    WebBundleHardLinkEscapesPackageRoot {
        relative: &'a str,
        link: &'a str,
    },
    WebCannotLink2 {
        target: &'a str,
        source: &'a str,
        error: &'a str,
    },
    WebCannotLink3 {
        target: &'a str,
        source: &'a str,
        copy_error: &'a str,
    },
    WebBundleNoReadablePackageJson {
        error: &'a str,
    },
    WebPackageJsonInvalid {
        error: &'a str,
    },
    WebCannotSerializePackageJson {
        error: &'a str,
    },
    WebPackageNameZaZ0ZaZ0 {
        name: &'a str,
    },
    WebPackageVersionEmpty,
    WebInvalidSymbolName {
        symbol: &'a str,
    },
    WebAliasZaZ0ZaZ0End {
        alias: &'a str,
    },
    WebDataDirSingleDirectoryNameGot {
        directory: &'a str,
    },
    WebPythonPackagesRelativePathInsidePackage {
        python_packages: &'a str,
    },
    WebLinkTargetRelativePathInsidePackage {
        relative: &'a str,
        name: &'a str,
    },
    WebRequiresPackageNameGot {
        required: &'a str,
    },
    WebPackageRequiresItself {
        name: &'a str,
    },
    WebRequiresListsTwice {
        required: &'a str,
    },
    WebDigestLowercaseHexCharactersGot {
        path: &'a str,
        digest: &'a str,
    },
    WebDigestPathRelativePackage {
        path: &'a str,
    },
    WebPackagePublishesDigestWhichNotLoad {
        name: &'a str,
        path: &'a str,
    },
    WebEntryRelativePathInsidePackage {
        entry: &'a str,
    },
    WebEntryNotExistBundle {
        entry: &'a str,
    },
    WebLibraryRelativePathInsidePackage {
        library: &'a str,
    },
    WebCannotRead5 {
        library: &'a str,
        error: &'a str,
    },
    WebDigestMismatchExpectedGot {
        library: &'a str,
        expected: &'a str,
        actual: &'a str,
    },
    WebCommandHostItselfProvidesTakenOver {
        name: &'a str,
    },
    WebAlreadyProvidedPackage2 {
        name: &'a str,
        holder: &'a str,
    },
    WebAlreadyExistsNotLinkCannotTaken {
        name: &'a str,
        bin: &'a str,
    },
    WebCannotRemove2 {
        dir: &'a str,
        error: &'a str,
    },
    WebNoProviderConfiguredTaskCannotStart,
    WebWorkingDirectoryNotExist {
        working_dir: &'a str,
    },
    WebCannotStartRuntime {
        error: &'a str,
    },
    WebMcpNotBecomeReady {
        error: &'a str,
    },
    WebCannotSubmitTaskPrompt {
        error: &'a str,
    },
    WebSnapshotUnavailable {
        message: &'a str,
    },
    WebTurnEnded {
        reason: &'a str,
    },
    WebApprovalRequestSDeniedOnePresent {
        denied: &'a str,
    },
    WebSelectSessionFirst,
    WebSessionNotFound2,
    WebDirectoryExceedsEntries,
    WebRegularFilesPreviewed,
    WebPreviewLimitedMib,
    WebBinaryFileCannotPreviewed,
    WebFileTooLargeDownloadBytesLimit {
        size: &'a str,
        download_max_bytes: &'a str,
    },
    WebRegularFilesDownloaded,
    WebTerminalLimitReachedPerSessionPer,
    WebTerminalNotFound,
    WebExistingRegularTextFilesEdited,
    WebRegularFile,
    WebEditingLimitedMib,
    WebBinaryFilesCannotEdited,
    WebGitStdoutUnavailable,
    WebGitStderrUnavailable,
    WebWorkspaceNotGitRepository,
    WebTooManyGitFiltersDisableSafely,
    WebMissingAdditions,
    WebMissingDeletions,
    WebMissingNumstatPath,
    WebMissingRenameSource,
    WebMissingRenameDestination,
    WebInvalidNumstatCount,
    WebUnableReadGitLineStatistics,
    WebInvalidWorkspaceRelativeGitPath,
    WebInvalidGitStatusOutput,
    WebGitStatusExceedsFiles,
    WebUnableReadGitStatus,
    WebUntrackedDiffExceedsSizeLimit,
    WebUnableReadGitDiff,
    WebGitActionPathsStayInsideWorkspace,
    WebSelectLeastOneChangedFile,
    WebTooManyFilesOneGitAction,
    WebFilesDiscarded,
    WebDiscardingCannotLeaveWorkspace,
    WebUntrackedSymbolicLinkNotRemovedDiscard,
    WebExistingFilesDiscarded,
    WebGitChangesChangedDiscardedRefreshPanel,
    WebUnableCheckStagedFiles,
    WebRepositoryStagedFilesOutsideWorkspaceOpen,
    WebMissingGitStatusPath,
    WebCommitExceedsFiles,
    WebUnableReadCommit,
    WebLiveRuntimeOwnedProcessTuiForce,
    WebSessionNavigationFailed {
        error: &'a str,
    },
    WebSessionNotFoundCatalog {
        session_id: &'a str,
    },
    WebSessionNotHandedTerminal {
        session: &'a str,
    },
    WebSessionNotFoundCatalog2 {
        session: &'a str,
    },
    WebSessionNotFound3 {
        session_id: &'a str,
    },
    WebMcpReadinessWaitFailed {
        error: &'a str,
    },
    WebLiveHubJoinFailed {
        error: &'a str,
    },
    WebFailedUnbindPreviousLiveRuntime {
        error: &'a str,
    },
    WebFailedSetLiveMode {
        error: &'a str,
    },
    WebLiveHubBindFailed {
        error: &'a str,
    },
    WebHistoryChangedReopenSessionRefreshHistory,
    WebSessionBusy,
    WebLogoutFailed {
        error: &'a str,
    },
    WebCodingplanSetupFailed {
        error: &'a str,
    },
    WebCodingplanSetupTaskFailed {
        error: &'a str,
    },
    WebFailedWriteCodingplanSyncMarker {
        error: &'a str,
    },
    WebCodingplanAutoSyncFailed {
        error: &'a str,
    },
    WebInvalidMcpServerList,
    WebLiveSessionRequired,
    WebRuntimeUnavailable {
        message: &'a str,
    },
    WebChatSessionBecameActiveWhileTurn {
        session_id: &'a str,
    },
    WebChatOperationNoLongerActive,
    WebSecurityStartingUnauthenticatedAuthFullAgent {
        bound: &'a str,
        allow_remote_no_auth_env: &'a str,
    },
    WebSessionCatalogCoordinatorClosed {
        error: &'a str,
    },
    WebSessionCatalogTaskFailed {
        error: &'a str,
    },
    WebDirectoryNotExist {
        resolved: &'a str,
    },
    WebChanged {
        new_path: &'a str,
    },
    WebFailedListProjects {
        error: &'a str,
    },
    WebFailedUpdateWorkspace {
        error: &'a str,
    },
    WebFailedListSessions {
        error: &'a str,
    },
    WebSessionQueryAmbiguousAcrossLocations {
        query: &'a str,
        count: &'a str,
        places: &'a str,
    },
    WebFailedResolveSession {
        error: &'a str,
    },
    WebFailedReadSessionActivity {
        error: &'a str,
    },
    WebFailedLoadSession {
        error: &'a str,
    },
    WebSelectOneNonemptyCallIdSelect,
    WebUseTurnIdTurnIdsBoth,
    WebSelectBetweenOneSixTurns,
    WebTranscriptUnavailable {
        error: &'a str,
    },
    WebTranscriptTaskFailed {
        error: &'a str,
    },
    WebSessionDisplayTranscriptTimestampsUnavailable {
        session_id: &'a str,
        error: &'a str,
    },
    WebPresentationReferencesMissingTurnId {
        turn_id: &'a str,
    },
    WebFailedCreateWorkingDirectory {
        working_dir: &'a str,
        error: &'a str,
    },
    WebFailedCreateSession {
        error: &'a str,
    },
    WebFailedSaveSession {
        error: &'a str,
    },
    WebSessionCreatedLiveSwitchFailed {
        error: &'a str,
    },
    WebUnsupportedMessageRole {
        role: &'a str,
    },
    WebFailedSearchSessions {
        error: &'a str,
    },
    WebSessionDeletedSuccessfully {
        id: &'a str,
    },
    WebSessionRenamed {
        id: &'a str,
        name: &'a str,
    },
    WebFailedRenameSession {
        error: &'a str,
    },
    WebNoModelSelected,
    WebProviderNotFound7 {
        selection: &'a str,
    },
    WebFailedCreateIsolatedWorkspaceDir {
        error: &'a str,
    },
    WebFailedCreateSession2 {
        error: &'a str,
    },
    WebFailedSaveSession2 {
        error: &'a str,
    },
    WebSessionNotResolved {
        session_id_str: &'a str,
        error: &'a str,
    },
    WebSessionNotFoundProjectBucket {
        session_id_str: &'a str,
        project_bucket: &'a str,
    },
    WebSessionResolvedBucketNotLoaded {
        id: &'a str,
        project_hash: &'a str,
    },
    WebWarningFailedSaveNativeSessionAfter {
        error: &'a str,
    },
    WebChatSessionStopped {
        session_id: &'a str,
    },
    WebChatSessionNotRunning {
        session_id: &'a str,
    },
    WebNoPortsAttempted,
    WebNoFreePortAfterMostAttempts {
        max_tries: &'a str,
        host: &'a str,
        start_port: &'a str,
    },
    WebFailedBindSystemAssignedPort {
        error: &'a str,
    },
    WebWebuiServerError {
        error: &'a str,
    },
    WebAppServerError {
        error: &'a str,
    },
    WebRefusingBrowseFolderPickerWorksYour {
        what: &'a str,
    },
    WebCannotResolveSessionWorkingDirectory {
        error: &'a str,
    },
    WebCannotOpenFile {
        error: &'a str,
    },
    WebFileResolutionTaskFailed {
        error: &'a str,
    },
    WebRefusingCreateFolderUnder {
        what: &'a str,
    },
    WebCannotCreateParentFolderNotExist {
        dir: &'a str,
    },
    WebFatalFailedBind {
        addr: &'a str,
        error: &'a str,
    },
    WebSshAutomaticKeyLoadingFailedUse,
    WebWarningBindingNonLoopbackAddressDaemon {
        host: &'a str,
    },
    WebGetHealthHealthCheck,
    WebGetProjectGetCurrentWorkingDirectory,
    WebPostCdChangeWorkingDirectoryLike,
    WebGetProjectsListHistoricalProjects,
    WebGetProjectsHashSessionsListSessions,
    WebGetProjectsHashSessionsIdGet,
    WebPostProjectsHashSessionsIdRepair,
    WebGetSessionsListAllSessionsCross,
    WebGetSessionsSearchQKeywordSearch,
    WebGetModelsListAvailableModels,
    WebPostChatStreamChatResponseSse,
    WebGetConfigGetSanitizedConfig,
    WebPostConfigReloadReloadConfigDisk,
    WebGetProvidersListProviders,
    WebPostProvidersCreateReplaceProvider,
    WebPatchProvidersNamePartiallyUpdateProvider,
    WebDeleteProvidersNameDeleteProvider,
    WebPostProvidersNameDefaultSetDefault,
    WebPatchProvidersNameThinkingUpdateThinking,
    WebGetSkillsListUserInvocableSkills,
    WebGetAuthStatusAuthStatus,
    WebPostAuthLoginStartStartOauth,
    WebPostAuthLoginLoginIdPoll,
    WebDeleteAuthLoginLoginIdCancel,
    WebPostCodingplanSetupRunCodingplanSetup,
    WebGetCodingplanUsageSummaryCodingplanQuota,
    WebGetCodingplanUsageDailyCodingplanDaily,
    WebChangeDirectoryBody,
    WebPathPathProjectPathGoBack,
    WebChatRequestBody,
    WebMessageYourQuestionProviderOptional,
    WebFailedPublishPrivateDaemonTokenIde {
        path: &'a str,
    },
    WebDiscoveryRootNotDirectory {
        root: &'a str,
    },
    WebMissingSkillhubData,
    WebInvalidSkillhubCatalog,
    WebInvalidName,
    WebPluginHome,
    WebIndexHtmlAtomcodeWebuiDistBuild {
        dir: &'a str,
    },

    // ── errors and notices of MCP, plugins, hooks, skills and saved sessions ──
    CapHooksInspectionFailed {
        error: &'a str,
    },
    CapHookConfigurationChangedSelectionFoundReopen,
    CapUnknownHooksAction,
    CapDisabledUnknownEventUnauthorizedProjectHooks,
    CapPluginHookNeedsBashInstallGit,
    CapPluginInterpreterFoundAbsolutePathDirectory,
    CapPluginContentCannotVerified {
        error: &'a str,
    },
    CapPluginContentChangedSinceAuthorizationReload,
    CapPluginHooksRequireScriptEntryPoint,
    CapUnclosedQuotePluginHook,
    CapEmptyPluginHookCommand,
    CapPluginHookArgumentsCannotContainNul,
    CapPluginHookInterpreterRequiresScript,
    CapPluginHookScriptRelativePluginDirectory,
    CapPluginHookScriptEscapesPluginDirectory,
    CapPluginHookEntryPointsResideGit,
    CapPluginBatchHooksRequireSupportedScript,
    CapPluginVerificationFailed {
        error: &'a str,
    },
    CapPluginVerificationTimedOutHookExecuted,
    CapPluginHookRejected {
        reason: &'a str,
    },
    CapRequireApprovalHookRequiresEnabledCatch {
        path: &'a str,
        status: &'a str,
    },
    CapFailedRead {
        hosted_user_config: &'a str,
    },
    CapMcpServerNameNotEmpty,
    CapMcpServerNotDefined {
        server_key: &'a str,
        hosted_user_config: &'a str,
    },
    CapDriverSuppliedMcpServerConfigFile,
    CapFailedWriteMcpConfig {
        path: &'a str,
    },
    CapMcpConfigRootJsonObject,
    CapMcpServerNotDefined2 {
        server_key: &'a str,
        origin: &'a str,
    },
    CapMcpServerEntryNotObject {
        server_key: &'a str,
    },
    CapFailedSerializeMcpConfig,
    CapFailedReadMcpConfig {
        path: &'a str,
    },
    CapContainsCommentsRewritingDeleteThemEdit {
        origin: &'a str,
    },
    CapFailedParseMcpConfigJson {
        origin: &'a str,
    },
    CapFailedParseMcpConfig {
        origin: &'a str,
    },
    CapMcpServerEitherCommandStdioUrl {
        name: &'a str,
    },
    CapMcpServerUnsupportedAuthType {
        name: &'a str,
        value: &'a str,
    },
    CapServerNameHttpsUrlRequired,
    CapJsonObject {
        key: &'a str,
    },
    CapMcpServerAlreadyExistsConfigurationPreserved {
        name: &'a str,
    },
    CapCommandNotEmpty,
    CapExpectedHttpSMcpUrl,
    CapExpectedHttpSMcpUrlWithout,
    CapRefusingReplaceSymlinkedMcpConfig,
    CapFailedConfigureHttpMcpServer {
        path: &'a str,
    },
    CapUrlNotEmpty,
    CapProviderNotEmpty,
    CapNotObject {
        key: &'a str,
    },
    CapMcpServerNotDefined3 {
        server: &'a str,
        origin: &'a str,
    },
    CapServerEntryNotObject {
        server: &'a str,
    },
    CapAutoapproveNotArray,
    CapFailedBuildMcpOauthHttpClient,
    CapFailedRead2 {
        hosted_tokens: &'a str,
    },
    CapFailedRead3 {
        path: &'a str,
    },
    CapInvalid {
        path: &'a str,
    },
    CapFailedOpenLock {
        path: &'a str,
    },
    CapFailedLock {
        path: &'a str,
    },
    CapFailedWrite {
        path: &'a str,
    },
    CapFailedSerializeMcpAuth,
    CapMcpServerOauthTokenExpiredRefresh {
        server_name: &'a str,
    },
    CapMcpServerOauthTokenExpiredSaved {
        server_name: &'a str,
    },
    CapMcpServerOauthTokenExpiredSaved2 {
        server_name: &'a str,
    },
    CapFailedRefreshMcpOauthToken,
    CapMcpOauthRefreshFailedHttp {
        status: &'a str,
    },
    CapFailedParseMcpOauthRefreshResponse,
    CapMcpServerHttpUseOauthAuth {
        name: &'a str,
    },
    CapMcpServerUsesStdioOauthLogin {
        name: &'a str,
    },
    CapInvalidOauthAuthorizationEndpoint,
    CapOauthStateMismatch,
    CapFailedExchangeMcpOauthCode,
    CapMcpOauthTokenExchangeFailedHttp {
        status: &'a str,
    },
    CapFailedParseMcpOauthTokenResponse,
    CapGithubOauthClientIdRequired,
    CapGithubMcpOauthBringYourOwn {
        server_name: &'a str,
    },
    CapGithubMcpOauthClientSecretEnvironment {
        client_secret_env: &'a str,
    },
    CapFailedExchangeGithubOauthCode,
    CapGithubOauthTokenExchangeFailedHttp {
        status: &'a str,
    },
    CapFailedParseGithubOauthTokenResponse,
    CapMcpOauthRequestFailed {
        what: &'a str,
        url: &'a str,
    },
    CapReachNetworkLooksUnreachableHereHost {
        host: &'a str,
    },
    CapMcpOauthNoUrlCandidateTry {
        what: &'a str,
    },
    CapMcpOauthResourceMetadataAuthorizationServers,
    CapAddClientId {
        register: &'a str,
        name: &'a str,
        user_dir: &'a str,
        entry: &'a str,
    },
    CapAddClientIdMcpJsonProject {
        register: &'a str,
        name: &'a str,
        entry: &'a str,
    },
    CapSuppliedClientStartedSessionReadFile {
        name: &'a str,
    },
    CapMcpOauthNeedsPreRegisteredClient {
        name: &'a str,
        user_dir: &'a str,
    },
    CapFailedDynamicallyRegisterMcpOauthClient,
    CapMcpOauthDynamicClientRegistrationFailed {
        name: &'a str,
        status: &'a str,
        user_dir: &'a str,
        body: &'a str,
    },
    CapMcpOauthDynamicClientRegistrationFailed2 {
        status: &'a str,
        body: &'a str,
    },
    CapFailedParseMcpOauthDynamicClient,
    CapFailedBindLocalOauthCallbackListener,
    CapFailedAcceptOauthCallback,
    CapFailedPollOauthCallbackListener,
    CapFailedReadOauthCallback,
    CapMcpOauthLoginCancelledBeforeBrowser,
    CapMcpOauthLoginTimedOutAfter {
        seconds: &'a str,
    },
    CapInvalidOauthCallbackRequest,
    CapInvalidOauthCallbackUrl,
    CapOauthCallbackNotIncludeCode,
    CapOauthCallbackNotIncludeState,
    CapAndroidOpenAuthorizationUrlShownAbove,
    CapNotOpenBrowserShellexecutewReturned {
        result: &'a str,
    },
    CapMcpFailedLoadConfig {
        error: &'a str,
    },
    CapMcpWithheldUntrustedProjectServer {
        name: &'a str,
    },
    CapMcpFailedConnectServer {
        error: &'a str,
    },
    CapMcpRegistryShutDown,
    CapMcpServerInitializeTimedOut {
        name: &'a str,
    },
    CapChangedToolListNotRead {
        error: &'a str,
    },
    CapToolsListFailed {
        error: &'a str,
    },
    CapMcpFailedListTools {
        server_name: &'a str,
        error: &'a str,
    },
    CapMcpServerRequiresOauthRunAtomcode {
        server_name: &'a str,
    },
    CapNotRefreshLoginMcpServer {
        server: &'a str,
        error: &'a str,
    },
    CapMcpServerOauthTokenExpiredRun {
        server: &'a str,
        error: &'a str,
    },
    CapFailedSpawnMcpServer {
        command: &'a str,
    },
    CapMcpServerExitedWhileStarting {
        status: &'a str,
    },
    CapAutoInstalledPluginMarketplaceCommit {
        mp_name: &'a str,
        git_commit: &'a str,
    },
    CapMarketplaceInstalledYetRunPluginMarketplace {
        url: &'a str,
        error: &'a str,
    },
    CapInstalledPluginMarketplace {
        plugin: &'a str,
        marketplace: &'a str,
        mp_name: &'a str,
    },
    CapAutoInstallPluginFailed {
        plugin: &'a str,
        mp_name: &'a str,
        error: &'a str,
    },
    CapNotEnumerateMarketplacesAutoUpdate {
        error: &'a str,
    },
    CapUpdatedMarketplace {
        name: &'a str,
        git_commit: &'a str,
        git_commit2: &'a str,
    },
    CapAutoUpdateMarketplaceFailed {
        name: &'a str,
        error: &'a str,
    },
    CapAutoUpdateMarketplaceFailed2 {
        name: &'a str,
        reason: &'a str,
    },
    CapAutoUpdateSkippedMarketplacesSeeLog {
        failures: &'a str,
        names: &'a str,
        first_reason: &'a str,
    },
    CapUsePluginRelativeScriptPythonPython {
        event: &'a str,
        command: &'a str,
        error: &'a str,
    },
    CapPluginPathsUtf,
    CapPluginDirectoryCannotRead,
    CapPluginHomeNotConfigured,
    CapSerializeTrustMap,
    CapWriteTrustStore,
    CapNoPluginHome,
    CapPluginInstallDirAlreadyExistsRegistered {
        target_abs: &'a str,
    },
    CapFailedRemoveStaleInstallDir {
        target_abs: &'a str,
    },
    CapClone {
        url: &'a str,
    },
    CapGitSubdirClone {
        url: &'a str,
        path: &'a str,
    },
    CapCopy {
        src: &'a str,
    },
    CapGitSubdirSourceEmptyPath,
    CapGitSubdirClone2,
    CapSpawnGitSparseCheckout,
    CapGitSparseCheckoutFailed {
        stderr: &'a str,
    },
    CapSpawnGitCheckoutGitSubdir,
    CapGitCheckoutFailed {
        stderr: &'a str,
    },
    CapGitSubdirPathNotFoundRepo {
        sub: &'a str,
        clone_url: &'a str,
    },
    CapGithubRepoOwnerNameFormGot {
        repo: &'a str,
    },
    CapGithubRepoContainsDisallowedCharacters {
        repo: &'a str,
    },
    CapGithubRepoSegmentNotStart {
        repo: &'a str,
    },
    CapNoHomeDirExpand,
    CapLocalPluginSourceNotExist {
        expanded: &'a str,
    },
    CapInvalidPluginCopyDestination,
    CapSymbolicLinksNotSupportedPluginCopies {
        src: &'a str,
    },
    CapPluginCopySourceNotDirectory {
        src: &'a str,
    },
    CapPluginCopySourceDestinationOverlap {
        src: &'a str,
        dst: &'a str,
    },
    CapPluginCopyDestinationAlreadyExists {
        dst: &'a str,
    },
    CapPluginCopyDestinationNoParent,
    CapSymbolicLinksNotSupportedPluginCopies2 {
        from: &'a str,
    },
    CapUnsupportedFileTypePluginCopy {
        from: &'a str,
    },
    CapActivatePluginCopy {
        dst: &'a str,
    },
    CapSpawnGitCheckout,
    CapGitCheckoutFailed2 {
        rev: &'a str,
        stderr: &'a str,
    },
    CapPluginSourcePathContainsDisallowedComponents {
        source: &'a str,
    },
    CapMarketplaceNotRegistered {
        marketplace: &'a str,
    },
    CapPluginNotFoundMarketplace {
        plugin: &'a str,
        marketplace: &'a str,
    },
    CapMarketplaceCloneMissingRunPluginUpdate {
        marketplace: &'a str,
    },
    CapPluginMissingManifest {
        plugin: &'a str,
    },
    CapPluginNameSanitizedEmptyString {
        plugin: &'a str,
    },
    CapPluginUsesUnsupportedSourceTypeInstalled {
        plugin: &'a str,
        raw: &'a str,
    },
    CapCannotDetermineCurrentWorkingDirectory,
    CapNoProjectPluginsRootScope {
        scope: &'a str,
    },
    CapPluginSourceDirectoryNotExist {
        source_abs: &'a str,
    },
    CapNoProjectStateFileScope {
        scope: &'a str,
    },
    CapPluginAlreadyInstalledProject {
        dest_abs: &'a str,
    },
    CapFailedRemoveStaleProjectInstallDir {
        dest_abs: &'a str,
    },
    CapCopyPluginProjectDir {
        dest_abs: &'a str,
    },
    CapPluginAlreadyInstalledProjectScope {
        id: &'a str,
        scope: &'a str,
    },
    CapInvalidPluginMarketplaceKey,
    CapNoPluginState,
    CapPluginNotInstalled,
    CapUnknownMarketplace,
    CapPluginMissingMarketplace,
    CapInstallationChangedDuringRefresh,
    CapPluginFilesMissingMarketplace,
    CapMissingPluginParent,
    CapPluginFilesMissingDownload,
    CapNotRestorePreviousPlugin {
        saved: &'a str,
        error: &'a str,
    },
    CapUnsupportedPluginSource,
    CapReCloneMarketplace {
        marketplace: &'a str,
    },
    CapPluginNotInstalled2 {
        id: &'a str,
    },
    CapPluginNotInstalledProjectScope {
        id: &'a str,
        scope: &'a str,
    },
    CapRead {
        path: &'a str,
    },
    CapParse {
        path: &'a str,
    },
    CapSpawnGit,
    CapVersionExitedError {
        name: &'a str,
    },
    CapMarketplaceNameSanitizedEmptyString {
        raw_mp_name: &'a str,
    },
    CapMarketplaceAlreadyExistsRemoveFirst {
        mp_name: &'a str,
    },
    CapDirectoryAlreadyExistsRegisteredRemoveManually {
        target: &'a str,
    },
    CapRename {
        tmp_dir: &'a str,
        target: &'a str,
        error: &'a str,
    },
    CapSpawnGitClone,
    CapGitCloneFailed {
        stderr: &'a str,
    },
    CapMarketplaceFoundOnPlatform {
        given: &'a str,
        url: &'a str,
    },
    CapMarketplaceNotOnGithub {
        given: &'a str,
        host: &'a str,
    },
    CapMarketplaceLookedUpOnGithub {
        error: &'a str,
        given: &'a str,
        host: &'a str,
    },
    CapSpawnGitPull,
    CapGitPullFailed {
        stderr: &'a str,
    },
    CapSpawnGitRevParse,
    CapGitRevParseFailed {
        stderr: &'a str,
    },
    CapSpawnGitLsRemote,
    CapGitLsRemoteFailed {
        stderr: &'a str,
    },
    CapGitLsRemoteReturnedHeadSha,
    CapMarketplaceNotFound {
        name: &'a str,
    },
    CapMarketplaceInstalledPluginsUninstallThemFirst {
        name: &'a str,
    },
    CapReCloneMarketplace2 {
        name: &'a str,
    },
    CapMalformedGitUrl {
        url: &'a str,
    },
    CapUnsupportedMalformedGitUrl {
        url: &'a str,
    },
    CapGitUrlMissingHost {
        url: &'a str,
    },
    CapGitUrlMissingRepositoryPath {
        url: &'a str,
    },
    CapUnsupportedGitUrlScheme {
        scheme: &'a str,
    },
    CapCannotInferNameUrl {
        url: &'a str,
    },
    CapCannotAuthorize {
        what: &'a str,
    },
    CapModelUsageNotPersistedCostIncomplete {
        error: &'a str,
    },
    CapUnsupportedVersionExpected {
        version: &'a str,
        inflight_snapshot_version: &'a str,
    },
    CapPromptSessionAnsweringWhenStoppedRead {
        id: &'a str,
        error: &'a str,
    },
    CapStaleUnsafeCheckpointSessionReplayedCommitted {
        id: &'a str,
    },
    CapPendingReplaySessionReadRetractionAny {
        id: &'a str,
        error: &'a str,
    },
    CapPreviousRunSessionStoppedMidTurn {
        id: &'a str,
        turn: &'a str,
    },
    CapPromptSessionAcceptedBeforeTurnAnswered {
        id: &'a str,
        error: &'a str,
    },
    CapFileIdNotMatchStoredId {
        id: &'a str,
        other: &'a str,
    },
    CapLeaseIdMatchImportedMetaId {
        id: &'a str,
        other: &'a str,
    },
    CapHeaderBelongsDifferentSession {
        path: &'a str,
    },
    CapNativeSessionSidecarsNoMetadata {
        key: &'a str,
    },
    CapFileIdNotMatchStoredId2 {
        expected_id: &'a str,
        id: &'a str,
    },
    CapTimestampSecondsNotFitEpochMilliseconds {
        seconds: &'a str,
    },
    CapMutationChangedSessionId {
        expected: &'a str,
        id: &'a str,
    },
    CapBelongsUidUidRunsTakeBack {
        at: &'a str,
        owner: &'a str,
        me: &'a str,
        group: &'a str,
    },
    CapBelongsUidNotUidRuns {
        at: &'a str,
        owner: &'a str,
        me: &'a str,
    },
    CapNotWritableModeFixChmod {
        at: &'a str,
        mode: &'a str,
        bits: &'a str,
    },
    CapWorkspaceBaselineTurnMissing {
        turn_id: &'a str,
    },
    CapCodeRewindTurnUnavailableWorkspaceSnapshot {
        turn_id: &'a str,
    },
    CapRewindPointNoLongerAvailable {
        turn_id: &'a str,
    },
    CapNotClearRecoveryJournal {
        clear: &'a str,
    },
    CapRewindReceiptBelongsSessionNot {
        session_id: &'a str,
        session_id2: &'a str,
    },
    CapPendingRewindTransactionUnreadable {
        error: &'a str,
    },
    CapPendingRewindRecoveryFailed {
        error: &'a str,
    },
    CapTurnSavedLastSavedStateIntact {
        error: &'a str,
    },
    CapCompactionSavedLastSavedStateIntact {
        error: &'a str,
    },
    CapTurnSPromptCheckpointedCrashNow {
        error: &'a str,
    },
    CapTurnSCheckpointUpdatedResumeAfter {
        error: &'a str,
    },
    CapTurnSRewindPointSavedRewind {
        error: &'a str,
    },
    CapUnsupportedVersionMaximum {
        version: &'a str,
        ledger_version: &'a str,
    },
    CapMoreRewindPoints,
    CapInvalidRewindFileTotals,
    CapRewindPointOneWorkspaceTree,
    CapRewindTurnIdsNotStrictlyIncreasing,
    CapUnsupportedVersionMaximum2 {
        version: &'a str,
        transaction_version: &'a str,
    },
    CapRetainedRewindPointsPrefixPreviousPoints,
    CapRestoredFilesRequireRecoveryTree,
    CapLegacyRewindStoreUnavailable {
        git_dir: &'a str,
    },
    CapLegacyRewindStoreMarkerUnsafe {
        marker: &'a str,
    },
    CapUnsupportedLegacyRewindStoreVersion {
        version: &'a str,
    },
    CapLegacyRewindOperationLockUnsafe {
        process_lock_path: &'a str,
    },
    CapWorkspaceSnapshotObjectsMissingTurn {
        turn_id: &'a str,
    },
    CapSnapshotContainsMissingUnreadableObjectsWorkspace {
        tree: &'a str,
    },
    CapLegacyMemberOccupies {
        session: &'a str,
    },
    CapStoredIdentityNotMatch {
        session: &'a str,
    },
    CapCreatingHeaderMeta {
        id: &'a str,
        other: &'a str,
        id3: &'a str,
    },
    CapAlreadyExists {
        existing: &'a str,
    },
    CapUnreadableLastRecord {
        path: &'a str,
    },
    CapInvalidPreviewRecord {
        path: &'a str,
        index: &'a str,
    },
    CapSeq {
        path: &'a str,
        index: &'a str,
        seq: &'a str,
        message: &'a str,
    },
    CapCannotCutByteLogBackBytes {
        path: &'a str,
        size: &'a str,
        mark: &'a str,
    },
    CapMissingHeader {
        id: &'a str,
    },
    CapNoHeader {
        path: &'a str,
    },
    CapEventLineExceedsSizeLimit {
        path: &'a str,
    },
    CapCannotReadConfiguredSkillDirectory {
        error: &'a str,
    },
    CapSymlinkTargetMissing {
        reason: &'a str,
    },
    CapNotRegularFile {
        reason: &'a str,
    },
    CapUnknownToolAllowedToolsMcpPlugin {
        name: &'a str,
    },
    CapReferencedFileNotExist {
        relative: &'a str,
    },
    CapOverridden {
        source: &'a str,
    },
    CapSkillScanDepthLimitExceededMaximum {
        max_depth: &'a str,
    },
    CapCannotReadSkillDirectory {
        error: &'a str,
    },
    CapCannotResolveSkillDirectory {
        error: &'a str,
    },
    CapCannotReadDirectoryEntry {
        error: &'a str,
    },
    CapUnclosedAllowedToolsList,
    CapUnbalancedAllowedToolsPattern,
    CapEmptyAllowedToolsListEntry,
    CapUnclosedAllowedToolsPatternQuote,
    CapAllowedToolsListEntriesEachName,
    CapInvalidAllowedToolsPattern,
    CapInvalidArgsValueExpectedRequiredOptional {
        value: &'a str,
    },
    CapSkillNameCharacters,
    CapSkillNameInvalidCharacters,
    CapSkillNameBadSlashHyphenPosition,
    CapSomeFilesRestoredBackupRemainsRestore {
        backup_dir: &'a str,
    },
    RunFollowUpPromptContainUtfBytes,
    RunNewSessionFollowUpModePlan,
    RunExplicitFollowUpContextExceedsUtf,
    RunFollowUpCwdValidUnicodeRefusing,
    RunFollowUpCwdExistingAbsoluteDirectory,
    RunFollowUpRequiresConfiguredModelSelection,
    RunHostSupportNewSessionFollowUps,
    RunInvalidFollowUpAdmissionResponse,
    RunHostNotSupportFollowUpHistory,
    CliSwitchRejectedUnexpectedReasonTryAgain,
    CliUndoHistoryExtendFarRequestedAvailable {
        requested: &'a str,
        available: &'a str,
    },
    CliModelProviderUnavailableCheckProviderSetup,
    CliConfiguredModelProviderNotSupportedBuild,
    CliModelProviderNeedsAuthenticationSignSet,
    CliModelProviderConfiguredConfigureOneTry,
    CliSessionSwitchCancelledBeforeFinished,
    CliSessionAlreadyOpenAnotherAtomcodeWindow {
        id: &'a str,
    },
    CliSessionFoundOneSessionsInvolvedSwitch,
    CliSessionSProjectDirectoryUnavailableBelongs,
    CliNewRuntimeNoSession,
    CliOriginScopeDenyAllOrigins,
    CliOriginScopeNotEnforcedStockBackend,
    CliOriginScopeDenyAllOriginsConfigured,
    CliDenyAllOrigins,
    CliBrowserUseDisabledConfigurationReloadBrowser,
    CliEnabledConfigurationLiveConnectionNotQueried,
    CliDisabledConfiguration,
    CliNotConfigured,
    CliCannotReadAnswer {
        error: &'a str,
    },
    CliAccountIdAlreadyExistsNotOverwritten {
        name: &'a str,
    },
    CliEndpointSpeaksProtocolWeSupportImported {
        id: &'a str,
        protocol: &'a str,
    },
    CliNoEndpointFoundImport {
        id: &'a str,
    },
    CliConfirmAccountBeforeWriting,
    CliLoadLspConfiguration,
    CliRequiresTrust,
    CliUnavailable {
        reason: &'a str,
    },
    CliUsePluginInspectInstallationScopes,
    CliDigestAppliesDshPackagesDshNpm,
    CliUsePluginSelectInstallationScopeRemove,
    CliUninstalled2 {
        plugin: &'a str,
        marketplace: &'a str,
    },
    CliApproveBuildRequiresDshInstallation,
    CliTerminatedSignal,
    CliExitCodeHookRequestedBlockCc,
    CliExitCode2,
    CliTestingHook {
        event: &'a str,
    },
    CliAddedGithubOauthMcpServer {
        name: &'a str,
        path: &'a str,
    },
    CliAddedMcpServerHttpHeaderS {
        name: &'a str,
        path: &'a str,
        headers: &'a str,
    },
    CliAddedMcpServerStdioArgS {
        name: &'a str,
        path: &'a str,
        target: &'a str,
        args: &'a str,
    },
    CliSetup {
        error: &'a str,
    },
    CliImport {
        error: &'a str,
    },
    CliRunFailedSeeExecutionSessionDetails,
    CliRuntimeStoppedBeforeTurnTerminal,
    CliWarning {
        notice: &'a str,
    },
    CliDefaultModel,
    CliConfiguredModels,
    CliUtcScheduleZone {
        at: &'a str,
        time_zone: &'a str,
    },
    CliRegistration {
        error: &'a str,
    },
    CliSessionUsageRecordsPromptCompletionCached {
        reason: &'a str,
        records: &'a str,
        prompt: &'a str,
        completion: &'a str,
        cached: &'a str,
        completion2: &'a str,
    },
    CliWorkingDirectoryUnavailable2,
    CliRequiresNewerAtomcode,
    CliSavedSessions,
    CliQuotaWindowsReported,
    CliUnknownCommand {
        name: &'a str,
    },
    CliMissingInstalledPackageDigest,
    CliCancellingSetup,
    CliSetupAlreadyFinished,
    CliFailedStopSessionSharing {
        error: &'a str,
    },
    CliNoParentDir,
    CliWritePath {
        error: &'a str,
    },
    CliOpenEnvironmentKey {
        error: &'a str,
    },
    CliSudoNotSupportedPlatform,
    CliSudoRmFailed,
    CliNotKillPid {
        pid: &'a str,
    },
    CliNoticeMarker,
    CliSelfUpdateRenameSlot,
    CliSelfUpdateProbeLeftover,
    CliSelfUpdatePartialDownload,
    CliSelfUpdateBackup,
    CliVisionModelAcceptImagesVisionPreprocessor,
    CliVisionModelAcceptImagesConfigurationRead,
    ScheduleExecutionEndedBeforeTerminalResultRecorded,
    SchedulePreviousWorkerExitedWithoutTerminalRecord,
    ScheduleAndroidSystemSchedulerAppRegisterThere,
    ScheduleFailed {
        prog: &'a str,
        stderr: &'a str,
    },
    ScheduleLaunchAdmittedInspectTaskHistoryBefore,
    ScheduleOsSchedulerUnavailable,
    ScheduleHostLocal {
        offset: &'a str,
    },
    UpdaterSettingsCatalogueNoAutoUpdate,
    UpdaterWaitingSpawnedBinaryExit,
    UpdaterFailedFetchLatestJson,
    UpdaterFileHeldGuardedSecuritySoftwareAntivirus,
    AuthTermuxDnsConfigurationNoValidNameservers,
    AuthTermuxDnsConfigurationExceedsKib,
    AuthTermuxDnsConfigurationUnreadableCheckPrefix,
    AuthInvalidTermuxDnsSearchDomain,
    AuthTermuxDnsNameservers,
    AuthInvalidTermuxDnsConfiguration,
    AuthConfirmSshAgentSystemSOpenssh,
    AuthSshRegistrationCommitFailedAutomaticLoading,
    AuthSshRegistrationCommitFailedSavedPassphrase,
    AuthUseCompleteGrapeHttpsUrl,
    AuthProxyAuthenticationRequiredCheckProxy,
    AuthFailedSendRefreshTokenRequestBroker,
    AuthFailedCallAuthLogin,
    AuthFailedCallAuthToken,
    AuthOauthLoginCheckFailedHttp {
        status: &'a str,
    },
    AuthFailedCallAuthCheck,
    ConfigProxyAddressLookLikeHttpHost,
    ConfigModelProxyAddressSetNetworkModel,
    ConfigDefaultProxyPinnedVars {
        count: &'a str,
    },
    ConfigDefaultProxyNoPinnedEnvCaptured,
    ConfigNotRegularFile,
    ConfigVisionPreprocessingModelSupportImageInput,
    ConfigWindowsNotApplyOwnerCredentialAcl,
    ConfigInvalidWindowsFilePath,
    PlanAuthenticationFailedRunAtomcodeLoginAgain {
        status: &'a str,
    },
    PlanConfigurationUnchanged,
    PlanCodingplanAccountChangedDuringRefresh,
    PlanAlreadyLogged3,
    PlanListModelsV32,
    PlanFailedFetchModelList,
    PlanLogged,
    TuiBrowserReload,
    TuiGoalActive2,
    TuiGoalPaused,
    TuiGoalRecovering,
    TuiGoalContinuing2,
    TuiGoalEvaluating,
    TuiGoalPausedGoalReport2,
    TuiAbout {
        member: &'a str,
    },
    TuiCompactionSummary,
    TuiBytesWentStderrKept {
        n: &'a str,
        path: &'a str,
    },
    TuiConsoleDrawEscapeSequencesUseAnsi,
    TuiWindowsInteractiveModeRequiresConsoleInput,
    RunMcpNotEnabled,
    RunNoModelSignedDelegatedWork,
    RunTodoEagerAlwaysUnsupportedProviderType,
    RunExternalSnapshotSessionMatchCanonicalNative {
        id: &'a str,
    },
    RunSkillsExtraDirsEntriesNonemptyPaths,
    RunSkillsExpandExtraDirsUserHome,
    RunSubagentRequestedBypassWithoutAllowanceContext {
        name: &'a str,
    },
    RunSubagentUnknownPermissionUsingRead {
        name: &'a str,
        p: &'a str,
    },
    RunSubagentSkipping {
        name: &'a str,
        reason: &'a str,
    },
    RunSubagentSkippingTimeoutSecsPositive {
        name: &'a str,
    },
    RunSubagentSkippingExternalAgentUnknownKind {
        name: &'a str,
        kind: &'a str,
    },
    RunToolRequiresApprovalUnderOrdinarySafety,
    RunProjectChangedApprovalStale,
    RunWorkingDirectoryUnavailableApprovalRequired,
    RunInvalidRetryMaxAttemptsExpectedLeast,
    RunManagedSignedAccountsSupportCustomHttp,
    RunGatewayAuthenticationUnavailableBuild {
        base_url: &'a str,
    },
    RunEvidenceWriteFailed {
        error: &'a str,
    },
    RunTurnEndedBeforeQualityVerificationCompleted {
        stop: &'a str,
    },
    RunQualityCurrentlySupportsForegroundOrdinaryTasks,
    RunAllConfiguredChecksPassedRecordedWorkspace,
    RunFilesChangedWhileChecksRunningVerification,
    RunConfiguredCheckFailedDeniedExecutionReceipt,
    RunContinuingUpdatedUserInputChecksRun,
    RunNewUserInputSupersededVerificationAttempt,
    RunCompletedToolResult,
    RunChecksCompletedTask,
    RunQualityEvidenceStorageOutsideGitWorktree,
    RunNewTaskStartedNotVerified,
    RunStopDelegatedAgentsBeforeStartingOrdinary,
    RunUserSExecutionLimitsProhibitVerification,
    RunWorkspaceChangesSinceTaskStartedChecks,
    RunQualityRunMissing,
    RunQualityRequiresUtfGitPaths,
    RunQualityRequiresUtfGitConfigKeys,
    RunQualityGitSnapshotTimedOut,
    RunEvidenceNotSaved,
    RunQualityConfiguredGates {
        state: &'a str,
        gates: &'a str,
        detail: &'a str,
    },
    RunWorkspaceConfiguredGatesChangedWorkspaceRead,
    RunQualityDisabledExistingEvidenceRetainedDisabling,
    RunQualityEnabledOrdinaryTasksConfiguredChecks,
    RunHumanWaiverPreviousResult {
        reason: &'a str,
        reason2: &'a str,
    },
    RunPreviousProcessEndedWithoutCompletedVerification,
    RunAnswerDeclined,
    RunCodingRuntimeUnavailable,
    RunEndedActiveAgentNotStopSafely,
    RunEndedSessionPersistenceBecameUncertain,
    RunRuntimeStoppedBeforeCanonicalSnapshotAvailable,
    RunNativeSessionHealthProbePanicked,
    RunCanonicalSnapshotChangedBeforeUndoRollback,
    RunNativeUndoRollbackLostSessionBinding,
    RunCanonicalSnapshotChangedBeforeUndoCommit,
    RunRuntimeUnavailable,
    RunRuntimeReplaced,
    RunRuntimeClosed,
    RunEvaluatorTaskFailed,
    RunNotBuildEvaluatorProvider,
    RunForkSourceNoLongerCurrentSession,
    RunForkRequiresPersistedSession,
    RunChangeProductDataDirectoriesWhileKeeping,
    RunMcpUnavailableRuntime,
    RunStopDelegatedAgentsBeforePausingResuming,
    RunResumedPromptHandedAgentReplayedWhen,
    RunResumedPromptReplayedBecauseConversationMoved,
    RunRuntimeExited,
    RunEndedKernelEventStreamClosed,
    RunKernelEventStreamClosedBeforeSnapshot,
    RunContinuingAfterAutonomousWakeup,
    RunFollowUpRequiresPersistentSourceSession,
    RunLoopQuotaRecoveryScheduledAccountBinding,
    RunQuotaAccountUnavailableAutomaticRecoveryPaused,
    RunProviderRecoveryBudgetExhaustedGoalRetained,
    RunQuotaResetExceedsRecoveryBudgetGoal,
    RunWaitingQuotaRecoveryAllowanceCheckedBefore,
    RunRoundLimit,
    RunKernelSnapshotCommandDeliveryFailed,
    RunEndedKernelSnapshotCommandDeliveryFailed,
    RunEndedCompactionPersistenceBecameUncertain,
    RunClearedUser,
    RunSupersededLoop,
    RunClearPendingFollowUpBeforeStarting,
    RunQualityCurrentlySupportsOrdinaryTasksDisable,
    RunGoalChanged,
    RunSupersededGoal,
    RunRuntimeReconfigured,
    RunSessionResumePreflightTimedOutAfter,
    RunInstructionsFilesDiskChangedSkillReload,
    RunProviderDeactivated,
    RunProviderReconfigurationTimedOutWhileStopping,
    RunMcpPausedSessionResumeMcpFirst,
    RunChangeQualityPolicyWhileIdleGoal,
    RunPauseFailedCancelDeliveryFailed,
    RunPausedUserContinueConversationResume,
    RunActiveGoalChanged,
    RunCancelledUser,
    RunTurnNoLongerCurrent,
    RunRewindFinalizationLostSessionCheckpoint,
    RunRewindRequiresPersistentSession,
    RunPatchImportTimedOutWorkspaceFiles,
    RunPatchBelongsDifferentSession,
    RunFollowUpRequiresAvailableOrdinaryTask,
    RunUsageFollowupSetPromptNewJson,
    RunNewSessionFollowUpRequiresPersistent,
    RunFollowUpBelongsDifferentSession,
    RunCheckingRefreshedQuotaBeforeContinuing,
    RunStoppedBeforePictureRead,
    RunQuotaWaitSupersededUserInput,
    RunStopPausedGoalBeforeUsingQuality,
    RunReadingSourceTimedOutFailed,
    RunCommandNotAcceptImages,
    RunCatalogUnavailable,
    RunLoopStoppedContinuationDispatchFailed,
    RunContinuationDispatchFailed,
    RunAutomaticGoalRecoveryProgress,
    RunQuotaStillUnavailableUnknownRecoveryBudget,
    RunQuotaAccountChangedSignedOutAutomatic,
    RunRecoveryTimeBudgetExhaustedGoalRetained,
    RunAutomaticRecoveryBlockedResolveRuntimePending,
    RunLoopQuotaAccountChangedSignedOut,
    RunLoopQuotaUnavailableUnknownRecoveryBudget,
    RunLoopQuotaContinuationDispatchFailed,
    RunQuotaRestoredContinuingInterruptedIteration,
    RunLoopQuotaRecoveryBlockedBudgetExhausted,
    RunGoalStoppedContinuationDispatchFailed,
    RunWaitingTeamMembersStillWorking,
    RunWaitingExplicitlyRequestedBackgroundCompletion,
    RunRuntimeShutdown,
    RunPatchExceedsMibImportLimit,
    RunPluginCommandChangedUnavailable,
    RunCodingRuntimeAssembleFailed {
        error: &'a str,
    },
    RunCodingRuntimeProviderFailed {
        error: &'a str,
    },
    RunSessionAlreadyUseAnotherRuntime {
        id: &'a str,
    },
    RunCodingRuntimePrepareFailed {
        error: &'a str,
    },
    RunBuildAccessAtomgitGatewayUseOfficial,
    RunProviderAuthenticationRequiredRunLogin,
    RunSignedOutRunLoginProvider,
    RunNoProviderConfiguredRunLoginProvider,
    RunTheseFilesHoldChangesMadeTurn {
        files: &'a str,
    },
    RunRewindConfirmationExpiredRequestNewPreview,
    RunCodeRewindUnavailable {
        reason: &'a str,
    },
    RunRewindPointTurnUnavailable {
        turn_id: &'a str,
    },
    RunCannotUndoPromptUserPromptsAvailable {
        requested: &'a str,
        available: &'a str,
    },
    RunRuntimeReconfigurationFailed {
        message: &'a str,
    },
    RunSessionReferenceUnavailable {
        message: &'a str,
    },
    RunProviderUnavailable {
        reason: &'a str,
    },
    RunKernelCommandDeliveryFailed,
    RunSecurityPolicyRecoveryActionNotAvailable,
    RunNoSecurityPolicyInterventionPending,
    RunRuntimeRequestStale {
        id: &'a str,
    },
    RunCodingRuntimeOperationCancelled,
    RunPreviousTurnStillStopping,
    RunCodingRuntimeBusy,
    RunEmptyResponse,
    RunNoProgressS,
    RunRequestFailed,
    WebLoginSessionCancelled,
    WebLoginSessionExpiredStartNewLogin,
    WebLoginTaskFailed,
    WebFailedSaveLoginCredentials,
    WebLoginAuthorizationExchangeFailed,
    WebLoginServiceTemporarilyUnavailable,
    WebLoginSessionLongerExistsStartNew,
    WebInvalidLoginSessionId,
    WebFailedStartLogin,
    WebTooManyLoginSessionsActiveCancel,
    WebLoginSessionExpired,
    WebLoginStillPendingPollLoginEndpoint,
    WebLoggedCallAuthLoginStartFirst,
    WebUnableLoadCodingplanUsage,
    WebCodingplanAccountNotLogged,
    WebModelConfiguredCompletion,
    WebCompletionRequestTooLarge,
    WebCodingplanProvidersManagedLoginCannotEdited,
    WebThinkingBudget,
    WebCodingplanProvidersManagedLoginCannotDeleted,
    WebModelCannotEmpty2,
    WebProviderTypeCannotEmpty,
    WebCodingplanProvidersManagedLoginCannotReplaced,
    WebCodingplanProviderAccountsManagedLoginModified,
    WebProviderAccountNotFound3,
    WebModelListingValidDataArrayEnter,
    WebOllamaModelListingValidModelsArray,
    WebProviderProtocolSupportedModelListingEnter,
    WebNotReachModelEndpoint,
    WebCheckApiKey,
    WebModelListingExceedsMibResponseLimit,
    WebModelDiscoveryTimedOut,
    WebModelNameContainControlCharactersBackslash,
    WebContextWindowMaxTokensGreaterZero,
    WebSavedProviderConnectionChangedReloadBefore,
    WebCustomAccountNeedsId,
    WebAccountIdUseLettersDigits,
    WebProviderNotOfferSelectedProtocol,
    WebSelectionIdEmptyContainsInvalidCharacter,
    WebSelectBetweenModels2,
    WebLeastOneModelNameRequired,
    WebProtocolDefaultEndpointBaseUrlRequired,
    WebAccountIdNeedsLeastOneLetter,
    WebAutomationChangeDetectionFailed,
    WebAutomationServiceFailed,
    WebTranscriptionEndpointReturnedNoText,
    WebRecordingEmpty,
    WebNotFile {
        resolved: &'a str,
    },
    WebTranscriptionEngineInstallLocalTranscriptionPackage,
    WebRecordingPathAbsolute,
    WebNoRecordingPathGiven,
    WebInvalidMcpConfiguration,
    WebExpectedCanonicalSessionId,
    WebWorkingDirRequired,
    WebSessionLogChangedWhilePreparingCompaction,
    WebSessionSnapshotChangedWhilePreparingUndo,
    WebGitTargetMissingChangedRefreshCheck,
    WebCloneUrlEmpty,
    WebCommitMessageEmpty,
    WebGitNotInstalledCannotExecutedBuild,
    WebCurrentDirectoryNotGitRepository,
    WebExternalSnapshotTooManyMessages,
    WebPatchProjectsHashSessionsIdRename,
    WebDeleteProjectsHashSessionsIdDelete,
    WebSessionNotFound4,
    WebRegularFilesOpened,
    WebFilePathEmpty,
    WebWindowsDirectory,
    WebMatchingPendingApprovalEchoCurrentCall,
    WebChatTaskFailed,
    WebRequestIdAlreadyActiveChatOperation,
    WebSessionAlreadyActiveChatOperation,
    WebCodingRuntimeEventStreamClosedBefore,
    WebRequiresApproval,
    WebFailedDeleteSessionCheckAtomcodeLogs,
    WebFailedReleaseCurrentSessionBeforeDeleting,
    WebSessionActiveTurnStopTryAgain,
    WebProjectSessionIdentifierInvalid,
    WebFailedInspectRepairSessionCheckAtomcode,
    WebSessionMetadataNotFound,
    WebSessionOpenElsewhereAnotherAtomcodeProcess,
    WebSessionIdentifierInvalid,
    WebSessionNotFound5,
    WebSearchKeywordCannotEmpty,
    WebNotReadSessionReferences,
    WebInvalidTurnIds,
    WebInvalidHistoryCursor,
    WebInvalidProject,
    WebSourceReaderUnavailable,
    WebPlanSourceReferencesChangedReloadSource,
    WebCannotReadNativeSessionEvents,
    WebMemberSessionsNotIndependentlyReadable,
    WebNativeSessionNotFound,
    WebInvalidSessionIdentity,
    WebWorkspaceNotFound,
    WebInvalidWorkspaceIdentifier,
    WebDirectoryChange,
    WebSessionSwitch,
    WebDirectory {
        resolved: &'a str,
    },
    WebPreviousDirectoryGoBack,
    WebRuntimeStateChangedWhileRequestFlight,
    WebRuntimeBindingStaleSessionReplacedRefresh,
    WebCodingRuntimeUnavailableRestartDaemonOpen,
    WebCodingRuntimeAttachedProjectYetStart,
    WebCurrentSessionStillWorkingTurnCompaction,
    WebCrossOriginRequestRefusedOriginServer,
    WebRequestRefusedServerAnswersLocalhost,
    WebSessionIdRequired,
    WebRefreshMcpStatusConfirmProjectBefore,
    WebRefreshMcpStatusSendProjectBefore,
    WebLiveRuntimeUnavailable,
    WebLiveSessionChanged,
    WebInvalidGoalId,
    WebGoalConditionEmpty,
    WebRunningChatNotSwitched,
    WebTurnRunningStopBeforeSwitchingModel,
    WebLiveRuntimeUnavailable2,
    WebLiveSessionBindingChanged,
    WebObject,
    WebArray,
    WebProviderSetupFailed,
    WebAuthenticationFailed,
    WebBuildCannotAuthenticateGateway,
    WebConfigSavedActiveTurnKeepsCurrent,
    WebCodingRuntimeStopped,
    WebRequestNoLongerWaiting,
    WebNothingRunning,
    WebCodingRuntimeStoppedBeforeTurnTerminal,
    WebPermissionsDefaultModeNotKnownSetting,
    WebRuntimeNoSessionId,
    WebSessionSnapshotPending,
    WebRuntimeStopped,
    WebQualityCommandTargetsDifferentSession,
    WebLoginCredentialPersistenceStateIncomplete,
    WebLoginSessionStateIncomplete,
    WebMarketNotPublishHelperApp,
    WebMarketNotConfigured,
    WebForkLeaseNotMatchRequestedSession,
    WebMissingPendingForkLease,
    WebFailedStopPreviousLiveRuntime,
    WebSymlinksUnixFeature,
    WebPackagesRootNoParent,
    WebRequiresInstallBeforePackage {
        name: &'a str,
        missing: &'a str,
        which: &'a str,
    },
    WebProbeTimedOut,
    WebDataPackage,
    WebBundleNeedsSha256PackageDlopenD,
    WebInvalidWorkspaceIdentifier2,
    WebUnsupportedWorkspacePreferencesVersion,
    WebTurnEndedWithoutTerminalEvent,
    WebPluginUnavailable,
    WebInstallationChanged,
    WebInstalled,
    WebInvalidPluginName,
    WebUnknownApiEndpointCheckServerAddress,
    WebCommitRevisionsHexadecimalHash,
    WebGitFilenameNotUtf,
    WebUnableReadGitHistory,
    WebLocalBranchNotExist,
    WebBranchNameNotValid,
    WebCommitMessageExceedsLengthLimit,
    WebWriteCommitMessageFirst,
    WebStagedGitFilenameNotUtf,
    WebDiffPathRelativeWorkspace,
    WebInvalidGitFilterKey,
    WebGitWorkspacePathNotUtf,
    WebGitActionFailed,
    WebInvalidFileParent,
    WebFileRead,
    WebFileChangedOutsideEditorYourDraft,
    WebFileSaveLockUnavailable,
    WebMissingInvalidFileRevision,
    WebSaveRequiresUtfTextUpMib,
    WebUtfTextFilesEdited,
    WebTerminalInputBusyWaitBeforeSending,
    WebTerminalInputExceedsKib,
    WebPathOutsideSessionWorkspace,
    CapPluginHookScriptUnavailable,
    CapPluginDirectoryUnavailable,
    CapPluginInterpreterUnavailable,
    CapNeedsWildcardIgnoreRuleWithoutLater {
        path: &'a str,
    },
    CapMachineLocalGitignoreRegularFile,
    CapInvalidHttpHeaderExpectedNameValue,
    CapAuthorizationCompleteYouCloseTab,
    CapRegisterOauthAppProviderFirstCallback,
    CapInvalidMcpServerUrl {
        mcp_url: &'a str,
    },
    CapGitInstalledPathPluginMarketplaceAuto,
    CapPluginHookConfigurationIncompatibleUpdateRepair {
        plugin_id: &'a str,
    },
    CapPluginBundleEntryNotRegularFile {
        relative: &'a str,
    },
    CapPluginBundleLinkEscapesDirectory {
        relative: &'a str,
    },
    CapPluginAlreadyInstalledPsReinstallFirst {
        id: &'a str,
    },
    CapSessionCommitFailedRollbackIncomplete {
        id: &'a str,
        commit_error: &'a str,
        rollback_errors: &'a str,
    },
    CapUnsafeSessionFile {
        path: &'a str,
        reason: &'a str,
    },
    CapCorrupt {
        kind: &'a str,
        message: &'a str,
    },
    CapSchemaVSupportedV {
        kind: &'a str,
        found: &'a str,
        supported: &'a str,
    },
    CapSizeExceedsAddressableRangeGot {
        kind: &'a str,
        actual: &'a str,
    },
    CapOverBudgetLimitGotOver {
        kind: &'a str,
        limit: &'a str,
        actual: &'a str,
        over: &'a str,
    },
    CapSessionOwnedNotAllowed {
        id: &'a str,
        owner: &'a str,
        operation: &'a str,
    },
    CapSessionLeaseBelongsExpected {
        id: &'a str,
        actual: &'a str,
        expected: &'a str,
    },
    CapSessionQueryAmbiguousAcrossLocations {
        query: &'a str,
        matches: &'a str,
    },
    CapSessionFileNotFound {
        path: &'a str,
    },
    CapInvalidSessionId {
        id: &'a str,
        reason: &'a str,
    },
    CapCodeRewindRequiresGitWorktree,
    CapInsufficientFreeDiskSafeRewindNeed,
    CapProjectMbFilesGitOverMb {
        mib: &'a str,
        limit: &'a str,
    },
    CapCodeSnapshotsSessionReachedTheirMb {
        limit: &'a str,
    },
    CapWorkspaceChangedAfterCheckpoint {
        paths: &'a str,
    },
    CapRewindCompensationFailed {
        operation: &'a str,
        compensation: &'a str,
    },
    CapRewindLedgerPersistenceFailed {
        message: &'a str,
    },
    CapUnsafeWorkspaceCheckpointPath {
        path: &'a str,
    },
    CapFailed {
        operation: &'a str,
        stderr: &'a str,
    },
    CapWorkspaceCheckpointTimedOut,
    CapWorkspaceCheckpointCancelled,
    CapCodeRewindLostWorkspaceCheckpoint,
    CapRewindCompensationLostWorkspaceCheckpoint,
    CapCodeRewindCompensationLostCheckpoint,
    CapRewindPointNoCodeSnapshot,
    CapCodeRewindUnavailable,
    CapCodeRewindUnavailableSetupFailed {
        error: &'a str,
    },
    CapCodeRewindWorkspaceFileRestoreTurned,
    RunNoQualityEvidenceYet,
    RunQualitySummary {
        status: &'a str,
        reason: &'a str,
        evidence: &'a str,
    },
    RunQualityUnverified,
    RunQualityVerifying,
    RunQualityPassed,
    RunQualityFailed,
    RunQualityCancelled,
    RunQualityStale,
    RunQualityWaived,
    RunQualityNotRequired,
    AuthNoRefreshTokenLoginAgain,
    AuthInvalidAuthTomlLoginFirst,
    AuthTokenRefreshFailedStatus {
        status: &'a str,
        body: &'a str,
    },
    AuthUnexpectedBrokerResponse,
    AuthSignerUnavailable,
    AuthSigningKeyDerivationFailed {
        error: &'a str,
    },
    CapSetupAlreadyRunning {
        pid: &'a str,
        host: &'a str,
        start_time: &'a str,
    },
    CapSetupLockIo {
        error: &'a str,
    },
    CapSetupUnexpectedIo {
        error: &'a str,
    },
    CapSetupUnexpected {
        error: &'a str,
    },
    CapSetupLockAcquireIo {
        error: &'a str,
    },
    ConfigAccountHasNoApiKeyValue {
        id: &'a str,
    },
    WebPreviewInvalidLocation,
    WebPreviewCorrupt,
    WebPreviewTooLarge,
    WebPreviewUnavailable,
    CapMcpServerSatisfyRequiredExperimentalCapability {
        name: &'a str,
        expected: &'a str,
    },
    CapInvalidRequiredMcpExperimentalCapabilityUse {
        name: &'a str,
    },
    CapTooManyRequiredMcpExperimentalCapabilities,
    CapDshFailed {
        operation: &'a str,
        status: &'a str,
        stderr: &'a str,
    },
    CapStartDshPackageManagerNodeNewer,
    CapDshPackageManagerMissing {
        manager: &'a str,
    },
    CapTrustInstalledDshPackageBeforeAllowing,
    CapInstalledPackageChangedRefreshPluginList,
    CapUnsupportedDshPolicyRole,
    CapInvalidDshProfileBundleList,
    CapWebClientNoCurrentContentApproval,
    CapClientExportEscapesBundle,
    CapInvalidClientExportPath,
    CapExpectedPackageLocalClientExport,
    CapMissingClientExport,
    CapBundleNoWebClient,
    CapBundleEscapesProfile,
    CapBundleNotSelected,
    CapInstalledPackageNotRequestedDshBundle,
    CapDshBundleNotInstalled,
    CapDshProfileNoInstalledPackages,
    CapInvalidNpmDependencies,
    CapInvalidDshProfileRevision,
    CapDshSidecarStillHoldsOldProfile,
    CapDshProfileRevisionExhausted,
    CapDshProfileBeingLoadedChanged,
    CapDshProfileBeingChanged,
    CapIncompleteDshRuntime {
        dirs: &'a str,
    },
    CapInvalidNpmPackageName,
    CapPublishVerifiedDshRuntime,
    CapMissingDshInstallationRoot,
    CapDshRuntimeFailedPinnedShaCheck,
    CapDshRuntimeInstallationFailed {
        stderr: &'a str,
        url: &'a str,
    },
    CapIncompleteDshRuntime2 {
        target: &'a str,
    },
    CapMissingDshRuntimeDirectory,
    CapLockDshRuntimeInstallation,
    RunConfigureDshNodePermissions {
        error: &'a str,
    },
    RunNodePermissionPathsCannotContainWildcard,
    RunExpectedDirectory {
        cache: &'a str,
    },
    RunAtomcodeDshNodePermission,
    ConfigUnknownModeSetting {
        id: &'a str,
    },
    ConfigModelNotSupportReasoningEffort {
        selection_id: &'a str,
        effort: &'a str,
    },
    ConfigUnknownReasoningEffort {
        effort: &'a str,
    },
    ConfigEmptyShortcutName,
    WebExpectedHttpsDshIndex,
    WebMissingTrustedPackageDigest,
    WebLegacyToolPairingDanglingCallsEnd,
    WebLegacyToolPairingDuplicateCallId {
        id: &'a str,
    },
    WebLegacyToolPairingDanglingCallsBefore,
    WebLegacyToolPairingOrphanDuplicateResult {
        call_id: &'a str,
    },
    WebLegacyToolPairingResultWithoutId,
    WebLegacyExceedsU32 {
        field: &'a str,
    },
    WebLegacyOverflowsEpochMilliseconds {
        field: &'a str,
    },
    WebLegacyFilenameIdMatchStoredId {
        id: &'a str,
        id2: &'a str,
    },
    WebInvalidLegacySession {
        id: &'a str,
        error: &'a str,
    },
    WebSnapshotTurnCounterOverflow,
    WebPresentationTurnIdOverflow,
    WebImportedTurnIdOverflow,
    WebNativeSessionNoMetadata {
        id: &'a str,
    },
    WebSessionQueryMatchesMultipleDamagedCatalog {
        query: &'a str,
    },
    WebInvalidProjectBucket {
        project_bucket: &'a str,
    },
    WebSessionNotFound6 {
        project_bucket: &'a str,
        id: &'a str,
    },
    WebNativeSessionIncompatibleOwner {
        id: &'a str,
        owner: &'a str,
    },
    WebSessionChangedRepeatedlyDuringFullLegacy {
        id: &'a str,
    },
    WebNativeSnapshotMessageCountExceedsU32,
    WebSessionNativeSnapshotWithoutOwnershipMetadata {
        id: &'a str,
    },
    WebSessionIncompleteNativeStorageLegacySource {
        id: &'a str,
    },
    WebSessionNotFound7 {
        id: &'a str,
    },
    WebSessionAmbiguousNativeSnapshotWithoutStorage {
        id: &'a str,
    },
    WebSessionChangedRepeatedlyDuringEmptyImport {
        id: &'a str,
    },
    WebSessionChangedRepeatedlyDuringMetadataImport {
        id: &'a str,
    },
    WebNativeTurnStatCountExceedsU32,
    WebSessionLostSnapshotDuringMetadataImport {
        id: &'a str,
    },
    WebSessionChangedOwnerDuringMetadataImport {
        id: &'a str,
        owner: &'a str,
    },
    WebSessionChangedRepeatedlyDuringNativeAdoption {
        id: &'a str,
    },
    WebSessionLostSnapshotDuringNativeAdoption {
        id: &'a str,
    },
    WebSessionChangedOwnerDuringNativeAdoption {
        id: &'a str,
        owner: &'a str,
    },
    WebOwnerNativeSessionMissingPresentation {
        id: &'a str,
    },
    WebOwnerNativeSessionMissingSnapshot {
        id: &'a str,
    },
    WebLegacyPresentationContentNotPlainText,
    WebLegacyPresentationRoleSupportedSchemaV1 {
        role: &'a str,
    },
    WebLegacyPresentationPositionOutsideMessageHistory,
    WebLegacyWorkingDirectoryNotValidUtf,
    WebLegacyTurnIdOverflow,
    WebInvalidMcpConnection,
    WebUnsupportedMcpField,
    WebTransportMismatch,
    WebInvalidCommand,
    WebInvalidHeaderName,
    WebRewriteCommentedJson,
    WebExpectedJsonObject,
    WebUnexpectedTopLevelFields,
    WebExpectedServerMap,
    WebServers,
    WebUserServer,
    WebInvalidServerName,
    WebServerAlreadyExists,
    WebInvalidSkillName,
    WebSkillAlreadyExists,
    WebInvalidSkill,
    WebLinkedSkillsDirectory,
    WebUserSkill,
    WebLinkedMcpConfiguration,
    WebNotUpdateMcp,
    WebServerMissing,
    WebInvalidMcpEntry,
    WebConfigurationChanged,
    WebAuthenticatedDaemonRequired,
    WebTaskRunningTryAgainWhenFinished,
    WebMcpPausedSessionResumeFirst,
    WebSessionChangedRefreshCheckActiveSession,
    WebServerStartChangedStatusListSays,
    WebSkillhubDisabled,
    WebMarketplaceSourceMismatch,
    WebSkillhubUnavailable,
    WebCheckOfficialMarketplaceRegistration,
    WebAuthenticationRequired,
    WebUpdateFailedCheckCatalogNetworkConnection,
    WebSyncSkillhubCheckGitNetworkAccess,
    WebUninstallFailedRefreshList,
    WebInstallFailedSyncCatalogCheckGit,
    ReviewCodeintelIndexedSourceFileSCode {
        indexed: &'a str,
        max_graph_files: &'a str,
    },
    ReviewBudgetRoundInjectedSoftLandingReminder {
        round: &'a str,
        max: &'a str,
    },
    ReviewBudgetRoundInjectedFinalLandingReminder {
        round: &'a str,
        max: &'a str,
    },
    CapHookTestTimedOutAfterSeconds,
    CapHookTimedOutFailedStart,
    ReviewNoFindingsDiffClean,
    ReviewProviderInitFailed {
        error: &'a str,
    },
    ReviewRunGitFailed {
        error: &'a str,
    },
    ReviewGitStepFailed {
        step: &'a str,
        error: &'a str,
    },
    ReviewShallowHistoriesDoNotMeet,
    ReviewShallowParentMissing {
        rev: &'a str,
    },
    ReviewGitRefEmpty,
    ReviewGitRefInvalid {
        rev: &'a str,
        error: &'a str,
    },
    ReviewRevListCountInvalid {
        error: &'a str,
    },
    ReviewTelemetryNotice,
    TelemetryNotice,
    WebKindBoolean,
    WebKindNumber,
    WebKindString,
    WebNavigationNotApplied,
    WebNavigationRejected,
    WebNavigationRefused {
        action: &'a str,
        verdict: &'a str,
        reason: &'a str,
    },
    WebGitUnresolvedConflicts,
    WebGitDiffKindChanged,
    WebGitOutputTooLarge,
    WebGitCommitTooLarge,
    WebGitQueryTimedOut,
    WebGitActionTimedOut,
    WebInstallCancelled,
    WebAssetsNotEmbedded,
    CapGitNotFound,
    ScheduleAutoDowngraded,
    CapSkillPathMissing,
    CapSkillFrontmatterUnclosed,
    CapSkillLoaderRefused,
    CapSkillLinkBroken,
    CapSkillNotRegularFile,
    CapSkillDirMissing,
    CapSkillExpectedFileOrDir,
    CapSkillSymlinkCycle,
    CapSkillToolsNested,
    CapSkillToolsEntryOne,
    CapSkillToolsEntryInvalid,
    CapSkillToolsDuplicate,
    CapSkillAutoLoadDuplicate,
    CapSkillAutoLoadInvalid,
    CapSkillNotUtf8,
    CapSkillFileNameInvalid,
    CapSkillDirNameInvalid,
    CapSkillDisplayNameInvalid,
    /// What a stored-session error is about, or why a name or file was refused.
    /// `words` is the session store's own fixed wording, which stays the code
    /// other places read; a wording the Chinese table does not know is shown as
    /// it is.
    SessionStoreWords {
        words: &'a str,
    },
    AcpAboutModel,
    AcpAboutStatus,
    AcpAboutConfig,
    AcpAboutDiff,
    AcpAboutUsage,
    AcpAboutCost,
    AcpAboutContext,
    AcpAboutCompact,
    AcpAboutUndo,
    AcpAboutPlan,
    AcpAboutBuild,
    AcpAboutAuto,
    AcpAboutEffort,
    AcpAboutHelp,
    AcpAboutTodo,
    AcpHintUndo,
    AcpHintModel,
    AcpSessionGone,
    AcpContext {
        used: &'a str,
        window: &'a str,
        percent: &'a str,
        model: &'a str,
    },
    AcpOffDefault,
    AcpDefault,
    AcpContextNote {
        used: &'a str,
        window: &'a str,
        percent: &'a str,
    },
    AcpStatus {
        mode: &'a str,
        model: &'a str,
        cwd: &'a str,
        effort: &'a str,
        prompt: &'a str,
        completion: &'a str,
        context: &'a str,
    },
    AcpUsage {
        prompt: &'a str,
        completion: &'a str,
        total: &'a str,
    },
    AcpNoPlan,
    AcpUndoNumber,
    AcpUndoOnly {
        turns: &'a str,
    },
    AcpUndoBefore {
        prompt: &'a str,
    },
    AcpUndoOne,
    AcpUndoUnknownAnswer,
    AcpUndoFailed {
        why: &'a str,
    },
    AcpCompactRequested {
        cwd: &'a str,
    },
    AcpCompactFailed {
        error: &'a str,
    },
    AcpNoChanges,
    AcpApplied {
        command: &'a str,
        value: &'a str,
    },
    AcpAvailableCommands,
    AcpConfigPath {
        path: &'a str,
        variable: &'a str,
    },
    AcpSignInAbout,
    AcpSignInUnknownMethod,
    AcpSignInRunning,
    AcpSignInStartFailed,
    AcpSignInWaitFailed,
    AcpSignInIncomplete,
    AcpSignOutClearFailed,
    AcpSignOutFailed,
    AcpSignInReadFailed,
    AcpEffortOff,
    AcpEffortLow,
    AcpEffortMedium,
    AcpEffortHigh,
    AcpEffortXhigh,
    AcpEffortMax,
    AcpUnknownMode {
        mode: &'a str,
    },
    AcpUnknownSession,
    AcpSetModeFailed {
        error: &'a str,
    },
    AcpUnknownEffort {
        effort: &'a str,
        choices: &'a str,
    },
    AcpEffortFailed {
        error: &'a str,
    },
    AcpModelFailed {
        error: &'a str,
    },
    AcpAllowOnce,
    AcpRejectOnce,
    AcpAnswerQuestions,
    AcpToolRead,
    AcpToolOpen,
    AcpToolList,
    AcpToolImportPatch,
    AcpToolEdit,
    AcpToolWrite,
    AcpToolReplace,
    AcpToolApplyPatch,
    AcpToolEditFilesInParallel,
    AcpToolDelete,
    AcpToolMove,
    AcpToolSearchFor,
    AcpToolSearchTheWebFor,
    AcpToolFetch,
    AcpToolRun,
    AcpToolCheckCommand,
    AcpToolStopCommand,
    AcpToolUpdatePlan,
    AcpToolReport,
    AcpProposedReplacement {
        before: &'a str,
        after: &'a str,
    },
    AcpProposedFile {
        content: &'a str,
    },
    AcpProposedSearch {
        search: &'a str,
        replacement: &'a str,
    },
    AcpPreviewCut {
        text: &'a str,
    },
    AcpCredentialBlocked,
    AcpCompactingRequested,
    AcpCompacting,
    AcpCompactNoChange,
    AcpCompactionFailed,
    AcpCompactionStopped,
    AcpCompacted {
        removed: &'a str,
        before: &'a str,
        after: &'a str,
    },
    AcpToolCall,
    AcpStopProvider,
    AcpStopInternal,
    AcpStopTimeout,
    AcpStopOther,
    AcpRetrying {
        seconds: &'a str,
        attempt: &'a str,
        of: &'a str,
    },
    AcpRateLimitedFor {
        seconds: &'a str,
    },
    AcpRateLimited,
    AcpCommandOutput,
    AcpInUseResume,
    AcpInUseDelete,
    AcpResumeFailed {
        error: &'a str,
    },
    AcpDeleteFailed {
        error: &'a str,
    },
    AcpAgentStopped,
    AcpModelMissing {
        model: &'a str,
    },
    CliStarting,
    CliUserName {
        name: &'a str,
    },
    CliUserEmail {
        email: &'a str,
    },
    CliLoadedHooks,
    CliHookConfigFiles,
    CliDocumentation,
    CliHookEvent,
    CliHookCount,
    CliHookTotal,
    CliHookCommand {
        command: &'a str,
    },
    CliHookTimeout {
        ms: &'a str,
    },
    CliHookMatcher {
        matcher: &'a str,
    },
    CliHookResult,
    CliHookDuration {
        time: &'a str,
    },
    CliHookStatus {
        status: &'a str,
        detail: &'a str,
    },
    CliHookSuccess,
    CliHookBlock,
    CliHookFailure,
    CliHooksCount {
        hooks: &'a str,
    },
    CliHooksOne,
    CliHooksDisabled {
        counts: &'a str,
        disabled: &'a str,
    },
    CliHooksFileLoaded {
        label: &'a str,
        path: &'a str,
        counts: &'a str,
    },
    CliHooksGlobal,
    CliHooksProject,
    CliMarketplaceLine {
        name: &'a str,
        source: &'a str,
        commit: &'a str,
        plugins: &'a str,
    },
    CliLatestVersion {
        version: &'a str,
    },
    CliVerifying,
    AcpEffort,
    /// `code` is the stored word, which other programs read; an unknown one is shown as it is.
    ScheduleStatusWord {
        code: &'a str,
    },
    CliScheduleLine {
        id: &'a str,
        title: &'a str,
        next: &'a str,
        last: &'a str,
        state: &'a str,
        registration: &'a str,
    },
    CliScheduleOn,
    CliScheduleOff,
    CliScheduleEnabled {
        id: &'a str,
    },
    CliScheduleDisabled {
        id: &'a str,
    },
    CliScheduleStarted {
        at: &'a str,
        run: &'a str,
    },
    /// `code` is the stored word, which other programs read; an unknown one is shown as it is.
    PlanStatusWord {
        code: &'a str,
    },
    CliPlanLine {
        plan: &'a str,
        expires: &'a str,
    },
    CliPlanStatus {
        status: &'a str,
    },
    CliPlanWindow {
        hours: &'a str,
        metric: &'a str,
        percent: &'a str,
        resets: &'a str,
    },
    CliPlanWindowUsedUp {
        hours: &'a str,
        metric: &'a str,
        percent: &'a str,
        resets: &'a str,
    },
    CliFindingCounts {
        findings: &'a str,
        p0: &'a str,
        p1: &'a str,
        p2: &'a str,
        p3: &'a str,
    },
    ReviewActivity,
    ReviewActivityFindings {
        findings: &'a str,
    },
    ReviewActivityFindingOne,
    ReviewActivityReporting,
    ReviewActivityPreparing,
    ReviewActivityAnalyzing {
        files: &'a str,
    },
    ReviewActivityFinished {
        seconds: &'a str,
    },
    ReviewActivityIncomplete {
        seconds: &'a str,
    },
    ReviewActivityVerifying {
        findings: &'a str,
    },
    ReviewActivityBatch {
        at: &'a str,
        of: &'a str,
    },
    ReviewActivityRetryPart {
        batch: &'a str,
        at: &'a str,
        of: &'a str,
    },
    TuiSpecLine {
        seq: &'a str,
        bytes: &'a str,
        note: &'a str,
    },
    TuiSpecBudget {
        title: &'a str,
        used: &'a str,
        budget: &'a str,
    },
}
