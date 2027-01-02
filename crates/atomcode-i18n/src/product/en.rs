use super::messages::Msg;
use std::borrow::Cow;

pub(super) fn en(msg: Msg<'_>) -> Cow<'static, str> {
    match msg {
        Msg::RecapTaskCounts { completed, active, pending } => format!("Task list records: {completed} completed, {active} in progress, {pending} pending. Check these records against actual work and test results.").into(),
        Msg::RecapTasksUnavailable => "Task-list state is unavailable; verify it before drawing completion conclusions.".into(),
        Msg::WelcomeBannerLine1 =>
            "Welcome to {brand}. Pick an option to get started:".into(),
        Msg::WelcomeBannerLine2 =>
            "(↑↓ to navigate, Enter to confirm, Esc to skip)".into(),
        Msg::WelcomeOptionCodingPlan => "Set up CodingPlan".into(),
        Msg::WelcomeOptionCodingPlanHint => "Free tokens · recommended".into(),
        Msg::WelcomeOptionConfigureManually => "Configure manually".into(),
        Msg::WelcomeOptionConfigureManuallyHint => "API key".into(),
        Msg::WelcomeOptionSkip => "Skip for now".into(),
        Msg::WelcomeOptionSkipHint => "explore first".into(),

        // ── /login (full setup flow) ──
        Msg::CodingPlanSetupFailed { error } =>
            format!("/login setup failed: {error}").into(),
        Msg::CpReauthAfter401 =>
            "  ⚠ Stored login expired — re-authenticating...\n".into(),
        Msg::ChatEndpointNotFound { code, url, suggestion, detail } => {
            let try_it = suggestion.map(|s| format!(" — try {s}")).unwrap_or_default();
            let said = if detail.trim().is_empty() {
                String::new()
            } else {
                format!(" The server said: {}", detail.trim())
            };
            format!(
                "The request address does not exist (HTTP {code}): POST {url}. The base_url is most likely wrong, usually missing its version path (such as /v1 or /v4){try_it}; check this provider's base_url.{said}"
            )
            .into()
        }
        Msg::ChatModelUnavailable { code, detail } => {
            let said = if detail.trim().is_empty() {
                String::new()
            } else {
                format!(" The server said: {}", detail.trim())
            };
            format!("This model cannot be used right now (HTTP {code}); it may have been taken down or renamed, or it cannot call tools. Switch with /model.{said}").into()
        }
        Msg::ChatUpstreamErrorBody { url, detail } => format!("The model service answered with an error instead of a reply: {detail} (POST {url}). Try again shortly.").into(),
        Msg::ProviderContentBlocked { output, detail } => {
            let (what, reword) = match output {
                Some(true) => ("this reply", "rephrase"),
                Some(false) => ("this request", "reword long logs or sensitive terms"),
                None => ("this exchange", "rephrase"),
            };
            format!("The model provider's content moderation blocked {what}. Send it again (it often passes), {reword}, or switch to another provider with /model. Details: {detail}").into()
        }
        Msg::ProbeReachable { url } => {
            format!("✓ Connection check: {url} answers as an OpenAI-compatible endpoint.").into()
        }
        Msg::ProbeKeyRejected { url, status } => format!(
            "⚠ Connection check: the address {url} is right, but the API key was refused (HTTP {status}) — check the key."
        )
        .into(),
        Msg::ProbeModelMissing { url, model } => format!(
            "⚠ Connection check: the address {url} and the key are fine, but the server says the model \"{model}\" does not exist — check the model name."
        )
        .into(),
        Msg::ProbeWrongPath { url, found, fix } => match fix {
            Some(fix) => format!(
                "✗ Connection check: {url} is not an OpenAI-compatible endpoint (it returned {found}). Change the base_url to {fix} — that one answered."
            )
            .into(),
            None => format!(
                "✗ Connection check: {url} is not an OpenAI-compatible endpoint (it returned {found}). The base_url may be missing or have the wrong version path (such as /v1 or /v4); check the provider's documentation."
            )
            .into(),
        },
        Msg::ProbeUnreachable { url, reason } => format!(
            "✗ Connection check: could not reach {url} ({reason}) — check the address, the network or the proxy (/proxy)."
        )
        .into(),
        Msg::ProbeUnexpected { url, status, detail } => format!(
            "⚠ Connection check: {url} returned HTTP {status}: {detail}. Cannot tell yet whether the setup is right; try sending a message."
        )
        .into(),
        Msg::ChatNotAnEventStream { url, content_type, head, suggestion } => {
            let try_it = suggestion.map(|s| format!(" — try {s}")).unwrap_or_default();
            format!("What answered is not a model service; the base_url is most likely missing its version path (such as /v1){try_it}. Request: POST {url}; content-type: {content_type}; it began with: {head}").into()
        }
        Msg::ChatAuthExpired =>
            "Authentication expired — please run /login to sign in again".into(),
        Msg::ChatFreshAuthRejected { detail } =>
            format!("The server refused a login credential that was just refreshed (HTTP 401), so the problem may be on its side. Try again shortly; if it keeps happening, run /login. The server said: {detail}").into(),
        Msg::NetworkConnectHint => "Connection failed. Check your network, firewall and proxy settings (/proxy or HTTPS_PROXY), then retry /login.".into(),
        Msg::LoginCertificateNotTrusted => "The server's certificate is not trusted. If your company network uses its own certificate, add it to the system store and try again, or point the ATOMCODE_CA_BUNDLE environment variable at its PEM file and restart.".into(),
        Msg::LoginProxyRefused => "Proxy connection refused. Check that the proxy is running on the configured port. If direct access is allowed, use /proxy no_proxy and retry /login.".into(),
        Msg::NetworkConnectHintNoResolver =>
            "Network connect failed, and /etc/resolv.conf is not readable on this host. Termux uses $PREFIX/etc/resolv.conf as a fallback; check its nameserver entries, network and proxy settings. A temporary alternative is to mount a valid configuration: proot -b $PREFIX/etc/resolv.conf:/etc/resolv.conf atomcode.".into(),
        Msg::CpSetupHeader =>
            "  {brand} CodingPlan setup:\n\n".into(),
        Msg::CpLoggedIn { who, username, email } =>
            format!("  ✓ Logged in as {} ({}, {})\n", who, username, email).into(),
        Msg::CpStepSkipped { reason } =>
            format!("  ✓ {}\n", reason).into(),
        Msg::CpLoginFailed { error } =>
            format!("  × Login failed — {}\n", error).into(),
        Msg::CpClaimed { message, plan_type } =>
            format!("  ✓ CodingPlan claimed — {} (CodingPlan {})\n", message, plan_type).into(),
        Msg::CpClaimSuccessFallback => "success".into(),
        Msg::CpAlreadyClaimed { reason } =>
            format!("  ✓ CodingPlan already claimed — {}\n", reason).into(),
        Msg::CpClaimFailed { error } =>
            format!("  × CodingPlan tier setup failed — {}\n", error).into(),
        Msg::CpClaimFailedBare =>
            "  × CodingPlan tier setup failed\n".into(),
        Msg::CpClaimTierSucceeded { plan } =>
            format!("  ✓ {} active\n", plan).into(),
        Msg::CpClaimTierAlreadyHeld { plan } =>
            format!("  ✓ {} active\n", plan).into(),
        Msg::CpClaimTierFailed { tier, reason } =>
            format!("  × CodingPlan {} tier setup failed — {}\n", tier, reason).into(),
        Msg::CpAddedProviders { accounts, models } =>
            format!(
                "  ✓ Added {} account{} · {} model{}:\n",
                accounts,
                if accounts == 1 { "" } else { "s" },
                models,
                if models == 1 { "" } else { "s" }
            )
            .into(),
        Msg::CpLocked { name } =>
            // SGR 31 = standard red foreground, SGR 39 = reset to
            // default fg. Standard (not bright) so the terminal's
            // theme palette decides the exact shade — Solarized,
            // Dracula, light-mode, etc. all map this onto their
            // own "red" rather than a hard-coded RGB the user can't
            // tune. The `× … (requires Pro plan or higher)` text inside is
            // a redundant signal so retained-mode terminals (which
            // strip SGR via the strict sanitizer path) still get
            // the meaning, just without the colour.
            format!("      \x1b[31m× {}  (requires Pro plan or higher)\x1b[39m\n", name).into(),
        Msg::CpProviderRow { provider, model, default_suffix } =>
            format!("      • {}  ·  {}{}\n", provider, model, default_suffix).into(),
        Msg::CpDefaultSuffix => "  (default)".into(),
        Msg::CpVisionAuto { kind } =>
            format!("  ✓ Vision preprocessor → {}  (auto-detected)\n", kind).into(),
        Msg::CpVisionUserSupplied { kind } =>
            format!("  ✓ Vision preprocessor → {}  (user setting kept)\n", kind).into(),
        Msg::CpVisionCleared =>
            "  ⚠ Vision preprocessor cleared — no VL/OCR model in current list\n".into(),
        Msg::CpModelsSkipped { reason } =>
            format!("  ✓ Models step skipped — {}\n", reason).into(),
        Msg::CpModelsFailed { error } =>
            format!("  × Models step failed — {}\n", error).into(),
        Msg::CpPlanStatusAuthExpired =>
            "Your login has expired. Sign in again to confirm your CodingPlan tier.".into(),
        Msg::CpPlanStatusUnavailable =>
            "Could not check your CodingPlan status. Try syncing again later.".into(),
        Msg::CpPlanNotActive =>
            "Your account has no active CodingPlan. If your claim is under review, sync again after approval.".into(),
        Msg::CpPlanUnknownTier =>
            "The server returned an unrecognized CodingPlan tier.".into(),
        Msg::CpStatusHeader =>
            "  ✓ CodingPlan status:\n".into(),
        Msg::CpPlanPending { plan } =>
            format!("      Plan: {}  ·  pending activation\n", plan).into(),
        Msg::CpPlanActive { plan, expires_at, remaining_days, total_days } =>
            format!(
                "      Plan: {}  ·  expires {} ({}d / {}d remaining)\n",
                plan, expires_at, remaining_days, total_days,
            ).into(),
        Msg::CpUsageLine { usage, reset_at, duration } =>
            format!("      Usage: {}  ·  resets {} (in {})\n", usage, reset_at, duration).into(),
        Msg::CpWindowQuotaExhausted =>
            "      ⚠ Current window quota exhausted\n".into(),
        Msg::CpWindowQuotaHint { hint } =>
            format!("      ⚠ {}\n", hint).into(),
        Msg::CpStatusFetchSkipped { reason } =>
            format!("  ⚠ Status fetch skipped — {}\n", reason).into(),
        Msg::CpStatusFetchFailed { error } =>
            format!("  ⚠ Status fetch failed (non-fatal) — {}\n", error).into(),
        Msg::CpOfficialBuildRequired => Cow::Borrowed(
            "This feature requires the official {brand} build. Download it from \
             https://atomgit.com/atomgit_atomcode/atomcode/releases.",
        ),
        Msg::CpAuthRequired => Cow::Borrowed(
            "Not signed in to {brand} CodingPlan. Run /login to sign in \
             before sending a request.",
        ),
        Msg::CpSignStaleClockSkew => Cow::Borrowed(
            "Request rejected: signed timestamp outside the accepted window. \
             Please check your system clock (NTP sync) and retry.",
        ),
        Msg::CpSignReplayPersisted => Cow::Borrowed(
            "Request was repeatedly flagged as a replay. Please try the command again.",
        ),
        Msg::CpSignVersionTooOld => Cow::Borrowed(
            "{brand} is out of date and no longer compatible with CodingPlan. \
             Please upgrade {brand} to continue.",
        ),
        Msg::CpUpgradeRequired => Cow::Borrowed(
            "An upgrade is required to continue using CodingPlan. \
             Please install the latest {brand} from the official releases.",
        ),

        Msg::ErrUnsupportedLocale { input } =>
            format!("unsupported locale: {input}").into(),

        // ── Status bar ──
        Msg::StatusNoProvider =>
            "no provider · /provider to configure".into(),
        Msg::StatusRuntimeUnavailable =>
            "runtime unavailable · restart or inspect the error above".into(),
        Msg::StatusOfficialBuildRequired =>
            "CodingPlan needs the official build".into(),
        Msg::StatusUpgradeHint { version } =>
            format!("↑ {version} available · /upgrade").into(),
        Msg::StatusModelNotConfigured =>
            "(not configured)".into(),
        Msg::StatusWebuiHint =>
            "Tips: Use /webui to open {brand} in your browser".into(),

        // ── /status command body ──
        Msg::StatusBody { model, dir, config } =>
            format!(
                "  Model:  {}\n  Dir:    {}\n  Config: {}\n",
                model, dir, config,
            ).into(),
        Msg::StatusLoginLoggedIn { user } =>
            format!("  Login:  {}\n", user).into(),
        Msg::StatusLoginNotSignedIn =>
            "  Login:  not signed in (run /login)\n".into(),
        Msg::StatusCpNotSignedIn =>
            "  CodingPlan: (not signed in — run /login to set up)\n".into(),
        Msg::StatusCpFetchFailed { error } =>
            format!("  CodingPlan: (status fetch failed — {})\n", error).into(),
        Msg::StatusCpAuthExpired =>
            "  CodingPlan: (login expired — run /login to sign in again)\n".into(),
        Msg::StatusCpNoActive =>
            "  CodingPlan: (no active plan — run /login)\n".into(),
        Msg::StatusCpLine { plan, expires_at, remaining_days, total_days } =>
            format!(
                "  CodingPlan: {}  ·  expires {} ({}d/{}d)\n",
                plan, expires_at, remaining_days, total_days,
            ).into(),
        Msg::StatusCpUsage { usage, reset_at, duration } =>
            format!("  Usage: {}  ·  resets {} (in {})\n", usage, reset_at, duration).into(),
        Msg::StatusCpWindowExhausted =>
            "  ⚠ Current window quota exhausted\n".into(),
        Msg::StatusCpWindowHint { hint } =>
            format!("  ⚠ {}\n", hint).into(),
        Msg::StatusInstructionFilesHeader =>
            "  Instruction files:\n".into(),
        Msg::StatusInstructionScopeGlobal => "User global".into(),
        Msg::StatusInstructionScopeProject => "Project shared".into(),
        Msg::StatusInstructionScopeUser => "User project override".into(),
        Msg::StatusInstructionPresent { path, label, scope } =>
            format!("    ✓ {scope} ({label}): {path}\n").into(),
        Msg::StatusInstructionMissing { path, label, scope } =>
            format!("    × {scope} ({label}): {path} — not found\n").into(),
        Msg::StatusMemoryFilesHeader => "  Memory files:\n".into(),
        Msg::StatusMemoryScopeGlobal => "User global".into(),
        Msg::StatusMemoryScopeProject => "Project memory".into(),
        Msg::StatusMemoryScopeLocal => "Local memory".into(),
        Msg::StatusMemoryInjection => "Injection status".into(),
        Msg::MemoryEntryCatalog => "Entry metadata".into(),
        Msg::MemoryOriginalSource => "Original source".into(),
        Msg::MemoryReviewTitle => "# Memory injection status\n\n".into(),
        Msg::MemoryDiskPreview { budget, chars } => format!("## Latest disk preview\n\nCombined budget: {budget} characters across all scopes and the knowledge index. Preview: {chars} characters. This is not the current session's injected state.\n").into(),
        Msg::MemoryScopeSelection { scope, path, loaded, selected, omitted, shortened } => format!("\n### {scope} — {path}\n\n{loaded} loaded entries; {selected} selected; {omitted} omitted; {shortened} shortened.\n").into(),
        Msg::MemoryPartialRead => "\nPartial read: recent ordinary entries and separately retained pinned candidates are each bounded to 64 KiB; unretained earlier entries are not counted here.\n".into(),
        Msg::MemoryReadFailed { error } => format!("\nRead failed: {error}\n").into(),
        Msg::MemoryLinesSkipped { lines } => format!("\nNot used, because they could not be read: line(s) {lines}.\n").into(),
        Msg::MemoryUnreadable { path, error } => format!("{path} could not be read, so none of it is used: {error}").into(),
        Msg::MemoryLinesUnreadable { path, lines } => format!("{path}: line(s) {lines} could not be read and are not used. Fix them and open a new session.").into(),
        Msg::MemoryForgotten { count: 1 } => "Deleted 1 memory entry:".into(),
        Msg::MemoryForgotten { count } => format!("Deleted {count} memory entries:").into(),
        Msg::MemoryForgetNoMatch { keyword } => format!("No memory entry matches “{keyword}”.").into(),
        Msg::MemoryForgetKeptGlobal { count } => format!("Still in global memory: {count} matching. Use /forget --global to delete there.").into(),
        Msg::MemoryKnowledgeReview { path, state } => format!("\n### Knowledge index\n\n{path}\n\n{state}; linked file contents are not injected.\n").into(),
        Msg::MemoryIndexIncluded => "Routing index included".into(),
        Msg::MemoryIndexNotIncluded => "Not injected (missing, empty, unreadable, or over budget)".into(),
        Msg::MemoryIndexLimited => "\nIndex shortened or omitted; read the complete index on demand.\n".into(),
        Msg::MemorySessionLogged { present, matches } => format!("## Session-logged memory\n\nPresent in projected context: {present}. Matches latest disk preview: {matches}.\n\n").into(),
        Msg::MemoryInjectionDisabled => "Memory is turned off for this session.\n\n".into(),
        Msg::MemoryNotLoggedYet => "No memory has been given to the model yet. This is what the first message will carry:\n\n".into(),
        Msg::MemoryNotLogged => "No memory injection is recorded in this session. Disk edits are not automatically injected into existing sessions.\n\n".into(),
        Msg::MemoryEntrySelected => "selected".into(),
        Msg::MemoryEntryOmitted => "omitted".into(),
        Msg::MemoryEntryExpired => "expired (retained, excluded from new session injection)".into(),
        Msg::MemoryInvalidDays => "Duration must be an integer from 1 to 36500 days".into(),
        Msg::MemoryExpiryConflict => "Expiry options conflict or are unsupported for this action".into(),
        Msg::MemoryEntryInactive => "inactive".into(),
        Msg::MemoryArgUnclosedQuote => "Unclosed quote in memory arguments".into(),
        Msg::MemoryArgQuoteSpacing => "A quoted argument must be followed by whitespace".into(),
        Msg::MemoryArgNeedsValue { arg } => format!("{arg} requires a value").into(),
        Msg::MemoryArgUnknown { arg } => format!("Unknown memory option: {arg}").into(),
        Msg::MemoryCommandSyntax => "Usage: /memory [filters], or /memory update|pin|unpin|deprecate <ID>".into(),
        Msg::MemoryIdKeywordConflict => "Do not combine an exact ID with a deletion keyword".into(),
        Msg::MemoryUnexpectedContent => "This memory action does not accept content".into(),
        Msg::MemoryInvalidStatus => "Memory status must be active, outdated or deprecated".into(),
        Msg::MemoryJsonListOnly => "--json is only supported for memory listing".into(),
        Msg::MemoryListFilters => "Memory listing supports --topic, --status and scope filters".into(),
        Msg::MemoryIdRequired => "This memory action requires an entry ID".into(),
        Msg::MemoryRememberRequired => "/remember requires memory content".into(),
        Msg::MemoryForgetRequired => "/forget requires a keyword, or --id for exact deprecation".into(),
        Msg::MemoryFilteredDetails => "Entry detail rows follow the requested filters; budget totals and session-logged context remain unfiltered.\n\n".into(),
        Msg::MemoryEntryShortened => "shortened".into(),
        Msg::MemoryInjectionIncomplete => "Memory incompletely loaded; run /memory to review".into(),
        Msg::MemorySelectionWarning { omitted, shortened, failures, partial } => format!("{omitted} entries omitted; {shortened} entries shortened; {failures} read errors; partial source/index: {partial}. Run /memory to review.").into(),
        Msg::StatusMemoryPresent { path, scope } =>
            format!("    ✓ {scope}: {path}\n").into(),
        Msg::StatusMemoryMissing { path, scope } =>
            format!("    × {scope}: {path} — not found\n").into(),

        // ── Help ──
        Msg::HelpGroupSession => "Session and context".into(),
        Msg::HelpGroupTask => "Tasks".into(),
        Msg::HelpGroupCode => "Code".into(),
        Msg::HelpGroupMode => "Mode".into(),
        Msg::HelpGroupMemory => "Long-term memory".into(),
        Msg::HelpGroupConfig => "Config".into(),
        Msg::HelpGroupScreen => "Screen".into(),
        Msg::HelpGroupContent => "Content".into(),
        Msg::HelpGroupDevices => "Devices".into(),
        Msg::HelpGroupInfo => "Info".into(),
        Msg::HelpGroupExtension => "Extensions".into(),
        Msg::HelpGroupCustom => "Custom commands".into(),
        Msg::HelpGroupOther => "Other".into(),
        Msg::KeybindingsHelp => r#"  Keyboard shortcuts

  ── Input ──
    Enter                            Send message
    \ then Enter                     Insert newline (works in every terminal)
    Shift / Alt / Ctrl+Enter         Insert newline *
    Ctrl+J                           Insert newline *
    /                                Open slash command menu
    Tab                              Accept slash-command or file completion
    Backspace / Ctrl+H               Delete previous char
    Delete / Ctrl+?                  Delete next char
    Ctrl+W                           Delete word backward
    Ctrl+U                           Clear current line
    Ctrl+K                           Delete to end of line
    Ctrl+A / Home                    Jump to line start
    Ctrl+E / End                     Jump to line end
    Left / Right                     Move cursor

  ── History ──
    Up / Down                        Previous / next input
    Ctrl+R                           Reverse-search; press again for older match
    Right                            Accept next-prompt suggestion (does not send)

  ── Mode and model ──
    Shift+Tab                        Without a menu, cycle to the next mode (set ui.mode_switch_key=tab in /config to cycle with Tab and accept completion via →/Enter; HarmonyOS defaults to tab)
    F2 / Shift+F2                    Next / previous model (Mac: Fn+F2 / Fn+Shift+F2)
    /effort                          Cycle reasoning effort (no shortcut)

  ── Browse output ──
    Shift+Up / Shift+Down            Scroll up / down one line
    PageUp / PageDown                Scroll up / down 10 lines (HarmonyOS: Fn+Up / Fn+Down)
    Alt+Up / Alt+Down                Jump to previous / next message
    Ctrl+Up / Ctrl+Down              Jump to previous / next user message
    Home / End                       With empty input, jump to top / bottom
    Mouse wheel                      Scroll the chat area
    Mouse drag                       Select text
    Shift+mouse drag                 Use the terminal's native selection
    Ctrl+Shift+C                     Copy the {brand} selection

  ── Control flow ──
    Esc                              Clear input / close modal / cancel action
    Esc Esc                          Undo previous turn when idle with empty input
    Ctrl+C                           Cancel action; press again while idle to exit
    Ctrl+O / Alt+R                   Toggle reasoning details
    Ctrl+T                           Toggle tool real-time output
    Ctrl+V / Ctrl+Alt+V              Paste text or image **

  ── Slash menu / modal navigation ──
    Up / Down                        Move selection
    Enter                            Confirm
    Esc                              Cancel / close modal
    Tab                              Insert highlighted slash command
    1..9                             Pick an approval / question option
    y / a / n                        Approval: allow once / always / deny

  * Modified Enter requires a terminal that disambiguates modifiers.
     Known-supported: Kitty / WezTerm / iTerm2 (with Report Modifiers
     enabled) / Windows Terminal / Ghostty / Warp. Other terminals
     (macOS Apple Terminal, default xterm, GNOME Terminal, VS Code's
     integrated terminal) collapse Shift+Enter into plain Enter —
     use \ + Enter instead.
  ** Ctrl+Alt+V is the fallback when the terminal intercepts Ctrl+V;
     Ctrl+Shift+V remains the terminal's plain-text paste shortcut.

  Tip: run /help for the full slash command list.
"#.into(),

        // ── Provider wizard ──
        Msg::ProviderWizardHeader =>
            "  Manage providers: add, edit, delete, or set the global default. Press Esc to cancel.\n".into(),
        Msg::ProviderWizardCancelled =>
            "(cancelled)".into(),
        Msg::ProviderMenuAddDesc => "Create a provider configuration".into(),
        Msg::ProviderMenuEdit => "Edit".into(),
        Msg::ProviderMenuEditDesc => "Modify an existing provider configuration".into(),
        Msg::ProviderMenuDeleteDesc => "Delete an existing provider configuration".into(),
        Msg::ProviderMenuSetDefault => "Set global default".into(),
        Msg::ProviderMenuSetDefaultDesc =>
            "Set the default provider and switch this session".into(),
        Msg::ProviderImportPrompt =>
            "Paste a template to auto-detect (curl / JSON / TOML), or Enter to fill manually:".into(),
        Msg::ProviderImportParsed { base_url, type_name, model } =>
            format!("Detected: {base_url} · {type_name} · {model}").into(),
        Msg::ProviderImportFailed =>
            "Not recognized as a template. Paste curl / JSON / TOML, or Enter to fill manually.".into(),
        Msg::ProviderNoProviders =>
            "No providers configured yet.".into(),
        Msg::ProviderDeleteConfirm { name } =>
            format!("Delete \"{name}\"? [y/N]").into(),
        Msg::ProviderDeleted { name } =>
            format!("Deleted \"{name}\".").into(),
        Msg::ProviderDeleteKept => "(kept)".into(),
        Msg::ProviderDefaultSet { name } =>
            format!("Default set to {name}.").into(),
        Msg::ProviderAdded { name } =>
            format!("Added account \"{name}\". Opened its model list; press Ctrl+A to add a model.").into(),
        Msg::ProviderUpdated { name } =>
            format!("Updated \"{name}\".").into(),
        Msg::ProviderStepName => "Provider name?".into(),
        Msg::ProviderStepType => "Type? (openai / claude / ollama)".into(),
        Msg::ProviderStepTypeWithHint { current } =>
            format!("Type? [{current}] (openai / claude / ollama, blank to keep)").into(),
        Msg::ProviderStepBaseUrl =>
            "Base URL? (e.g. https://api.deepseek.com/v1)".into(),
        Msg::ProviderStepBaseUrlWithHint { current } =>
            format!("Base URL? [{current}] (blank to keep)").into(),
        Msg::ProviderDefaultHint => "provider default".into(),
        Msg::ProviderStepApiKey =>
            "API key? (blank to leave unset)".into(),
        Msg::ProviderStepApiKeyWithHint { hint } =>
            format!("API key? [{hint}]").into(),
        Msg::ProviderStepApiKeySet => "set — blank to keep".into(),
        Msg::ProviderStepApiKeyUnset => "unset".into(),
        Msg::ProviderStepModel => "Model?".into(),
        Msg::ProviderStepModelWithHint { current } =>
            format!("Model? [{current}] (blank to keep)").into(),
        Msg::ProviderStepContextWindow { default } =>
            format!("Context window? [{default}] tokens (blank to use default; e.g. 128000 / 256000 / 512000 / 1000000, or 128k / 1m)").into(),
        Msg::ProviderStepContextWindowWithHint { current } =>
            format!("Context window? [{current}] tokens (blank to keep; e.g. 128000 / 256000 / 512000 / 1000000, or 128k / 1m)").into(),
        Msg::ProviderContextWindowInvalid =>
            "Context window must be a positive number of tokens, e.g. 128000 or 128k.".into(),
        Msg::ProviderNameEmpty => "Name cannot be empty.".into(),
        Msg::ProviderBaseUrlEmpty => "Base URL cannot be empty.".into(),
        Msg::ProviderUnknownType =>
            "Unknown type. Choose openai / claude / ollama.".into(),
        Msg::ProviderUnknownTypeEdit =>
            "Unknown type. Choose openai / claude / ollama or leave blank.".into(),
        Msg::ProviderModelEmpty => "Model cannot be empty.".into(),
        Msg::ProviderEditKeep => "(keep)".into(),
        Msg::ProviderTypeInferred { type_name } =>
            format!("Detected type: {type_name}").into(),
        Msg::ProviderStepNameDefault { default } =>
            format!("Provider name? [{default}] (blank to use this)").into(),
        Msg::ProviderStepProgress { current, total } =>
            format!("({current}/{total})").into(),

        // ── Provider panel ──
        Msg::ProviderPanelTabAccounts => "Accounts".into(),
        Msg::ProviderPanelTabModels => "Models".into(),
        Msg::ProviderPanelEmptyAccounts =>
            "(No provider accounts yet — press Ctrl+A to add one)".into(),
        Msg::ProviderPanelNoMatchingAccounts => "(No matching provider accounts)".into(),
        Msg::ProviderPanelEmptyModels =>
            "(No models yet — press Ctrl+A to add one)".into(),
        Msg::ProviderPanelNoMatchingModels => "(No matching models)".into(),
        Msg::ProviderPanelLegacyBadge => "legacy".into(),
        Msg::ProviderPanelDefaultBadge => "default".into(),
        Msg::ProviderPanelModelCount { count } =>
            format!("{count} model{}", if count == 1 { "" } else { "s" }).into(),
        Msg::ProviderPanelAddModelRow => "+ Add model".into(),
        Msg::ProviderPanelAccountsHint =>
            "Filter · ↑↓ select · Enter models · Ctrl+A add · Ctrl+E edit · Ctrl+Dx2 delete · Tab switch · Esc close".into(),
        Msg::ProviderPanelManagedAccountHint =>
            "Official CodingPlan account · view only · Enter models · Tab switch · Esc close".into(),
        Msg::ProviderPanelModelsHint =>
            "Filter · ↑↓ select · Enter default/add · Ctrl+A add · Ctrl+E edit · Ctrl+Dx2 delete · Tab switch · Esc close".into(),
        Msg::ProviderPanelManagedModelsHint =>
            "CodingPlan models are managed by /login · ↑↓ select · Enter default · Tab all · Esc close".into(),
        Msg::ProviderPanelFilteredModelsHint { account } =>
            format!("[{account}] · ↑↓ select · Enter default/add · Ctrl+A add model · Ctrl+E edit · Ctrl+Dx2 delete · Tab all · Esc close").into(),
        Msg::ProviderPanelModelSaved { model } => format!("Saved model \"{model}\".").into(),
        Msg::ProviderPanelAddTitle => "[Add provider account]".into(),
        Msg::ProviderPanelEditAccountTitle { account } =>
            format!("[Edit account {account}]").into(),
        Msg::ProviderPanelAddModelTitle => "[Add model]".into(),
        Msg::ProviderPanelEditModelTitle => "[Edit model]".into(),
        Msg::ProviderPanelFieldVendor => "Provider".into(),
        Msg::ProviderPanelFieldAccount => "Account".into(),
        Msg::ProviderPanelFieldBaseUrl => "Base URL".into(),
        Msg::ProviderPanelFieldApiKey => "API key".into(),
        Msg::ProviderPanelFieldModel => "Model".into(),
        Msg::ProviderPanelFieldVision => "Image input".into(),
        Msg::ProviderPanelVisionAuto => "Auto".into(),
        Msg::ProviderPanelVisionEnabled => "Enabled".into(),
        Msg::ProviderPanelVisionDisabled => "Disabled".into(),
        Msg::ProviderPanelFieldEffort => "Default reasoning effort".into(),
        Msg::ProviderPanelFieldEffortLevels => "Supported levels".into(),
        Msg::ProviderPanelFieldWindow => "Context window".into(),
        Msg::ProviderPanelFieldMakeDefault => "Set as default".into(),
        Msg::ProviderPanelSwitchHint => "←→ to switch".into(),
        Msg::ProviderPanelEnvHint { env } => format!("blank uses ${env}").into(),
        Msg::ProviderPanelDefaultValue => "default".into(),
        Msg::ProviderPanelKeepOriginal => "blank keeps current value".into(),
        Msg::ProviderPanelProviderFormHint =>
            "Tab Next  ←→ Switch provider  Space Toggle  Enter Save  Esc Back".into(),
        Msg::ProviderPanelAccountFormHint => "Tab Switch  Enter Save  Esc Back".into(),
        Msg::ProviderPanelModelFormHint =>
            "Tab Next  ←→ Switch option  Space Toggle  Enter Save  Esc Back".into(),
        Msg::ProviderPanelEffortLevelsHint =>
            "Space Enable/disable level ([✓] on · [ ] off)  Tab Next  Esc Back".into(),
        Msg::SubagentToolUses { count } => {
            format!("{count} tool use{}", if count == 1 { "" } else { "s" }).into()
        }
        Msg::SubtaskPanelCounts { finished, total, running, pending } =>
            format!("{finished}/{total} finished · {running} running · {pending} pending").into(),
        Msg::SubagentStatusRunning => "running".into(),
        Msg::SubagentStatusDone => "Done".into(),
        Msg::SubagentStatusStopped => "Stopped".into(),
        Msg::SubagentStatusFailed => "Failed".into(),
        Msg::SubagentStatusWaiting => "waiting".into(),
        Msg::SubagentGroupFinished { kind, done, total, failed } =>
            format!("{kind} · {done}/{total} finished · {failed} failed").into(),
        Msg::SubagentGroupRunning { kind, running, total } =>
            format!("Running {running}/{total} {kind}…").into(),
        // ── Model picker ──
        Msg::ModelSwitched { provider, model } =>
            format!("  Switched to {provider} · {model} for this session\n").into(),
        Msg::ModelSwitchedAndDefault { provider, model } =>
            format!("  Switched to {provider} · {model}; set as default for new sessions\n").into(),

        // ── Session picker ──
        Msg::SessionLoadFailed { error } =>
            format!("load session failed: {error}").into(),
        Msg::SessionResumedLabel { name } =>
            format!("resumed: {name}").into(),
        Msg::SessionBusyForked { source_id, fork_id } =>
            format!(
                "The latest session ({source_id}) is active in another window. \
                 Created an independent fork ({fork_id}) from its last committed state."
            ).into(),

        // ── Todo panel ──
        Msg::TodoSourceHint => "Original guidance: /todo source".into(),
        Msg::TodoPanelTitle => "Todos".into(),
        Msg::TodoPanelCompleted { n } => format!("{n} completed").into(),
        Msg::TodoPanelMore { n } => format!("+{n} more…").into(),

        // ── Approval panel ──
        Msg::ApprovalAllowOnce => "Allow once".into(),
        Msg::ContextSummaryCount { count } => format!("Summarized {count} times").into(),
        Msg::ContextSummaryRecorded { count } => format!("Context summarized · #{count}").into(),
        Msg::ApprovalSaveProject => "Approve and save exact project rule".into(),
        Msg::ApprovalAlwaysAllow { tool } => format!("Always allow {tool} (this session)").into(),
        Msg::ApprovalAlwaysAllowFolder => {
            "Always allow writes to this folder (this session)".into()
        }
        Msg::ApprovalAlwaysAllowCommand => "Always allow this command (this session)".into(),
        Msg::ApprovalEditCommand => "Edit command".into(),
        Msg::ApprovalReviewCommand => "Review the edited command. Approval applies only to this run.".into(),
        Msg::ApprovalCommandReplaced => "The user edited the command. The original did not run. This result is for the replacement.".into(),
        Msg::ApprovalAllowAllBash => "Allow ALL Bash this session (incl. destructive)".into(),
        Msg::ApprovalDeny => "Deny".into(),
        Msg::ApprovalHint => "↑↓ select · Enter confirm · Esc cancel".into(),
        Msg::ApprovalExpandHint => "Tab expand/collapse full command".into(),
        Msg::ApprovalHeader { tool, detail } => {
            if detail.is_empty() {
                format!("Allow {tool}?").into()
            } else {
                format!("Allow {tool}({detail})?").into()
            }
        }
        Msg::CredentialApprovalNote => {
            "⚠ May send credentials or sensitive content to the model provider".into()
        }
        Msg::ToolDenied => "denied".into(),
        Msg::ToolBlockedBySecurityPolicy =>
            "Tool call blocked by security policy: credentials cannot be passed through generic shell arguments, temporary files, or environment variables".into(),
        Msg::PolicyRecoveryHeader => "Security decision required".into(),
        Msg::PolicyRecoveryQuestion => "The credential operation was blocked. What should {brand} do next?".into(),
        Msg::PolicyRecoveryComplete => "I completed it externally".into(),
        Msg::PolicyRecoveryCompleteDesc => "Acknowledge external completion without calling the model".into(),
        Msg::PolicyRecoverySkip => "Skip this step".into(),
        Msg::PolicyRecoverySkipDesc => "Skip the authenticated step and end recovery without calling the model".into(),
        Msg::PolicyRecoveryInstructions => "View safe instructions".into(),
        Msg::PolicyRecoveryInstructionsDesc => "Show fixed local guidance with placeholders only".into(),
        Msg::PolicyRecoveryEnd => "End task".into(),
        Msg::PolicyRecoveryEndDesc => "Close this intervention without calling the model".into(),
        Msg::PolicyRecoverySafeInstructions => "Safe manual path:\n  1. Open a separate terminal you control.\n  2. Use the service's documented login flow or a credential-aware typed tool.\n  3. Complete the authenticated operation there; do not paste the secret into {brand}.\n  4. Return here and choose ‘I completed it externally’.\n{brand} intentionally does not reconstruct or display the rejected command.".into(),
        Msg::PolicyRecoveryCompletedLocally => "External completion acknowledged. To avoid regenerating sensitive commands, recovery did not call the model; you may now submit a task that does not involve credentials.".into(),
        Msg::PolicyRecoverySkippedLocally => "The credential-dependent step was skipped. To avoid regenerating sensitive commands, recovery did not call the model; you may now submit another safe task.".into(),
        Msg::PolicyRecoverySubmitError => "Could not submit the security recovery decision. Please retry.".into(),

        Msg::CmdSwitchedAutoMode => "  Switched to auto mode (all tools auto-approved).\n".into(),
        Msg::CmdSwitchedAcceptEditsMode => {
            "  Switched to accept-edits mode (file edits auto-approved; bash still prompts).\n".into()
        }

        Msg::SessionTimeJustNow => "just now".into(),
        Msg::SessionTimeMinAgo { n } => format!("{n}m ago").into(),
        Msg::SessionTimeHourAgo { n } => format!("{n}h ago").into(),
        Msg::SessionTimeDayAgo { n } => format!("{n}d ago").into(),
        Msg::SessionTimeMonthAgo { n } => format!("{n}mo ago").into(),
        Msg::SessionMsgCount { count } =>
            format!("{count} msgs").into(),
        Msg::SessionNameEmpty =>
            "Session name cannot be empty".into(),
        Msg::SessionNameTooLong { max } =>
            format!("Session name too long (max {max} characters)").into(),
        Msg::SessionNameControlChars =>
            "Session name cannot contain control characters".into(),
        Msg::SessionListFailed { error } =>
            format!("list sessions failed: {error}").into(),
        Msg::SessionRenamed { old, new } =>
            format!("  Renamed: '{old}' -> '{new}'").into(),
        Msg::SessionSaveFailed { error } =>
            format!("Failed to save session: {error}. The name was not persisted.").into(),
        Msg::SessionNoneSelected =>
            "No session selected".into(),
        Msg::SessionPickerHint =>
            "↑↓ move · Enter open · Ctrl+D×2 delete · Type to search · Esc cancel".into(),
        Msg::DirectoryReviewRequired => "This folder is not trusted, so this step needs your approval. To trust it, enter /trust allow in the AtomCode terminal.".into(),
        Msg::ProjectCodeWarning { hooks, skills, rules } => format!("This project comes with {hooks} hooks, {skills} skills that run commands and {rules} allow rules that you have not authorized, so they are off. If you trust it, run `atomcode trust` and open a new session.").into(),
        Msg::InstructionsUnreadable { path } => format!("{path} is not UTF-8 text, so it is not used. Save it as UTF-8 and open a new session.").into(),
        Msg::SpecTooLargeForModel => "The pinned messages are too long for this model. Unpin some with /spec, or switch to a model with a larger context.".into(),
        Msg::RoleLeftOut { role, why } => format!("Team role `{role}` is not used because its file has a mistake: {why}").into(),
        Msg::RoleBuiltInUsed { why, role } => format!("{why} (the built-in `{role}` is used instead)").into(),
        Msg::RoleFileEmpty => "the file is empty".into(),
        Msg::RoleFileNoHeader { first } => format!("the first line has to be `---`; this file begins with `{first}`").into(),
        Msg::RoleHeaderNotClosed => "the settings at the top have no closing `---` line".into(),
        Msg::RolePersonaMissing => "nothing is written after the settings; describe the role there".into(),
        Msg::RolePermissionInvalid { value } => format!("permission must be explore or worker, not `{value}`").into(),
        Msg::RoleDifficultyInvalid { value } => format!("difficulty must be simple or hard, not `{value}`").into(),
        Msg::RoleEffortInvalid { levels, value } => format!("effort must be one of {levels}, not `{value}`").into(),
        Msg::RoleListDuplicate { key } => format!("duplicate `{key}` list (tools and allowed_tools are aliases)").into(),
        Msg::RoleListNotInline { key } => format!("`{key}` must be an inline list, such as []").into(),
        Msg::RolePermissionMissing => "`permission` is required: explore (looks, changes nothing) or worker (may edit files inside its scope)".into(),
        Msg::RoleDifficultyMissing => "`difficulty` is required: simple (the fast model) or hard (the strong one)".into(),
        Msg::RoleToolNotAllowed { permission, tool, allowed } => format!("a {permission} member may not have `{tool}`; tools can only narrow its permissions. Choose a granted read-only MCP query or one of: {allowed} (tell_parent and tell_sibling are provided automatically)").into(),
        Msg::TrustRuns => "runs:".into(),
        Msg::TrustPreauthorizes => "preauthorizes tools:".into(),
        Msg::TrustAllows => "allows without asking:".into(),
        Msg::TrustServer { name, runs } => format!("MCP server {name}: {runs}").into(),
        Msg::TrustServerEnv { names } => format!("environment: {names}").into(),
        Msg::TrustServerUnasked { tools } => format!("tools that skip approval: {tools}").into(),
        Msg::TrustServerUnaskedAll => "all of its tools skip approval".into(),
        Msg::TrustRemoved => "Authorization removed for".into(),
        Msg::TrustNothing => "Nothing was authorized for".into(),
        Msg::TrustNone => "No project hooks, skills, allow rules or MCP servers here need authorizing.".into(),
        Msg::TrustFiles => "Commands and permissions brought by".into(),
        Msg::TrustAuthorized => "authorized".into(),
        Msg::TrustNotAuthorized => "NOT authorized".into(),
        Msg::TrustAll => "Everything here is already authorized.".into(),
        Msg::TrustExplain => "These commands and MCP servers will run as you without further prompts and the allow rules will take effect. Authorization applies to exactly what is listed above. Changes to scripts they call are not checked.".into(),
        Msg::TrustNeedsTerminal => "not authorized: run this in a terminal, or pass --yes".into(),
        Msg::TrustConfirm => "Authorize? [y/N]".into(),
        Msg::TrustCancelled => "not authorized".into(),
        Msg::TrustGranted => "Authorized. Start a new session for it to take effect.".into(),
        Msg::AnsiTerminalRequired =>
            "This terminal cannot display the TUI. Use an ANSI-capable terminal such as Windows Terminal, or run with -p for headless mode.".into(),
        Msg::ClassicScreenRetired => "The classic screen no longer exists; the current one is used.".into(),
        Msg::PasswordPromptHint =>
            "🔒 A command is asking for a password · not shown, not kept · Enter send · Esc cancel".into(),
        Msg::SessionPickerTitle { n, total, project } =>
            format!("Resume session ({n}/{total} · {project})").into(),
        Msg::SessionPickerTitleBare =>
            "Resume session".into(),
        Msg::SessionPickerEmptyProject =>
            "(no sessions in this project yet)".into(),
        Msg::SessionPickerEmptyFilter =>
            "(no sessions match)".into(),
        Msg::SessionPickerEmptyFilterQuery { query } =>
            format!("(no sessions match \"{query}\" — Backspace to clear)").into(),
        Msg::SessionDeleted { name } =>
            format!("\"{name}\" deleted").into(),
        Msg::SessionDeleteConfirm { name } =>
            format!("Press Ctrl+D again to delete \"{name}\"").into(),
        Msg::SessionDeleteFailed { error } =>
            format!("Failed to delete session: {error}").into(),
        Msg::HarnessJournalTooLarge { max_bytes, max_mib } =>
            format!("Session JSONL exceeds the {max_bytes}-byte limit ({max_mib} MiB)").into(),
        Msg::HarnessJournalExpectedFile =>
            "Expected a regular file".into(),
        Msg::HarnessJournalExpectedDirectory =>
            "Expected a directory".into(),
        Msg::HarnessJournalChangedBeforeAppend =>
            "Session JSONL changed before append".into(),
        Msg::HarnessJournalRollbackFailed { error, rollback } =>
            format!("{error}. Failed to roll back the append: {rollback}").into(),
        Msg::HarnessJournalInUse =>
            "Session is in use".into(),
        Msg::HarnessJournalNativeConflict =>
            "Session ID also belongs to the native store".into(),
        Msg::HarnessJournalUnknownOwner =>
            "Cannot identify the harness journal".into(),
        Msg::HarnessJournalLegacyConflict =>
            "A legacy journal with the same session ID exists in the storage root".into(),
        Msg::SessionStoreDeleteUnsupported =>
            "This session store does not support deletion".into(),
        Msg::HarnessJournalWriteStopped { error } =>
            format!("{error}. Subsequent events for this session will not be saved").into(),
        Msg::HarnessJournalWriterStartFailed { error } =>
            format!("Failed to start the session journal writer: {error}").into(),
        Msg::HarnessJournalWriterTerminated =>
            "The session journal writer terminated unexpectedly".into(),
        Msg::HarnessJournalNewerFormat { version, supported } =>
            format!("Session format {version} is newer than this build supports ({supported})").into(),
        Msg::HarnessJournalInvalidHeader { error } =>
            format!("Invalid session header: {error}").into(),
        Msg::SessionRenameEditing { buffer } =>
            format!("> {buffer}_  [Enter: confirm, Esc: cancel]").into(),

        // ── Dir picker ──
        Msg::DirPickerTitle { n, total } =>
            format!("Change working directory ({n}/{total})").into(),
        Msg::DirPickerHint =>
            "↑↓ move · Tab complete · Enter open · Type to search/path · Esc cancel".into(),
        Msg::DirPickerEmptyPath { query } =>
            format!("No saved project matches \"{query}\" · Enter to open it as a path").into(),
        Msg::DirCurrent => "current".into(),
        Msg::DirNotExists { path } =>
            format!("directory no longer exists: {path}").into(),
        Msg::DirChanged { path } =>
            format!("  Changed to: {path}\n").into(),
        Msg::DirNotADirectory { path } =>
            format!("Not a directory: {path}").into(),

        // ── Language ──
        Msg::LanguageSwitched { label, locale } =>
            format!("  ✓ Language switched to {label} ({locale}).\n").into(),

        // ── Idle / onboarding hints ──
        Msg::IdleHintPrefix =>
            "type something, or press ".into(),
        Msg::IdleHintSlash => "/".into(),
        Msg::IdleHintSuffix =>
            " to browse commands".into(),
        Msg::IdleHintFull =>
            "type something, or press / to browse commands".into(),
        Msg::IdleHintProvider => "/provider".into(),
        Msg::IdleHintProviderSuffix =>
            "to add a custom model".into(),
        Msg::IdleHintProviderFull =>
            "/provider  to add a custom model".into(),
        Msg::IdleHintCodingplan => "/login".into(),
        Msg::IdleHintCodingplanSuffix =>
            "to claim a free token quota".into(),
        Msg::IdleHintCodingplanFull =>
            "/login  to claim a free token quota".into(),
        Msg::IdleHintWebui => "/webui".into(),
        Msg::IdleHintWebuiSuffix =>
            "open a synced session in the browser".into(),
        Msg::IdleHintWebuiFull =>
            "/webui  open a synced session in the browser".into(),

        // ── Welcome screen tips ──
        Msg::TuiKeysHintNoMouse => "keys: reasoning ctrl-o · tool output ctrl-t · wheel or Fn+Up/Down to scroll · Up/Down history · /raw select across screens · every key: /keys".into(),
        Msg::TuiKeysHint => "keys: reasoning ctrl-o · tool output ctrl-t · ctrl-g hands the mouse to the terminal and back · every key: /keys".into(),
        Msg::WelcomeTipsHeading => "Tips for getting started".into(),
        Msg::WelcomeTipLogin => "claim a free token quota".into(),
        Msg::WelcomeTipProvider => "add a custom model".into(),
        Msg::WelcomeTipModel => "set the default model".into(),
        Msg::WelcomeTipResume => "resume your last session".into(),
        Msg::WelcomeTipSetup => "one-shot recommended setup".into(),
        Msg::WelcomeTipSkills => "browse available skills".into(),
        Msg::WelcomeTipPlugin => "install skill/command plugins".into(),
        Msg::WelcomeTipWebui => "open a synced session in the browser".into(),
        Msg::WelcomeTipMcp => "connect MCP tools".into(),
        Msg::WelcomeTipPlan => "read-only planning mode".into(),
        Msg::WelcomeTipSession => "manage & switch sessions".into(),
        Msg::WelcomeTipLoop => "run a prompt on a recurring loop".into(),
        Msg::WelcomeTipGoal => "set a goal for the session".into(),
        Msg::WelcomeTipInit => "scan the codebase into AGENTS.md".into(),
        Msg::WelcomeTipLanguage => "switch the UI language".into(),
        Msg::WelcomeTipUsage => "view token usage & quota".into(),
        Msg::ErrorDataDirElsewhere { how } => format!("Or keep the data somewhere you can write: {how}").into(),
        Msg::WelcomeTipCompact => "compact the conversation to free context".into(),
        Msg::WelcomeTipEffort => "set how hard the model thinks".into(),
        Msg::WelcomeTipAuto => "auto-approve eligible tool calls".into(),
        Msg::WelcomeTipOpenrouter => "use free OpenRouter models".into(),
        Msg::WelcomeTipReview => "review the current changes".into(),
        Msg::WelcomeTipBg => "run sessions in the background".into(),
        Msg::WelcomeTipContext => "see what fills the context".into(),
        Msg::WelcomeTipMemory => "see what is remembered".into(),
        Msg::WelcomeTipRemember => "save a fact to memory".into(),
        Msg::WelcomeTipRename => "rename this session".into(),
        Msg::WelcomeTipHelp => "list every command".into(),

        // ── Slash commands ──
        Msg::CmdSwitchedPlanMode =>
            "  Switched to Plan mode (read-only exploration).\n".into(),
        Msg::CmdSwitchedBuildMode =>
            "  Switched to Build mode (full execution).\n".into(),
        Msg::CmdNewSession =>
            "  New session started.\n".into(),
        Msg::CmdSessionTransitionPending =>
            "  Runtime is reconfiguring; your input is preserved until it is ready.\n".into(),
        Msg::CmdSessionTransitionFailed { error } =>
            format!("Session switch failed; the previous session is still active: {error}").into(),
        Msg::CmdCapabilityReloadFailed { error } =>
            format!("Runtime capability reload failed; the previous runtime is still active: {error}").into(),
        Msg::CmdNoProviders =>
            "  No providers configured.\n".into(),
        Msg::CmdSessionListLoading =>
            "  Loading sessions…\n".into(),
        Msg::CmdNoSessions =>
            "  No previous sessions found. Start a conversation first.\n".into(),
        Msg::CmdUnknownCommand { name } =>
            format!("Unknown command: /{name}").into(),
        Msg::CmdCustomArgRequired { name } =>
            format!("/{name} requires an argument. Usage: /{name} <your-input>").into(),
        Msg::CmdLoginFailed { error } =>
            format!("login failed: {error}").into(),
        Msg::CmdLogoutDone =>
            "  Signed out of AtomGit. Permissions refreshed.\n".into(),
        Msg::CmdLogoutFailed { error } =>
            format!("logout failed: {error}").into(),
        Msg::CmdWhoamiNotSignedIn =>
            "  Not signed in. Use /login to authenticate.\n".into(),
        Msg::CmdReloadDone { provider, model } =>
            format!("  Config reloaded. Active: {provider} · {model}\n").into(),
        Msg::CmdReloadFailed { error } =>
            format!("reload failed: {error} (kept previous config)").into(),
        Msg::CmdUndoNotSupported =>
            "  Undo is not yet supported.\n".into(),
        Msg::CmdUndoDone { target, last } =>
            format!("  ↩ Rolled back to before turn {target} (removed turns {target}–{last}). Your prompt is back in the input box.\n").into(),
        Msg::CmdUndoDiskWarning =>
            "  ⚠ Only conversation memory was rolled back — files on disk were NOT restored. Use /diff to review.\n".into(),
        Msg::CmdUndoNoTurns =>
            "  Nothing to undo (no prompts yet).\n".into(),
        Msg::CmdUndoOutOfRange { requested, available } =>
            format!("  Invalid turn {requested} (conversation has {available} turn(s)).\n").into(),
        Msg::CmdUndoBusy =>
            "  Can't undo while the agent is working — press Esc to cancel first.\n".into(),
        Msg::CmdRewindBusy =>
            "  Can't rewind while the agent is working — press Esc to cancel first.\n".into(),
        Msg::CmdRewindUnavailable => "Rewind is unavailable".into(),
        Msg::CmdUndoBadArg =>
            "  Usage: /undo  or  /undo N  (N = turn number).\n".into(),
        Msg::CmdNoChanges =>
            "  (no changes)\n".into(),
        Msg::CmdDiffTruncated =>
            "  … diff output truncated\n".into(),
        Msg::CmdCheckingUpdate =>
            "  Checking for updates...\n".into(),
        Msg::CmdNoActiveProvider =>
            "No active provider configured. Use /provider to add one.".into(),
        Msg::CmdProviderUnavailable =>
            "Provider is unavailable. Use /login to sign in or /provider to configure one.".into(),
        Msg::CmdProviderUnsupportedBuild =>
            "This build cannot access the AtomGit gateway. Install an official build or use /provider to switch providers.".into(),
        Msg::CmdProviderReloading =>
            "Provider/model is switching. Send after the switch completes.".into(),
        Msg::SubmitHeldUntilProviderReady =>
            "  ↳ provider not ready yet — message queued, will send automatically once ready\n".into(),
        Msg::SubmitHeldUntilLogin =>
            "  ↳ not signed in — message queued; run /login and it will send automatically\n".into(),

        // ── Approval prompt ──
        Msg::ApprovalPromptAlt { tool, detail } =>
            format!("Allow {}({})? [Y]es=Enter / [N]o / [A]lways", tool, detail).into(),
        Msg::ApprovalWaitingLabel =>
            "▶ Waiting for approval: ".into(),
        Msg::ApprovalAllow => " Allow  ".into(),
        Msg::ApprovalAlways => " Always  ".into(),

        // ── Cancelled / Error prefix ──
        Msg::Cancelled => "(cancelled)".into(),
        Msg::ErrorPrefix { msg } =>
            format!("[Error: {msg}]").into(),

        // ── Upgrade ──
        Msg::InterruptedTasks { count } =>
            format!("Tasks cut off when AtomCode last exited: {count}. Use /resume to continue.").into(),
        Msg::UpgradeSuccess { from, to } =>
            format!("  ✓ Upgraded {} → {}\n", from, to).into(),
        Msg::UpgradeManifestFetched { version } =>
            format!("  Latest version: {}\n", version).into(),
        Msg::UpgradeDownloading { pct, bytes, total } =>
            format!("  Downloading {}% ({} / {} bytes)\n", pct, bytes, total).into(),
        Msg::UpgradeVerifying =>
            "  Verifying SHA256\n".into(),
        Msg::UpgradeReplacing =>
            "  Replacing binary\n".into(),
        Msg::UpgradeDone { version, backup } =>
            format!("\n✓ Upgraded to {} (previous version kept at {})\n  Restarting new version...\n", version, backup).into(),
        Msg::UpgradeAlreadyLatest { current, latest } =>
            format!(
                "  ✓ Already on the latest version. already on {} (latest is {}). Pass --force to reinstall.\n",
                current, latest
            ).into(),
        Msg::UpgradeFailed { error } =>
            format!("Upgrade failed: {}", error).into(),
        Msg::UpgradeManifestConnectionFailed =>
            "Unable to connect to the update server. The upgrade hasn't started. Check your network or proxy settings and try again.".into(),
        Msg::UpgradeRolledBack { exe, backup } =>
            format!("\n✓ Rolled back. Current binary: {}; other version saved at {}\n  Restarting rolled-back version...\n", exe, backup).into(),
        Msg::RollbackUpdatesPaused =>
            "Automatic updates are off, so the next launch will not upgrade you again. To go back to the newer version, run `atomcode upgrade` (or /upgrade in the UI); that turns automatic updates back on.".into(),
        Msg::RollbackUpdatesNotPaused { error } =>
            format!("Rolled back, but automatic updates could not be turned off ({error}); the next launch may upgrade again. Set auto_update = false in the config file.").into(),
        Msg::RollbackSessionsNote =>
            "Sessions the newer version wrote may not open in this one (the list marks them \"needs a newer version\"); they open again after upgrading.".into(),
        Msg::UpgradeUpdatesResumed =>
            "Automatic updates, turned off by a rollback, are back on.".into(),
        Msg::UpgradeUpdatesNotResumed { error } =>
            format!("Upgraded, but automatic updates could not be turned back on ({error}). Set auto_update = true in the config file if you want them.").into(),
        Msg::UpgradeOptLatest => "Upgrade to the latest version".into(),
        Msg::UpgradeOptForce => "Reinstall the latest version".into(),
        Msg::UpgradeOptRollback => "Roll back to the previous version".into(),

        // ── /config ──
        Msg::ConfigProviderLabel { provider, path } =>
            format!("  Provider: {}\n  Config: {}\n\n", provider, path).into(),

        // ── /cost ──
        Msg::CostTokenReport { prompt, completion, cached, cache_rate, total } =>
            format!(
                "  Prompt tokens:     {}\n  Completion tokens: {}\n  Cached tokens:     {} ({}% hit rate)\n  Total tokens:      {}\n",
                prompt, completion, cached, cache_rate, total
            ).into(),
        Msg::CostUnattributed { tokens } =>
            format!("Unattributed legacy usage\n  Total tokens:      {}", tokens).into(),

        // ── /think ──
        Msg::ThinkStatus { status, budget, provider } =>
            format!(
                "  Extended thinking: {}\n  Budget: {} tokens\n  Provider: {}\n\n  Usage: /think on | off | budget <N>\n",
                status, budget, provider
            ).into(),
        Msg::ThinkEnabled { budget } =>
            format!("  Extended thinking enabled (budget: {} tokens).\n", budget).into(),
        Msg::ThinkDisabled =>
            "  Extended thinking disabled.\n".into(),
        Msg::ThinkBudgetSet { n } =>
            format!("  Thinking budget set to {} tokens.\n", n).into(),
        Msg::ThinkBudgetTooSmall { n } =>
            format!("Budget must be >= 1024 (got {})", n).into(),
        Msg::ThinkBudgetUsage =>
            "Usage: /think budget <number>".into(),
        Msg::ThinkUsage =>
            "  Usage: /think [on | off | budget <N>]\n".into(),

        // ── /remember, /forget ──
        Msg::RememberUsage =>
            "Usage: /remember <fact to remember>  (--global for global scope)".into(),
        Msg::ForgetUsage =>
            "Usage: /forget <keyword>".into(),

        // ── /background ──
        Msg::BackgroundUsage =>
            "  Usage: /background <task description>\n".into(),

        // ── /init ──
        Msg::InitKickoff =>
            "  Analyzing the project and generating AGENTS.md…\n".into(),

        // ── /cd ──
        Msg::CdWorkingDir { cwd } =>
            format!("  Working directory: {}\n  No recent projects. Use `/cd <path>` to switch.\n", cwd).into(),

        // ── /diff ──
        Msg::DiffFailed { error } =>
            format!("git diff failed: {}", error).into(),

        // ── /upgrade ──
        Msg::InstalledBinaryChangedHint => "This window runs the old version · restart to apply".into(),
        Msg::InstalledBinaryChanged => "This window still runs the old version. Exit normally and use the session resume command shown on exit to start the updated version.".into(),
        Msg::UpgradeRestartPending =>
            "The new version is already installed; there is no need to upgrade again. Quit (/quit) and start atomcode again to use it.".into(),
        Msg::UpgradeUnknownArg { arg } =>
            format!("unknown /upgrade argument: {}\n  usage: /upgrade [rollback|--force]", arg).into(),

        // ── /skills ──
        Msg::SkillsNone =>
            "  No user-invocable skills loaded.\n".into(),
        Msg::SkillsAvailable =>
            "  Available skills:\n".into(),
        Msg::SkillUnknown { name } =>
            format!("Unknown skill: {} (try /skills to list)", name).into(),
        Msg::SkillsLoaded { names } =>
            format!("  Loaded skills: {}\n", names).into(),

        // ── /mcp ──
        Msg::McpReloading { count } =>
            format!("  Reloading MCP servers... ({} configured)\n", count).into(),
        Msg::McpConnecting =>
            "  Connecting:\n".into(),
        Msg::McpConnectingServer { name } =>
            format!("    - {}  connecting...\n", name).into(),
        Msg::McpNoServersConfigured =>
            "  No MCP servers configured.\n".into(),
        Msg::McpClearedReconnecting =>
            "  MCP reloaded: the old tools are off and the servers are connecting in the background; /mcp shows where each stands.\n".into(),
        Msg::McpClearedNoServers =>
            "  MCP reloaded: the old tools are off; no servers are configured.\n".into(),
        Msg::McpUnknownSubcommand { what } =>
            format!("  `/mcp {what}` is not one of them; /mcp help lists them all.\n").into(),
        Msg::McpToolsOf { server } => format!("  {server}'s tools:\n").into(),
        Msg::McpServerNoTools { server, status } =>
            format!("  {server} mounted no tools (state: {status})\n").into(),
        Msg::McpStatusConnecting => "connecting".into(),
        Msg::McpStatusConnected => "connected".into(),
        Msg::McpStatusBlockedUntrusted => "not trusted yet, so not started".into(),
        Msg::McpStatusFailed { error } => format!("failed: {error}").into(),
        Msg::McpStatusDisconnected => "disconnected".into(),
        Msg::McpToolsUsage =>
            "  Usage: /mcp tools <server>\n  Example: /mcp tools filesystem\n".into(),
        Msg::McpServersHeader =>
            "  MCP Servers:\n".into(),
        Msg::McpUnknownServer { name, available } =>
            format!("  no MCP server named '{name}' — available: {available}\n").into(),
        Msg::McpHelp =>
            "  /mcp usage:\n    \
             /mcp                 list configured MCP servers and status\n    \
             /mcp tools <server>  list a server's tools\n    \
             /mcp reload          reload MCP configuration\n    \
             /mcp trust           trust this project's MCP servers\n    \
             /mcp untrust         untrust this project's MCP servers\n    \
             /mcp login <server>  OAuth-login to a remote server\n    \
             /mcp logout <server> log out of OAuth\n    \
             /mcp help            show this help\n".into(),
        Msg::McpBlockedTrustHint { count } =>
            format!(
                "  {count} project MCP server(s) not trusted yet, so not started.\n  Run /mcp trust to trust and start them.\n"
            ).into(),
        Msg::McpReloadFailed { error } =>
            format!("mcp reload failed: failed to load .mcp.json / $ATOMCODE_HOME/mcp.json: {:#}", error).into(),
        // /mcp login / logout
        Msg::McpOAuthLoginUsage =>
            "  Usage: /mcp login <server>\n  Example: /mcp login github\n".into(),
        Msg::McpOAuthLogoutUsage =>
            "  Usage: /mcp logout <server>\n  Example: /mcp logout github\n".into(),
        Msg::McpOAuthLoadConfigFailed { error } =>
            format!("  MCP OAuth login failed to load config: {error}\n").into(),
        Msg::McpOAuthStarting { server } =>
            format!("  Starting MCP OAuth for '{server}' in your browser...\n").into(),
        Msg::McpOAuthSaved { provider, server } =>
            format!("  Saved {provider} OAuth token for MCP server '{server}'. Reloading MCP capabilities.\n").into(),
        Msg::McpOAuthFailed { error } =>
            format!("  MCP OAuth failed: {error}\n").into(),
        Msg::McpOAuthTokenRemoved { server } =>
            format!("  Removed saved OAuth token for MCP server '{server}'.\n").into(),
        Msg::McpOAuthNoToken { server } =>
            format!("  No saved OAuth token found for MCP server '{server}'.\n").into(),
        Msg::McpOAuthLogoutFailed { error } =>
            format!("  MCP OAuth logout failed: {error}\n").into(),
        Msg::McpProjectTrusted =>
            "  Project trusted — reloading MCP servers.\n".into(),
        Msg::McpProjectUntrusted =>
            "  Project trust revoked.\n".into(),
        Msg::McpProjectNotTrusted =>
            "  This project was not trusted.\n".into(),
        Msg::LspServerStarted { name, ext } =>
            format!("✓ LSP server '{name}' started for .{ext}").into(),
        Msg::LspServerFailed { name, ext, error } =>
            format!("× LSP server '{name}' for .{ext} failed: {error}").into(),

        // ── /worktree ──
        Msg::WorktreeUsage =>
            "  Usage:\n    /worktree create <branch> [base]  Create worktree and switch\n    /worktree list                     List all worktrees\n    /worktree done                     Switch back to original directory\n    /worktree cleanup <branch>         Clean up worktree\n".into(),
        Msg::WorktreeCreateUsage =>
            "  Usage: /worktree create <branch> [base]\n  Example: /worktree create fix-bug main\n".into(),
        Msg::WorktreeCreated { branch, base, path } =>
            format!("  ✓ Worktree created\n    Branch: {} (based on {})\n    Path: {}\n    Working directory switched\n", branch, base, path).into(),
        Msg::WorktreeCreateFailed { error } =>
            format!("worktree create failed: {}", error).into(),
        Msg::WorktreeNoActive =>
            "  No active worktrees.\n".into(),
        Msg::WorktreeListFailed { error } =>
            format!("worktree list failed: {}", error).into(),
        Msg::WorktreeActiveHeader =>
            "  Active worktrees:\n".into(),
        Msg::WorktreeHasChanges => "(has changes)".into(),
        Msg::WorktreeClean => "(clean)".into(),
        Msg::WorktreeCurrent => " ← current".into(),
        Msg::WorktreeDoneBack { path } =>
            format!("  ✓ Switched back to: {}\n", path).into(),
        Msg::WorktreeDoneMergeHint { branch } =>
            format!("  Hint: use 'git merge {}' or create a PR to merge into main branch\n", branch).into(),
        Msg::WorktreeNoSession =>
            "  No active worktree session. Use /worktree create first.\n".into(),
        Msg::WorktreeCleanupUsage =>
            "  Usage: /worktree cleanup <branch> [--force]\n".into(),
        Msg::WorktreeCleaned { branch } =>
            format!("  ✓ Worktree '{}' cleaned up\n", branch).into(),
        Msg::WorktreeCleanedSwitched { path } =>
            format!("  Switched back to: {}\n", path).into(),
        Msg::WorktreeCleanupUncommitted { branch } =>
            format!("  ⚠ Worktree '{}' has uncommitted changes.\n  Use /worktree cleanup {} --force to force cleanup\n", branch, branch).into(),
        Msg::WorktreeCleanupFailed { error } =>
            format!("worktree cleanup failed: {}", error).into(),

        // ── /help commands (custom) ──
        Msg::HelpCustomCommandsHeader =>
            "  Custom commands:\n".into(),
        Msg::HelpCustomNone =>
            "    (none)\n\n".into(),
        Msg::HelpCustomCreateHint =>
            "  Create: {user_dir}/commands/<name>.md or {project_dir}/commands/<name>.md\n".into(),
        Msg::HelpSourceGlobal => "global".into(),
        Msg::HelpSourceProject => "project".into(),

        // ── /setup ──
        Msg::SetupHeader { installed, skipped, failed, duration_ms } =>
            format!("\n✅ Setup complete — {} installed, {} skipped, {} failed  · {}ms\n\n", installed, skipped, failed, duration_ms).into(),
        Msg::SetupInstalledLabel =>
            "Installed:\n".into(),
        Msg::SetupSkippedLabel =>
            "\nSkipped:\n".into(),
        Msg::SetupFailedLabel =>
            "\nFailed:\n".into(),
        Msg::SetupInstalledRow { kind, slug, path } =>
            format!("  ✓ {}:{} → {}\n", kind, slug, path).into(),
        Msg::SetupSkippedRow { kind, slug, reason } =>
            format!("  - {}:{} ({:?})\n", kind, slug, reason).into(),
        Msg::SetupFailedRow { kind, slug, error } =>
            format!("  × {}:{} — {}\n", kind, slug, error).into(),
        Msg::CmdSetupTip =>
            // No leading emoji: U+1F4A1 has terminal/font-dependent display
            // width (1 vs 2 cells), which desynced this line's cell layout
            // on some terminals (garbled "TTip:RRun…" over SSH). ASCII-only
            // prefix keeps the width unambiguous.
            "Tip: Run \x1b[1;96m/setup\x1b[0m to auto-configure hooks, skills, and MCP for this project.".into(),
        Msg::CmdSetupRunning =>
            "Running atomcode setup...".into(),
        Msg::CmdSetupSkillsReloaded { count } =>
            format!("  🔄 Skills reloaded — {} available", count).into(),
        Msg::CmdSetupError { error } =>
            format!("setup error: {error}").into(),
        Msg::CmdSetupRunningSkill =>
            "  🚀 Running setup skill — analyzing project and generating recommendations...".into(),
        Msg::CmdSetupSkillMissing =>
            "setup skill not found — try running /setup again to reinstall".into(),

        // ── /plugin ──
        Msg::PluginUsage =>
            "usage: /plugin [marketplace add|remove|update|list | install <p>@<m> | uninstall <p>@<m> | reload | list]".into(),
        Msg::PluginMarketplaceUsage =>
            "usage: /plugin marketplace [add|remove|update|list] <args>".into(),
        Msg::PluginInstallUsage =>
            "usage: /plugin install <plugin> or <plugin>@<marketplace>".into(),
        Msg::PluginInstallNotFound { plugin } =>
            format!("plugin `{plugin}` not found in any marketplace. Use /plugin marketplace list to see registered marketplaces.").into(),
        Msg::PluginInstallAmbiguous { plugin } =>
            format!("plugin `{plugin}` exists in multiple marketplaces, please specify one:").into(),
        Msg::PluginUninstallUsage =>
            "usage: /plugin uninstall <plugin> or <plugin>@<marketplace>".into(),
        Msg::PluginUninstallNotFound { plugin } =>
            format!("plugin `{plugin}` is not installed. Use /plugin list to see installed plugins.").into(),
        Msg::PluginUninstallAmbiguous { plugin } =>
            format!("plugin `{plugin}` is installed from multiple marketplaces, please specify:\n").into(),
        Msg::PluginNoMarketplaces =>
            "no marketplaces registered".into(),
        Msg::PluginMarketplacesHeader =>
            "registered marketplaces:".into(),
        Msg::PluginNoInstalled =>
            "no installed plugins".into(),
        Msg::PluginInstalledHeader =>
            "installed plugins:".into(),
        Msg::PluginMarketplaceCloning { url } =>
            format!("cloning marketplace from {url}…").into(),
        Msg::PluginMarketplaceRemoved { name } =>
            format!("marketplace `{name}` removed").into(),
        Msg::PluginMarketplaceRemoveFailed { error } =>
            format!("remove marketplace: {error}").into(),
        Msg::PluginMarketplaceUpdating { name } =>
            format!("updating marketplace `{name}`…").into(),
        Msg::PluginMarketplaceListFailed { error } =>
            format!("list marketplaces: {error}").into(),
        Msg::PluginAutoUpdateSkipped { detail } =>
            format!("Marketplace sync skipped (chat unaffected): {detail}").into(),
        Msg::OfflineModeActive =>
            "Offline mode: web tools, telemetry, and auto-update are disabled.".into(),
        Msg::PluginHooksUntrusted { count, names: _ } => format!("{count} plugins have hooks you have not authorized, so they do not run. Review them with /plugin.").into(),
        Msg::PluginHooksIncompatible { count } => format!("{count} plugins have hooks this version cannot run. See why with `atomcode hooks list`.").into(),
        Msg::PluginInstalling { plugin, marketplace } =>
            format!("installing `{plugin}@{marketplace}`…").into(),
        Msg::PluginInstallingByName { plugin } =>
            format!("installing `{plugin}`…").into(),
        Msg::PluginAlreadyInstalled { id } =>
            format!("  plugin `{id}` is already installed.\n  PS: To reinstall, first run `/plugin uninstall {id}` then `/plugin install {id}`\n").into(),
        Msg::PluginMgrBrowse => "Browse & install".into(),
        Msg::PluginMgrAdd => "Add marketplace…".into(),
        Msg::PluginMgrRemove => "Remove marketplace…".into(),
        Msg::PluginMgrInstalled { count } => format!("Installed ({count})").into(),
        Msg::PluginMgrInstalledMark => "✓ installed".into(),
        Msg::PluginMgrInstalledStatus => "installed".into(),
        Msg::PluginMgrInstallableStatus => "can be installed".into(),
        Msg::PluginMgrInstallingStatus => "installing".into(),
        Msg::PluginMgrUpdatingStatus => "updating".into(),
        Msg::PluginMgrHintNav => "↑/↓ select · Enter open · esc back".into(),
        Msg::PluginMgrHintToggle => "Enter install/uninstall · esc back".into(),
        Msg::PluginMgrHintRemove => "Enter remove · esc back".into(),
        Msg::PluginMgrHintUninstall => "Enter uninstall · esc back".into(),
        Msg::PluginMgrHintUrl => "Enter to add · Esc to cancel".into(),
Msg::PluginMgrHintPending => "Installing, please wait… · esc back".into(),
Msg::PluginMgrHintUpdating => "Updating, please wait… · esc back".into(),
Msg::PluginMgrInstallingLabel => "Installing…".into(),
        Msg::PluginMgrEmptyMarketplaces => "No marketplaces. Pick “Add marketplace…” · esc back".into(),
        Msg::PluginMgrEmptyPlugins => "No plugins in this marketplace · esc back".into(),
        Msg::PluginMgrEmptyInstalled => "No plugins installed · esc back".into(),
        Msg::PluginMgrCloning => "Cloning marketplace…".into(),
        Msg::PluginMgrInstalling { plugin } => format!("Installing {plugin}…").into(),
        Msg::PluginMgrUpdating { plugin } => format!("Updating {plugin}…").into(),
        Msg::PluginMgrEscToCancel => "Esc to cancel".into(),
        Msg::PluginMgrRemoveMarketplaceTitle => "  ◆ Remove Marketplace".into(),
        Msg::PluginMgrRemoveMarketplacePrompt { name } => format!("  \x1b[33mAre you sure you want to remove marketplace '{name}'?\x1b[39m").into(),
        Msg::PluginMgrRemoveMarketplaceYes => "Yes, remove".into(),
        Msg::PluginMgrRemoveMarketplaceNo => "No, keep".into(),
        Msg::PluginMgrRemoveMarketplaceHint => "↑/↓ select · Enter confirm · esc cancel".into(),
        Msg::PluginScopeUser => "Install for you (user scope)".into(),
        Msg::PluginScopeUserDesc => "{user_dir}/plugins — all projects".into(),
        Msg::PluginScopeProject => "Install for all collaborators (project scope)".into(),
        Msg::PluginScopeProjectDesc => "{project_dir}/plugins — shared via git".into(),
        Msg::PluginScopeLocal => "Install for you, in this repo only (local scope)".into(),
        Msg::PluginScopeLocalDesc => "{project_dir}/plugins/local — not committed".into(),
        Msg::PluginScopeHint => "↑↓ Select scope · Enter confirm · Esc back".into(),
        Msg::PluginScopeUserShort => "user".into(),
        Msg::PluginScopeProjectShort => "project".into(),
        Msg::PluginScopeLocalShort => "local".into(),
        Msg::PluginActionUninstall => "Uninstall".into(),
        Msg::PluginActionUninstallDesc => "Uninstall all components and settings".into(),
        Msg::PluginActionUpdate => "Update".into(),
        Msg::PluginActionUpdateDesc => "Reinstall / Upgrade to latest version".into(),
        Msg::PluginActionDisable => "Disable".into(),
        Msg::PluginActionDisableDesc => "Temporarily disable this plugin".into(),
        Msg::PluginActionBack => "Back to parent".into(),
        Msg::PluginActionBackDesc => "Return to the installed list".into(),
        Msg::PluginUninstalled { plugin, marketplace } =>
            format!("uninstalled `{plugin}@{marketplace}`").into(),
        Msg::PluginUninstallFailed { error } =>
            format!("uninstall: {error}").into(),
        Msg::PluginListFailed { error } =>
            format!("list plugins: {error}").into(),
        Msg::PluginReloadDone { skills, warnings } =>
            format!("Plugins reloaded: {skills} skill(s), {warnings} warning(s)").into(),
        Msg::PluginGitNotFound =>
            "💡 git is not installed or not on PATH. Plugin marketplace auto-install and auto-update are disabled. Install git (e.g. `xcode-select --install` on macOS, `sudo apt install git` on Ubuntu) and restart {brand}.".into(),
        Msg::PluginMarketplaceAdded { name, commit, count, plugins } =>
            format!(
                "✓ marketplace `{name}` added at {commit} ({count} plugins)\n  \
                 Plugins: {plugins} — run /plugin install <plugin>@{name} to install before using its commands"
            ).into(),
        Msg::PluginMarketplaceUpdated { name, commit } =>
            format!("✓ marketplace `{name}` updated to {commit}").into(),
        Msg::PluginInstallDone { plugin, marketplace: _, loaded, skipped, show_details_hint } => {
            format!("  ⎿  ✓ Installed {plugin} — {}", plugin_reload_summary(loaded, skipped, show_details_hint)).into()
        }
        Msg::PluginUpdateDone { plugin, marketplace: _, loaded, skipped, show_details_hint } => {
            format!("  ⎿  ✓ Updated {plugin} — {}", plugin_reload_summary(loaded, skipped, show_details_hint)).into()
        }
        Msg::SetupAutoReloaded { skills, warnings } =>
            format!("✓ Setup complete, auto-reloaded: {skills} skill(s), {warnings} warning(s)").into(),

        // ── Command descriptions ──
        Msg::CmdDescWebui => "Launch the browser webui (subcommands: stop, lan, --host <addr>)".into(),
Msg::CmdDescSetup =>
"Scan project, install seeds, and run setup skill [hooks|mcp|skills|all]".into(),
        Msg::CmdDescResume => "Resume a previous session".into(),
        Msg::CmdDescRename => "Rename current session".into(),
        Msg::CmdDescLogin => "Sign in with {oauth} and claim CodingPlan models".into(),
        Msg::CmdDescLogout => "Sign out".into(),
        Msg::CmdDescWhoami => "Show current logged-in user".into(),
        Msg::CmdDescModel =>
            "Set the default provider / model and switch this session".into(),
        Msg::CmdDescProvider =>
            "Manage providers (add / edit / delete / set global default)".into(),
        Msg::CmdDescStatus => "Show session status".into(),
        Msg::CmdDescConfig => "Show config path".into(),
        Msg::CmdDescReload => "Reload $ATOMCODE_HOME/config.toml from disk".into(),
        Msg::CmdDescCd => "Change working directory and start a new session".into(),
Msg::CmdDescInit => "Analyze the project and generate AGENTS.md".into(),
Msg::CmdDescBg => "Background sessions: /bg, /bg list, /bg <N>, /bg drop <N>".into(),
Msg::CmdDescBackground => "Run a one-shot task in an isolated background context (read-only-ish tool subset)".into(),
        Msg::CmdDescDiff => "Show git diff".into(),
        Msg::CmdDescClear => "Start a new conversation (clears context + screen)".into(),
        Msg::CmdDescSession => "Start a new session (clears conversation)".into(),
        Msg::CmdDescCost => "Show session token usage".into(),
        Msg::WebuiServerStopped => "The webui server stopped; exiting.".into(),
        Msg::CmdDescUsage => "Show CodingPlan usage (tabs: current / overview / models)".into(),
        Msg::CmdDescContext => "Show context budget breakdown".into(),
        Msg::CmdDescWorklog => "Daily work recap across all projects (/worklog [today|yesterday|M/D])".into(),
        Msg::CmdDescCompact => "Compact conversation history".into(),
        Msg::CmdDescRemember => "Save a fact to memory (/remember --global for global)".into(),
        Msg::CmdDescForget => "Remove matching memories".into(),
        Msg::CmdDescMemory => "Show all saved memories".into(),
        Msg::CmdDescMcp => "Show MCP server status (subcommands: reload, tools, login, logout, trust, untrust)".into(),
        Msg::CmdDescUndo => "Undo: roll conversation memory back a turn (/undo or /undo N)".into(),
        Msg::CmdDescRewind => "Rewind: restore the conversation to an earlier checkpoint".into(),
        Msg::CmdDescWorktree => "Git worktree isolation (create/list/done/cleanup)".into(),
        Msg::CmdDescUpgrade => "Upgrade atomcode to latest (subcommand: rollback)".into(),
        Msg::CmdDescPlan => "Switch to Plan mode (read-only exploration)".into(),
        Msg::CmdDescBuild => "Switch to Build mode (full execution)".into(),
        Msg::CmdDescAuto => "Switch to Auto mode (auto-approve all tools)".into(),
        Msg::CmdDescThink => "Extended thinking control (on/off/budget N)".into(),
        Msg::CmdDescEffort => "Model reasoning effort control (low / medium / high / xhigh / max / auto)".into(),
        Msg::CmdDescHelp => "Show this help".into(),
        Msg::CmdDescKeys => "Show keyboard shortcuts".into(),
        Msg::CmdDescLanguage => "Switch display language".into(),
        Msg::CmdDescQuit => "Exit {brand}".into(),
        Msg::CmdDescSkills => "Browse loaded skills".into(),
        Msg::CmdDescPlugin => "Plugin marketplace (subcommands: marketplace, install, uninstall, reload, list)".into(),
        Msg::CmdDescPaste => "Attach an image from the clipboard (Windows fallback for Ctrl+V)".into(),
        Msg::CmdDescCopy => "Copy a code block, or the full reply with /copy msg (/copy, /copy N, /copy all, /copy msg)".into(),
        Msg::CopyOk { lines, chars } => format!("Copied code block to clipboard ({lines} lines, {chars} chars)").into(),
        Msg::CopyOkMsg { lines, chars } => format!("Copied reply to clipboard ({lines} lines, {chars} chars)").into(),
        Msg::CopyNoCodeBlock => "No code block in the last reply — use /copy msg to copy the whole reply".into(),
        Msg::CopyMsgEmpty => "The last reply is empty — nothing to copy".into(),
        Msg::CopyBadIndex { count } => format!("No such code block — the last reply has {count} (use /copy N, 1..={count})").into(),
        Msg::CopyFailed => "Clipboard unavailable — could not copy".into(),
        Msg::CmdDescSave => "Save the current conversation to a markdown file (/save, /save [filename])".into(),
        Msg::SaveOk { path } => format!("Conversation saved to {path}").into(),
        Msg::SaveEmpty => "No conversation to export yet".into(),
        Msg::SaveIoError { error } => format!("Failed to save conversation: {error}").into(),
        Msg::SaveInvalidPath { path } => format!("Invalid path — directory does not exist: {path}").into(),
        Msg::SaveRefuseOverwrite { path } => format!("Target exists and isn't a markdown file — refused to overwrite it (avoids clobbering source/config): {path}. Use a .md filename or a new path.").into(),
        Msg::CodeBlockCopied => "📋 Copied code block to clipboard".into(),
        Msg::CmdDescGuide => "Ask atomcode-guide how to use".into(),
        Msg::CmdDescView => "View file content in an overlay modal".into(),
        Msg::CmdDescApp => "Expose this session to the mobile App via relay (QR pairing; /app stop to detach)".into(),
        Msg::CmdDescSync => "Attach to live webui session (/sync off to detach)".into(),
        Msg::CmdDescReview => "Code review the current changes (/review · /review staged · /review <base>)".into(),
        Msg::CmdDescGoal => "Set a completion goal (autonomous loop until met)".into(),
        Msg::CmdDescProxy => "Switch outbound proxy mode".into(),
        Msg::CmdDescTodo => "Show the current todo list; `/todo add <task>` appends one, `/todo clear` wipes it".into(),
        Msg::CmdDescTeam => "Show or control the Team Agent progress panel".into(),
        Msg::CmdDescSchedule => "List scheduled tasks and next run times".into(),
        Msg::CmdDescDesktop =>
            "Open the {brand} desktop app (launch it if installed, else show the download link)".into(),
        Msg::CmdDescOpenrouter =>
            "Connect to OpenRouter free models (/openrouter reuses the saved key, or OAuth the first time; /openrouter login authorises again; /openrouter <key> uses that key)".into(),
        Msg::DesktopOpening { name, path } =>
            format!("Opening {}…\n  {}\n", name, path).into(),
        Msg::DesktopNotInstalled { url } =>
            format!("{{brand}} desktop app not found. Download & install:\n  {}\n", url).into(),
        Msg::DesktopLaunchFailed { path, err } =>
            format!("Found the app but couldn't launch it: {}\n  {}\n", err, path).into(),
        Msg::TodoNoList => "No task list yet (the model hasn't created todos).".into(),
        Msg::TodoListHeader => "Current tasks:".into(),
        Msg::TodoAddUsage => "Usage: /todo add <task description>".into(),
        Msg::GuideMenuHeader => "📖 {brand} Guide — type /guide <question>".into(),
        Msg::GuideMenuTopics => "Common topics:".into(),
        Msg::GuideMenuGettingStarted => "Getting started          First install, login, config".into(),
        Msg::GuideMenuSwitchModel => "Set default model        /model /provider usage".into(),
        Msg::GuideMenuMcp => "Using MCP                MCP server config & management".into(),
        Msg::GuideMenuSkills => "Skills and plugins       /skills /plugin usage".into(),
        Msg::GuideMenuMemory => "Memory feature           /remember /forget /memory".into(),
        Msg::GuideMenuBackground => "Background tasks         /bg background execution".into(),
        Msg::GuideMenuContext => "Context management       /compact /context /cost".into(),
        Msg::GuideMenuKeybindings => "Keyboard shortcuts       Keyboard shortcut reference".into(),
        Msg::GuideMenuConfig => "Configuration            config.toml reference".into(),
        Msg::GuideMenuTip => "
  Tip: type /guide <your question> for a specific answer.
  Example: /guide How to set the default model
".into(),
        Msg::GuideMenuDocUrl => "  Full docs: https://atomcode.atomgit.com/docs/en/".into(),
        Msg::CmdGuideInstalling => "Installing ask skill, please wait...".into(),
        Msg::CmdGuideAutoInstall => "ask skill not installed — auto-installing atomcode@atomcode-skills...".into(),
        Msg::CmdGuideAutoInvoke { topic } =>
            format!("ask skill installed, now answering: {}", topic).into(),
        Msg::CmdGuideSkillNotFound =>
            "Installation complete but ask skill not found — run /plugin reload and try again".into(),
        Msg::CmdGuideInstallFailed { error } =>
            format!("ask skill install failed: {}. Run /plugin install atomcode@atomcode-skills manually", error).into(),
        Msg::CmdPasteNoImage => "No image in clipboard.".into(),
        Msg::CmdPasteNoImageOhos => {
            "The system clipboard cannot be read on HarmonyOS (neither text nor images). To paste text, right-click or long-press in the input and choose Paste; to attach an image, save it to a file, then paste/type its absolute path (e.g. /storage/.../pic.png).".into()
        }

        // ── reasoning effort ──
        Msg::ReasoningEffortNoEffect => "The current model is not configured to support reasoning_effort; enable it in /provider".into(),

        // ── config save failed ──
        Msg::ConfigSaveFailed { error } =>
            format!("config save failed: {}", error).into(),

        // ── OnboardingWizard ──
        Msg::OnboardingStepHeaderWelcome => "Step 1/3 · Welcome".into(),
        Msg::OnboardingStepHeaderLanguage => "Step 2/3 · Language".into(),
        Msg::OnboardingStepHeaderSetup => "Step 3/3 · Setup".into(),
        Msg::OnboardingPanelTitle => "{brand}".into(),
        Msg::OnboardingIntroVersionLine { v } =>
            format!("Version {v}  ·  AI coding agent in your terminal").into(),
        Msg::OnboardingIntroBullet1 =>
            "• Multi-step agent loop · built-in code-graph tools".into(),
        Msg::OnboardingIntroBullet2 =>
            "• Connects to any OpenAI-compatible API".into(),
        Msg::OnboardingIntroBullet3 =>
            "• Free tokens via CodingPlan".into(),
        Msg::OnboardingIntroPressEnter => "Press Enter to continue.".into(),
        Msg::OnboardingIntroCtrlC => "Ctrl+C exits at any point.".into(),
        Msg::OnboardingIntroCompactTagline =>
            "AI coding agent that lives in your terminal.".into(),
        Msg::OnboardingLanguageTitleBilingual =>
            "Choose your language / 选择语言".into(),
        Msg::OnboardingLanguagePrompt =>
            "Pick the UI language. You can change it any time with `/language`.".into(),
        Msg::OnboardingLanguageOptionAuto =>
            "Auto-detect (LC_ALL / LANG)".into(),
        Msg::OnboardingLanguageOptionEn => "English".into(),
        Msg::OnboardingLanguageOptionZhCn => "简体中文 (Simplified Chinese)".into(),
        Msg::OnboardingSetupTitle => "How would you like to set up?".into(),
        Msg::OnboardingNavHint =>
            "1-3 select · Enter confirm · ← back · Esc skip".into(),
        Msg::OnboardingConfirmClear =>
            "/welcome will clear the screen. Continue? [y/N]".into(),
        Msg::CmdWelcomeDescription => "Re-run the onboarding wizard".into(),
        // No mark of its own: whoever draws this decides what "it worked"
        // looks like (tuix writes a check, the new screen a green dot). A mark
        // baked in here is one the drawer then has to strip back off.
        Msg::VisionPreprocessSuccess { char_count } =>
            format!("VL recognised image, returned {char_count} chars").into(),
        Msg::LidExpandHint => "click to expand".into(),
        Msg::LidCollapseHint => "click to collapse".into(),
        Msg::VisionPreprocessFailed { reason } =>
            format!("VL preprocessing failed: {reason} · continuing text-only this turn; images restored, retry to re-run recognition").into(),
        Msg::TurnSummary { done, turn_count, tool_call_count, duration, total_tokens, cached_pct } =>
            format!(
                "✓ {done} · {turn_count} rounds · {tool_call_count} tools · {duration} · {} tokens{}",
                super::fmt_tokens(total_tokens),
                cached_pct.map(|p| format!(" · {p}% cached")).unwrap_or_default(),
            ).into(),
        Msg::TurnSummaryError { turn_count, tool_call_count, duration, total_tokens, reason } => {
            let cause = reason.map(|r| format!(": {r}")).unwrap_or_default();
            format!("✗ Stopped{cause} · {turn_count} rounds · {tool_call_count} tools · {duration} · {} tokens", super::fmt_tokens(total_tokens)).into()
        }
        Msg::TurnSummaryPolicyDenied { turn_count, tool_call_count, duration, total_tokens, reason } => {
            let cause = reason.map(|r| format!(": {r}")).unwrap_or_default();
            format!("✗ Turn stopped by security policy{cause} · {turn_count} rounds · {tool_call_count} tools · {duration} · {} tokens", super::fmt_tokens(total_tokens)).into()
        }
        Msg::LoginQrHeader =>
            "  Sign in to AtomGit — scan the QR code with your WeChat:\n\n".into(),
        Msg::LoginUrlAfterQr =>
            "\n\n  OR open the URL below in a browser:\n  ".into(),
        Msg::LoginNoQrNoUrl =>
            "  Cannot render a QR code in this terminal,\n  \
             and URL-based login is unavailable on this platform.\n  \
             Try a Unicode-capable terminal to display the QR.".into(),
        Msg::LoginUrlOnly =>
            "  Open this URL in any browser to sign in to AtomGit:\n  ".into(),
        Msg::LoginCancelHint => "\n\n  Press ESC to cancel\n".into(),
        Msg::CtxUsageHeader => "Context Usage".into(),
        Msg::CtxUsageNoTurns => "(run at least one turn first — stats are captured per turn)".into(),
        Msg::CtxUsageWaiting => "(waiting for first complete turn — partial stats only)".into(),
        Msg::CtxProvider => "Provider".into(),
        Msg::CtxCtxName => "ctx".into(),
        Msg::CtxLabelSystemPrompt => "System prompt".into(),
        Msg::CtxLabelToolDefs => "Tool defs".into(),
        Msg::CtxLabelColdZone => "Cold zone".into(),
        Msg::CtxLabelMessages => "Messages".into(),
        Msg::CtxLabelFree => "Free".into(),
        Msg::CtxMessagesInWindow { n } => format!("Messages in window: {n}").into(),
        Msg::CtxSystemPromptHeader => "=== SYSTEM PROMPT ===".into(),
        Msg::CtxSystemPromptEmpty => "(empty — wait for one complete turn to capture)".into(),
        Msg::CtxTokensSuffix => "tokens".into(),
        Msg::CompactingHistory => "summarizing the earlier conversation".into(),
        Msg::OverflowReduced { what, action, before, after, step, max } => format!("{what}; {action} ({before} → {after} estimated tokens; step {step}/{max})").into(),
        Msg::OverflowWouldNotFit => "the request would not fit".into(),
        Msg::OverflowRefused => "context overflow".into(),
        Msg::OverflowToolOutputReduced => "tool output reduced".into(),
        Msg::OverflowPartialExcerpts => "AI summary incomplete; retained partial dialogue excerpts instead".into(),
        Msg::OverflowKeptExcerpts => "The conversation was too long, so only excerpts of the earlier part were kept. Repeat anything important from early on.".into(),
        Msg::ResumedHeavy { percent } => format!("This conversation already uses {percent}% of the model's context; /compact makes it shorter.").into(),
        Msg::OverflowSummaryDone => "summary completed".into(),
        Msg::CompactSummaryFailed => "No usable summary was returned".into(),
        Msg::CompactSummaryTimedOut => "The model took too long to write the summary".into(),
        Msg::CompactSummaryContextExceeded => "The conversation is too long for this model to summarize".into(),
        Msg::CompactSummaryIncomplete => "The summary came back empty or cut short".into(),
        Msg::CompactSummaryAuthenticationFailed => "The model service refused the summary request; check the API key and access to the model".into(),
        Msg::CompactSummaryRequestRejected => "The model service did not accept the summary request; check the model, its quota and its limits".into(),
        Msg::CompactSummaryRateLimited => "The model service is limiting requests; wait a moment".into(),
        Msg::CompactSummaryRequestFailed => "The summary request failed, also after retrying".into(),
        Msg::CompactNotSmaller => "Compacting would not make the conversation smaller".into(),
        Msg::CompactNotSmallerRetained => "There is nothing old enough to compact yet.".into(),
        Msg::CompactDiagnosticRetained { reason } => format!("Not compacted: {reason}. The conversation is unchanged; you can try /compact again later.").into(),
        Msg::CompactSummaryModelReplaced { model, reason } => format!("Summary model {model} did not write this summary; the conversation model does instead: {reason}").into(),
        Msg::CompactDiagnosticReduced { reason } => format!("Not summarized: {reason}. Only old tool output was shortened.").into(),
        Msg::CompactNothingShort => "(nothing to compact — conversation is short)\n".into(),
        Msg::CompactStarting => "(compacting with LLM summary...)\n".into(),
        Msg::CompactInterrupted =>
            "(compaction interrupted — the coding runtime changed or stopped)\n".into(),
        Msg::CompactUnavailableDuringSync =>
            "Cannot compact while live sync is active; run /sync off first".into(),
        Msg::CompactUnavailableDuringResync =>
            "Cannot compact until the local runtime has restored the latest synced conversation".into(),
        Msg::LocalRuntimeRestorePending =>
            "The local runtime is restoring the synced conversation; please wait".into(),
        Msg::LocalRuntimeRestoreTimedOut =>
            "The local runtime restore timed out; Live sync has been restored".into(),
        Msg::CompactNothingNoSavings { before, after } =>
            format!("(nothing to compact — would not save tokens: {} → {})\n", before, after).into(),
        Msg::CompactDropped { messages, before, after } => {
            let plural = if messages == 1 { "" } else { "s" };
            format!("(compacted — dropped {} message{}, {} → {} tokens)\n", messages, plural, before, after).into()
        }
        Msg::Compacting => "Compacting…".into(),
        Msg::CompactingSlow => "Compacting… (slow)".into(),
        Msg::CompactMarkDrain { messages, before, after } => {
            let plural = if messages == 1 { "" } else { "s" };
            format!("Compacted · {} message{} summarized · ~{}→~{} tok", messages, plural, before, after).into()
        }
        Msg::CompactMarkStub { saved } =>
            format!("Tool output folded · saved ~{} tok", saved).into(),
        Msg::CompactNegligibleSavings => "(this conversation doesn't need compacting)\n".into(),
        Msg::GoalHelp =>
            "  /goal — autonomous multi-round work toward a stated condition.\n  \
             Usage:\n  \
             \u{20}\u{20}/goal <condition>     set a new goal; agent loops until the evaluator says met\n  \
             \u{20}\u{20}/goal                 show current goal status\n  \
             \u{20}\u{20}/goal status          same as above\n  \
             \u{20}\u{20}/goal clear           stop the active goal (aliases: stop, off, reset, none, cancel)\n  \
             \u{20}\u{20}/goal help            this help\n  \
             Notes:\n  \
             \u{20}\u{20}- A model evaluates each round; pick it with evaluator_provider (a [models]\n  \
             \u{20}\u{20}\u{20}\u{20}id or [providers] name) in {user_dir}/config.toml.\n  \
             \u{20}\u{20}- Round cap: 30% of your CodingPlan call limit (at least 50), else 300;\n  \
             \u{20}\u{20}\u{20}\u{20}ATOMCODE_GOAL_MAX_ROUNDS overrides it. No time cap unless\n  \
             \u{20}\u{20}\u{20}\u{20}ATOMCODE_GOAL_MAX_DURATION_SECS is set. At a cap the goal pauses —\n  \
             \u{20}\u{20}\u{20}\u{20}send a message to keep going.\n  \
             \u{20}\u{20}- Esc / Ctrl+C stops the goal at any time.\n".into(),
        Msg::GoalStatus { condition, round, mins, secs } =>
            format!("  ◎ Goal: {}\n  Round: {}\n  Elapsed: {}m {}s\n", condition, round, mins, secs).into(),
        Msg::GoalNoActive =>
            "  No active goal.\n  Usage: /goal <condition>   |   /goal help\n".into(),
        Msg::GoalCleared => "  Goal cleared.\n".into(),

        // ── /loop ──
        Msg::LoopStatus { label, round, mins, secs } =>
            format!("  ↻ loop: {} · round {} · {}m {}s\n", label, round, mins, secs).into(),
        Msg::LoopNoActive =>
            "  No active /loop.\n  Usage: /loop <interval> <cmd>  or  /loop <prompt>\n".into(),
        Msg::LoopCleared => "  /loop stopped.\n".into(),
        Msg::LoopRound { round, stats } =>
            format!("⚡ loop round {} · {}", round, stats).into(),
        Msg::LoopStopped => "⚠ loop stopped (limit reached)\n".into(),
        Msg::LoopEnded { reason } =>
            format!("  ↻ Loop ended: {reason}\n").into(),
        Msg::LoopNoPersistHint =>
            "  (note: the loop won't survive a restart / resume)".into(),
        Msg::CmdDescLoop =>
            "Repeat a prompt/command on an interval, or let the model self-pace".into(),

        // ── the agent catalog's own commands, as a front end draws them ──
        Msg::CmdCatalogWorktree =>
            "Work on a branch and checkout of your own; `list` shows them, `done` only returns to the main checkout (no commit or merge); confirm work is merged before `cleanup`".into(),
        Msg::WorktreeReturned { path } => format!("Returned to the main checkout: {path}. This only changes directories; it does not commit or merge. Changes and commits remain in the original worktree. Confirm your work is committed and merged before cleanup.").into(),
        Msg::WorktreeDirty { name } => format!("`{name}` has uncommitted changes; cleanup refused. Preserve your work and confirm it is merged first. `/worktree cleanup {name} --force` discards uncommitted content.").into(),
        Msg::WorktreeHoldsOthers { name, others } => format!("`{name}` has other worktrees inside it, which cleanup would delete with it; cleanup refused. Clean these up first: {others}").into(),
        Msg::WorktreeLeftFor { path } => format!("The session is now in {path}; going back failed").into(),
        Msg::WorktreeHelp => "Usage: `/worktree [create] <name> [base]` creates and enters a checkout; `/worktree list` lists them; `/worktree done` only returns to the main checkout, without committing or merging; `/worktree cleanup <name> [--force]` removes one. Confirm work is merged first; --force discards uncommitted content.".into(),
        Msg::CmdCatalogWorktreeUsage =>
            "[create] <name> [base] | list | done | cleanup <name> [--force]".into(),
        Msg::CmdCatalogInit =>
            "Have the model read this repository and write or fix AGENTS.md".into(),
        Msg::CmdCatalogWorklog =>
            "Go through one day's sessions across all projects and turn them into a work report".into(),
        Msg::CmdCatalogWorklogUsage => "[today|yesterday|M/D]".into(),
        Msg::CmdCatalogGoal =>
            "Keep working until the condition holds; `stop` finishes, `pause` sets it aside.".into(),
        Msg::CmdCatalogGoalUsage => "<condition to meet> | stop | pause | recheck | report | questions | answer <id> <text>".into(),
        Msg::CmdCatalogLoop =>
            "Do the same thing over and over, until `stop`.".into(),
        Msg::CmdCatalogLoopUsage => "<what to do each round> | stop".into(),
        Msg::CmdCatalogQueue =>
            "A word ahead of the next round — it does not interrupt now; the model sees it first next turn.".into(),
        Msg::CmdCatalogQueueUsage => "<what to say first>".into(),
        Msg::CmdCatalogPolicy =>
            "When you are stuck at a policy boundary, say how to go on; with no argument it asks which ways there are.".into(),
        Msg::CmdCatalogReview =>
            "Have the reviewer look over the current changes; read-only, changes nothing"
                .into(),
        Msg::CmdCatalogSkills =>
            "Which skills are installed; give names and they are used together".into(),
        Msg::CmdSkillSpellingSuggestion { candidates } => format!("Did you mean {candidates}? Nothing was corrected or loaded automatically.").into(),
        Msg::CmdSkillTaskSpelling { word, candidates } => format!("`{word}` was not recognized as a skill and remains task text. Did you mean {candidates}? No automatic correction or additional skill loading was performed.").into(),
        Msg::CmdCatalogSkillsEmpty => "No skills installed".into(),
        Msg::CmdCatalogSkillDirs => "Skill scan directories".into(),
        Msg::CmdCatalogSkillDiagnostics => "Skill loading diagnostics".into(),
        Msg::CmdSkillsHistory => "Session skill usage history (not active permissions)".into(),
        Msg::CmdSkillsListOption => "Usage and session history; combine with $a $b task".into(),
        Msg::CmdSkillsHelp => "List usage/history: /skills --list\nUse multiple skills: /skills <name> [name2 ...] [task]\nTUI shorthand: $<name> $<name2> [task] (¥ and ￥ are also accepted).\nExplicit $names must all exist. Once task text begins, later $words remain task text.\nRun again to inject again. Usage history does not imply active permissions or retained model context.".into(),
        Msg::CmdSkillUsed { count, turn } => format!("Used in this session: {count} turn(s), latest turn {turn}" ).into(),
        Msg::CmdSkillUnknownExplicit { name } => format!("Unknown or non-invocable skill `{name}`; no skills were submitted. Use /skills to list available names.").into(),
        Msg::CmdCatalogSkillsUsage => "[name… [what to tell them]]".into(),
        Msg::CmdCatalogSkillUsage => "[what to tell it]".into(),
        Msg::CmdCatalogPromptCommandUsage => "[command arguments]".into(),
        Msg::CmdCatalogMemory => "View, filter and manage memory entries".into(),
        Msg::CmdCatalogMemoryUsage => "[--topic <topic>] [--status <state>] [--expired|--expiring-within N] | update|pin|unpin|deprecate <ID>".into(),
        Msg::CmdCatalogRemember =>
            "Remember one line, carried into every session from now on".into(),
        Msg::CmdCatalogRememberUsage => "[--topic <topic>] [--source <source>] [--pin] [--ttl-days N] <what to remember>".into(),
        Msg::CmdCatalogForget => "Delete one of the lines you remembered".into(),
        Msg::CmdCatalogForgetUsage => "<keyword> | --id <ID>".into(),
        Msg::RelayQrHint { url, detail } => {
            format!("Scan with a phone browser (relay): {url}\n{detail}").into()
        }
        Msg::RelayNotStarted { error } => {
            format!("\nRelay access did not start: {error}. The local address still works.").into()
        }
        Msg::RelayInvalidAddress => "The relay address is invalid".into(),
        Msg::RelayHttpsRequired => "The relay requires HTTPS (HTTP is fine for local testing)".into(),
        Msg::RelayStartCancelled => "Relay start cancelled".into(),
        Msg::RelayConnectTimeout => {
            "Relay connection timed out — check the network or the access phrase".into()
        }
        Msg::RelayInitFailed => "Could not initialize the relay connection".into(),
        Msg::RelayUnreachable => "Could not reach the relay service".into(),
        Msg::RelayWebuiNotEnabled => {
            "The relay has no WebUI yet — upgrade the relay service and configure the WebUI static assets".into()
        }
        Msg::RelayClientStartFailed => "The relay client failed to start".into(),
        Msg::RelayClientExited { log } => {
            if log.is_empty() {
                "The relay client exited — check the access phrase and the client version".into()
            } else {
                format!(
                    "The relay client exited — check the access phrase and the client version (relay log: {log})"
                )
                .into()
            }
        }
        Msg::RelayGlibcMissing { symbols, log } => {
            format!("The relay client needs a newer glibc (missing {symbols}). See the relay log at {log}").into()
        }
        Msg::MigrationSkillActive => "Already in effect: read directly, nothing to move.".into(),
        Msg::MigrationSkillRejected { reason } => {
            format!("The skill loader rejected it: {reason}").into()
        }
        Msg::MigrationSkillOverridden { name } => {
            format!("Overridden by a \"{name}\" in another directory.").into()
        }
        Msg::MigrationUnreadableFile { reason } => {
            format!("The file could not be read: {reason}").into()
        }
        Msg::MigrationSkillDepthLimit => "the grouping depth limit was exceeded".into(),
        Msg::MigrationSkillSymlinkCycle => "a symlink cycle was detected".into(),
        Msg::MigrationSkillMdNotAFile => {
            "SKILL.md here is not a regular file, so this skill cannot load.".into()
        }
        Msg::MigrationSkillCopyable { target } => {
            format!("Not in effect yet. Copy it to {target} to bring it over.").into()
        }
        Msg::MigrationSkillNotInEffect => {
            "Not in effect, and the skill loader gives no reason why.".into()
        }
        Msg::MigrationForeignUnparseable => {
            "This file cannot be parsed, so it would not load even if it were copied over.".into()
        }
        Msg::MigrationBrokenLink => {
            "This is a broken symlink: its target is gone, so nothing can load it.".into()
        }
        Msg::MigrationNotARegularFile => {
            "This is not a regular file, so it cannot be loaded as a skill.".into()
        }
        Msg::MigrationNotADirectory => {
            "This is not a directory, so it cannot be scanned for skills.".into()
        }
        Msg::MigrationReportDepthLimit => {
            "the scan stopped here: the grouping depth limit was exceeded".into()
        }
        Msg::MigrationReportSymlinkCycle => {
            "the scan stopped here: a symlink cycle was detected".into()
        }
        Msg::MigrationReportEntryUnusable { reason } => {
            format!("This entry cannot be used as a skill: {reason}").into()
        }
        Msg::ModelNoImageSupport { model } => format!(
            "Current model \"{}\" does not support image input and no \
             vision_preprocessor_provider is configured. Use /model to \
             switch to a vision-capable model, or set \
             vision_preprocessor_provider in config.",
            model
        )
        .into(),
        Msg::VisionPreprocessorUnresolvable { model, provider } => format!(
            "Current model \"{}\" does not support image input; the configured \
             vision_preprocessor_provider \"{}\" does not resolve (check the name \
             matches a provider/model in your config). Fix the name, or use \
             /model to switch to a vision-capable model.",
            model, provider
        )
        .into(),
        // ── --dangerously-skip-permissions / -y ──
        Msg::BypassWarningBanner => "\u{26a0} Tool calls are approved automatically (--dangerously-skip-permissions); most no longer ask.\n".into(),
        Msg::BypassWarningHeadless =>
            "[headless] --dangerously-skip-permissions is active. Calls requiring explicit confirmation will be denied.".into(),

        Msg::AdminWarningBanner => "\u{26a0} Running with administrator rights, so the model may change system files. A normal account is safer.".into(),
        Msg::AdminWarningHeadless =>
            "[warning] Running with Administrator privileges — model may have access to system files.".into(),

        Msg::CtrlCAgainToExit => "  (press Ctrl+C again to exit)\n".into(),
        Msg::EscAgainToUndo => "  (press Esc again to open Rewind)\n".into(),
        Msg::BashInputHint => "Enter to run as a bash command".into(),
        Msg::ShellModeHint => "! for shell mode".into(),
        Msg::PendingMessagesTitle =>
            "Messages to be submitted after next tool call (press esc to interrupt and send immediately)".into(),
        Msg::PendingMessagesNotSent { count } =>
            format!("{count} pending message(s) were not sent because the runtime stopped").into(),
        Msg::HintMultiLineInput =>
            "  \u{24d8} Multi-line input: end the line with `\\` then press Enter.\n    \
            Works in every terminal. (Shift / Alt / Ctrl + Enter may also work\n    \
            depending on the terminal's keyboard protocol — try them out.)\n\n"
                .into(),

        // ── /bg (background sessions) ──
        Msg::PreviewModel { model } => format!("model: {model}").into(),
        Msg::PreviewSaid => "you: ".into(),
        Msg::PreviewAnswered => "it: ".into(),
        Msg::BgHelp =>
            "  /bg                 Send current session to background and open a new foreground\n  /bg list            List background sessions\n  /bg <N>             Resume background slot N\n  /bg drop <N>        Drop background slot N\n  /bg help            Show this help\n".into(),
        Msg::BgListEmpty => "  No background sessions.\n".into(),
        Msg::BgListHeader => "  #   ID        State      Created   Summary\n".into(),
        Msg::BgListRow { slot, short_id, state, age, summary } =>
            format!("  {:<3} {:<8}  {:<9}  {:<8}  {}\n", slot, short_id, state, age, summary).into(),
        Msg::BgStateRunning => "running".into(),
        Msg::BgStateIdle => "idle".into(),
        Msg::BgStateDone => "done".into(),
        Msg::BgStateCancelled => "cancelled".into(),
        Msg::BgStateError => "error".into(),
        Msg::BgAgeNow => "now".into(),
        Msg::BgAgeMinutes { n } => format!("{n}m").into(),
        Msg::BgAgeHours { n } => format!("{n}h").into(),
        Msg::BgAgeDays { n } => format!("{n}d").into(),
        Msg::BgSlotLimitReached { max } =>
            format!("background slot limit reached ({max})").into(),
        Msg::BgBackgroundCurrent { new_id, slot, old_id, state } =>
            format!("  New foreground session [{new_id}]\n  Background: [#{slot}] {old_id} (state: {state})\n").into(),
        Msg::BgInvalidSlot { slot, available } =>
            format!("invalid background slot {slot} (available: {available})").into(),
        Msg::BgNoRuntimeClient => "the background session is not running".into(),
        Msg::BgResumed { slot, short_id } =>
            format!("  Resumed background [#{slot}] {short_id}\n").into(),
        Msg::BgPreviousForegroundMoved { slot } =>
            format!("  Previous foreground moved to [#{slot}]\n").into(),
        Msg::BgDropped { slot, short_id } =>
            format!("  Dropped background [#{slot}] {short_id}\n").into(),
        Msg::BgTaskStarted { slot, short_id } =>
            format!("  Background: [#{slot}] {short_id} (state: running)\n").into(),
        Msg::BgTaskTimedOut { secs } =>
            format!("Background task timed out after {secs}s.").into(),
        Msg::BgTaskError { error } =>
            format!("Error: {error}").into(),
        Msg::BgTaskCancelled => "Cancelled.".into(),
        Msg::BgTaskNoSummary => "Task completed (no summary text).".into(),
        // -- CLI atomcode --help i18n --
        Msg::CliAbout => "AI coding assistant in your terminal".into(),
        Msg::CliAboutLogin => "Sign in with {oauth} and claim CodingPlan models in one flow".into(),
        Msg::CliAboutLogout => "Sign out".into(),
        Msg::CliAboutStatus => "Show current login status".into(),
        Msg::CliAboutUpgrade => "Upgrade atomcode in-place to the latest released version".into(),
        Msg::CliAboutRollback => "Roll back to the previous version (swap with .bak on disk)".into(),
        Msg::CliAboutMcp => "Manage MCP server entries in .mcp.json".into(),
        Msg::CliAboutDaemon => "Start the HTTP daemon for IDE integration".into(),
        Msg::CliAboutWebui => "Start the local browser webui".into(),
        Msg::CliAboutTelemetry => "Telemetry controls".into(),
        Msg::CliAboutPlugin => "Manage skill/command plugins".into(),
        Msg::CliAboutUninstall => "Uninstall {brand}: remove the binary, PATH edit, and data".into(),
        Msg::CliAboutSetup => "Check project capabilities and set up optional tools".into(),
        Msg::CliAboutHooks => "Manage hooks (list, test, enable/disable)".into(),
        Msg::CliAboutHooksList => "List all loaded hooks with their status".into(),
        Msg::CliAboutHooksTest => "Test a specific hook by name".into(),
        Msg::CliAboutHooksPaths => "Show hook configuration paths".into(),
        Msg::CliAboutPluginMarketplace => "Marketplace registry operations".into(),
        Msg::CliAboutPluginInstall => "Install a plugin from a registered marketplace".into(),
        Msg::CliAboutPluginUninstall => "Uninstall a previously-installed plugin".into(),
        Msg::CliAboutPluginList => "List installed plugins".into(),
        Msg::CliAboutMarketplaceAdd => "Clone a marketplace git repo and register it locally".into(),
        Msg::CliAboutMarketplaceRemove => "Drop a registered marketplace".into(),
        Msg::CliAboutMarketplaceUpdate => "Re-pull a registered marketplace and refresh its plugin index".into(),
        Msg::CliAboutMarketplaceList => "List registered marketplaces".into(),
        Msg::CliAboutMcpAdd => "Add or replace a stdio or HTTP MCP server".into(),
        Msg::CliAboutMcpAddGithubOauth => "Add GitHub remote MCP server using OAuth".into(),
        Msg::CliAboutMcpLogin => "Complete OAuth login for a remote MCP server".into(),
        Msg::CliAboutMcpLogout => "Remove saved OAuth credentials for a remote MCP server".into(),
        Msg::CliAboutTelemetryStatus => "Show current telemetry state and queue stats".into(),
        Msg::CliAboutTelemetryEnable => "Enable telemetry".into(),
        Msg::CliAboutTelemetryDisable => "Disable telemetry".into(),
        Msg::CliAboutTelemetryDump => "Print pending queued events".into(),
        Msg::CliAboutTelemetryClear => "Clear queued events".into(),
        Msg::CliHelpContinue => "Continue the previous session instead of starting a new one".into(),
        Msg::CliHelpProvider => "Provider to use (overrides config default)".into(),
        Msg::CliHelpModel => "Model to use (overrides config provider model)".into(),
        Msg::CliHelpLang => "Set interface language (e.g. en, zh-CN, zh)".into(),
        Msg::CliHelpConfig => "Path to config file".into(),
        Msg::CliHelpDir => "Working directory (defaults to current directory)".into(),
        Msg::CliHelpPrompt => "Prompt to run in headless (non-interactive) mode".into(),
        Msg::CliHelpPromptFile => "Read the prompt from a file".into(),
        Msg::CliHelpImage => "Attach a local image to a headless prompt (repeatable)".into(),
        Msg::CliHelpVerbose => "Show tool calls, token usage, and turn summary on stderr".into(),
        Msg::CliHelpDev => "Disable auto-update for this launch".into(),
        Msg::CliHelpNoTelemetry => "Disable telemetry for this invocation".into(),
        Msg::CliHelpDangerouslySkipPermissions => "Skip all permission prompts -- auto-approve eligible tool calls".into(),
        Msg::CliHelpForce => "Reinstall even when already on the latest version".into(),
        Msg::CliHelpPortDaemon => "Port to listen on (default: 13456)".into(),
        Msg::CliHelpClient => "Client identifier for telemetry".into(),
        Msg::CliHelpIdleTimeout => "Idle-shutdown timeout in seconds; 0 disables".into(),
        Msg::CliHelpPortWebui => "Port (default: 13457)".into(),
        Msg::CliHelpHost => "Bind address (default: 127.0.0.1)".into(),
        Msg::CliHelpUninstallYes => "Skip prompts; use per-group default decisions".into(),
        Msg::CliHelpUninstallPurge => "Wipe {user_dir}/ entirely".into(),
        Msg::CliHelpUninstallKeepData => "Keep {user_dir}/ entirely".into(),
        Msg::CliHelpUninstallDryRun => "Print the plan; do nothing".into(),
        Msg::CliHelpMcpGlobal => "Write {user_dir}/mcp.json instead of <dir>/.mcp.json".into(),
        Msg::CliHelpMcpDir => "Directory for project .mcp.json".into(),
        Msg::CliHelpMcpName => "Server key".into(),
        Msg::CliHelpHooksTestName => "Hook name to test".into(),
        Msg::CliHelpPluginSpec => "e.g. plugin@marketplace".into(),
        Msg::CliHelpMarketplaceUrl => "Git URL of a marketplace repo".into(),
        Msg::CliHelpMarketplaceName => "Marketplace name".into(),
        Msg::CliAboutHelp => "Print this message or the help of the given subcommand(s)".into(),
        Msg::CliHelpMcpCommand => "Executable and arguments".into(),

        // ── /usage modal ──
        Msg::UsageTabCurrent => "Current".into(),
        Msg::UsageTabOverview => "Overview".into(),
        Msg::UsageTabModels => "Models".into(),
        Msg::UsageCurrentTitle => "Rate-limit window".into(),
        Msg::UsageResetsIn { hms } => format!("Resets in {hms}").into(),
        Msg::UsageWindowHours { hours } => format!("{hours}-hour rolling window").into(),
        Msg::UsageWindowUnavailable => "Window data unavailable".into(),
        Msg::UsageStatFavorite => "Favorite model".into(),
        Msg::UsageStatTotal => "Total tokens".into(),
        Msg::UsageStatRequests => "Requests".into(),
        Msg::UsageStatActiveDays => "Active days".into(),
        Msg::UsageStatMostActive => "Most active day".into(),
        Msg::UsageStatLongestStreak => "Longest streak".into(),
        Msg::UsageStatCurrentStreak => "Current streak".into(),
        Msg::UsageHeatLess => "Less".into(),
        Msg::UsageHeatMore => "More".into(),
        Msg::UsageModelsTitle => "Per-model usage".into(),
        Msg::UsageNoData => "No usage data available".into(),
        Msg::UsageFooterHint => "← / → or Tab switch · Ctrl+S copy · Esc close".into(),
        Msg::UsageFetchFailed { error } => format!("Failed to load usage: {error}").into(),
        Msg::UsagePlanTitle => "Plan".into(),
        Msg::UsagePlanActive => "Active".into(),
        Msg::UsagePlanExpired => "Expired".into(),
        Msg::UsagePlanClaimedExpires { claimed, expires } =>
            format!("Claimed {claimed} · Expires {expires}").into(),
        Msg::UsagePlanRemaining { remaining, total } =>
            format!("Remaining {remaining}/{total} days").into(),
        Msg::UsageCopied => "Copied to clipboard".into(),
        Msg::UsageCodingPlanOnly =>
            "Usage is only available on CodingPlan — run /login.".into(),

        // ── CodingRuntime provider init ──
        Msg::ProviderInitFailed { detail } =>
            format!("provider init failed: {detail}").into(),
        Msg::ProviderInitNeedsLogin =>
            "Not signed in — model unavailable. Run /login to continue.".into(),
        Msg::ProviderInitSourceBuild =>
            "This is a source build — the AtomGit free gateway isn't available. Use /provider to \
             configure a model with your own api_key (e.g. DeepSeek / GLM / OpenAI), or switch to \
             an official release build.".into(),
        Msg::GatewayAuthUnavailable { base_url } =>
            format!(
                "provider base_url '{base_url}' is an AtomGit gateway this build can't \
                 authenticate against. Use the official binary, or point the provider at a \
                 plain OpenAI-compatible endpoint with an api_key."
            ).into(),
        Msg::GoalStarted => "Goal enabled; work will continue until it is complete.".into(),
        Msg::StreamStalled => "esc to cancel".into(),
        Msg::StreamRecoveryPreserved { max_recoveries } => format!("Model response interrupted. Received content was preserved; attempting to continue (up to {max_recoveries} automatic recoveries per turn).").into(),
        Msg::StreamRecoveryRetry { attempt, max_recoveries, delay_secs } => format!("Connection interrupted; progress preserved. Continuing in {delay_secs}s ({attempt}/{max_recoveries}); press Esc to cancel.").into(),
        Msg::StreamRecoveryExhausted { max_recoveries: 0 } => "The connection was cut off. Send “continue” to go on.".into(),
        Msg::StreamRecoveryExhausted { max_recoveries } => format!("The connection kept being cut off, and {max_recoveries} automatic retries did not help. Send “continue” once the network is back.").into(),
        Msg::StreamRecoveryUnsafeTools => "The connection was cut off during a tool call, and whether the call ran is not known. Check its result, then send “continue”.".into(),
        Msg::StreamRecoveryNoProgress => "The connection was cut off before any reply arrived. Check the network, then send again.".into(),
        Msg::StreamRecoverySucceeded => "✓ recovered from the interrupted stream".into(),
        Msg::ContextFromPeer => "said to the agent by".into(),
        Msg::ContextFromMemory => "from memory".into(),
        Msg::ContextFromReminder => "AtomCode note".into(),
        Msg::ContextFromContinuation => "the engine asked for another round".into(),
        Msg::ContextFromCompaction => "summary of folded history".into(),
        Msg::OutputTruncationRunning { attempt, max_attempts } =>
            format!("Output limit reached; automatically continuing ({attempt}/{max_attempts})").into(),
        Msg::OutputTruncationHeader => "Output limit reached".into(),
        Msg::OutputTruncationQuestion =>
            "The model reached its per-response output limit and automatic continuation is still incomplete. What should happen next?".into(),
        Msg::OutputTruncationContinue => "Continue".into(),
        Msg::OutputTruncationContinueDesc =>
            "Continue from the preserved output and write the remainder incrementally".into(),
        Msg::OutputTruncationStop => "Stop".into(),
        Msg::OutputTruncationStopDesc =>
            "Keep the output produced so far and end this turn".into(),
        Msg::ConhostScrollHint =>
            "Tip: the classic Windows console is limited — no scroll-back while a task runs, \
             and glyphs/the mascot render degraded. \x1b[1;96mWindows Terminal\x1b[0m gives the full experience."
                .into(),

        // ── the new front end's launcher (`atomcode-cli`) ──
        Msg::SettingAcceptsOptionalBool => "true | false | unset".into(),
        Msg::AppliesNow => "now".into(),
        Msg::AppliesNextTurnCli => "next turn".into(),
        Msg::AppliesAgentReassemble => "after the agent is reassembled".into(),
        Msg::AppliesCapabilityReprepare => "after the capabilities are rebuilt".into(),
        Msg::AppliesNextStartup => "at the next start".into(),
        Msg::AppliesNextWebuiStart => "at the next WebUI start".into(),
        Msg::NoSuchSettingCli { id } => format!("there is no `{id}`").into(),
        Msg::ConfigFileUnreadable { error } => format!("the config file cannot be read: {error}").into(),
        Msg::SettingValueRejected { value, error } => format!("`{value}` will not do: {error}").into(),
        Msg::ApiErrorRetrying { reason, seconds, attempt, max } => format!("Model service error ({reason}). Trying again in {seconds}s ({attempt}/{max})").into(),
        Msg::VisionRecognised { model, text } => format!("[what is in the picture, read by {model}]\n{text}").into(),
        Msg::VisionFailed => "[the picture could not be read]".into(),
        Msg::TurnNotStoredCli { why } => format!("this turn could not be stored: {why}").into(),

        // ── resuming from the shell (`atomcode-cli`) ──
        Msg::ResumeHint { cmd } => format!("To resume this session, run: {cmd}").into(),
        Msg::ResumeHintBackground { cmd } => {
            format!("To resume the background session, run: {cmd}").into()
        }

        Msg::MigrationInstructionsActive => {
            "Read directly from this project — already in effect".into()
        }
        Msg::MigrationInstructionsCopyable { target } => {
            format!("Copy it to {target} to make it apply to every project").into()
        }
        Msg::MigrationInstructionsShadowed { by } => {
            format!("Not read: {by} takes precedence in this project").into()
        }
        Msg::MigrationInstructionsEmpty => {
            "The file is empty, so nothing is loaded from it".into()
        }
        Msg::MigrationPermissionsActive => {
            "Merged into this project's permission rules — already in effect".into()
        }
        Msg::MigrationPermissionsNeedTrust => {
            "Deny rules are in effect; allow rules wait for you to run `atomcode trust` in the project"
                .into()
        }
        Msg::MigrationPermissionsCopyable { target } => {
            format!("Copy it to {target} to make it a global permission rule").into()
        }
        Msg::MigrationMcpCopyable { count, target } => {
            format!("{count} MCP server(s) — copy them into {target}").into()
        }
        Msg::MigrationMcpActive { count } => {
            format!("{count} MCP server(s) — read directly from this project").into()
        }
        Msg::MigrationMcpAllDisabled { count } => {
            format!("{count} MCP server(s) are configured but disabled — none of them run").into()
        }
        Msg::MigrationMcpRemoteNotCopyable => {
            "A remote MCP server (url only) — it cannot be copied as a stdio command".into()
        }
        Msg::MigrationRulesRejected => {
            "Our loader would reject this file, so none of its rules apply".into()
        }
        Msg::MigrationHooksCopyable { target } => {
            format!("Copy them into {target}").into()
        }
        Msg::MigrationProviderCopyable { base_url, key } => {
            format!(
                "Provider settings (endpoint {base_url}, credential {key}) can be imported — \
                 review them before writing"
            )
            .into()
        }
        Msg::MigrationProviderNameUnusable { name } => {
            format!("{name}: this name cannot be an account id — not imported").into()
        }
        Msg::MigrationProviderProtocolUnsupported { protocol } => {
            format!("This endpoint speaks {protocol}, which we do not support — not imported")
                .into()
        }
        Msg::MigrationProviderNothingToConnectTo => {
            "This provider names no endpoint and no credential — there is nothing to connect to"
                .into()
        }
        Msg::MigrationCredentialHasDollar => {
            "This key contains `$`, which the configuration would expand — not imported".into()
        }
        Msg::MigrationOpencodePlaintextCredentials => {
            "This file holds plaintext keys — they are not moved, only reported".into()
        }
        Msg::MigrationAgentsBlocked => {
            "Our role files need `permission` and `difficulty` frontmatter, which these do not \
             have — not migrated"
                .into()
        }
        Msg::MigrationPluginsBlocked => {
            "The plugin manifest format is theirs, not ours — not migrated".into()
        }
        Msg::MigrationSessionsBlocked { count } => {
            format!("{count} session file(s) — converting history is lossy, not done yet").into()
        }

        Msg::MigrationUnreadableConfig => {
            "This config file could not be parsed, so nothing could be read from it".into()
        }

        Msg::MigrationReportEmpty => {
            "No assets from another AI coding agent were found.".into()
        }
        Msg::MigrationSummary {
            total,
            active,
            imported,
            actionable,
            blocked,
        } => format!(
            "\n{total} assets: {active} already in effect, {imported} already imported, \
             {actionable} can be brought over, {blocked} cannot.\n"
        )
        .into(),
        Msg::MigrationStatusActive => "in effect".into(),
        Msg::MigrationStatusImported => "already imported".into(),
        Msg::MigrationStatusActionable => "can move".into(),
        Msg::MigrationStatusBlocked => "cannot move".into(),
        Msg::MigrationAlreadyImported => {
            "Already in your configuration — nothing left to bring over".into()
        }

        Msg::MigrationImportDone { imported } => format!("Imported: {imported}.").into(),
        Msg::MigrationImportSkipped { skipped } => format!("Not imported: {skipped}.").into(),
        Msg::MigrationImportNone => "No provider accounts were found to import.".into(),
        Msg::MigrationProvidersUnreadable { reasons } => {
            format!("The provider configuration could not be read: {reasons}").into()
        }
        Msg::MigrationImportAlreadyThere { already } => {
            format!("Already there: {already}.").into()
        }
        Msg::MigrationImportConflict { id } => {
            format!("{id}: an account with that id exists but differs — not overwritten").into()
        }
        Msg::MigrationCredentialReferenceUnsupported => "This endpoint or credential reference needs manual configuration.".into(),
        Msg::MigrationClaudeAuthAmbiguous => "Both Claude Code authentication methods are configured. Choose the intended credential manually.".into(),
        Msg::MigrationProjectConfirmationRequired => "A project account requires interactive confirmation.".into(),
        Msg::MigrationImportConfirm {
            id,
            protocol,
            endpoint,
            models,
            credential,
            destination,
            source,
        } => {
            let models = if models.is_empty() {
                String::new()
            } else {
                format!(" with models {models}")
            };
            // **The credential's fate is spelled out.** For a literal it
            // says the secret is COPIED INTO the file, and names the file.
            let credential = match credential.strip_prefix("plaintext") {
                Some(_) => format!(
                    " and copy its PLAINTEXT KEY into {destination}"
                ),
                None => match credential.strip_prefix("env:") {
                    Some(name) => {
                        format!(" and use the environment variable {name} (the secret stays put)")
                    }
                    None => String::new(),
                },
            };
            format!(
                "Import account `{id}` from {source} ({protocol} -> {endpoint}){models}{credential}? [y/N] "
            )
            .into()
        }

        // ── `atomcode webui --install-service` and its siblings ──
        Msg::WebuiResidentNoRelay => {
            "The resident service is reachable from this machine only and has no phone QR code; \
             for one you can scan, start a foreground WebUI: atomcode webui --port 13458"
                .into()
        }
        Msg::WebuiForegroundHint => {
            "Closing this window stops the WebUI; to keep it running in the background, starting \
             at login: atomcode webui --install-service"
                .into()
        }
        Msg::WebuiLegacyItemUnreadable { name } => format!(
            "The login item from an earlier version ({name}) does not say which program it runs, \
             so it cannot be told apart from this configuration"
        )
        .into(),
        Msg::WebuiLockBusy => {
            "Another install or uninstall of the resident WebUI service is in progress; \
             try again once it finishes."
                .into()
        }
        Msg::WebuiResidentRunning { url } => {
            format!("The resident WebUI service is running: {url}").into()
        }
        Msg::WebuiResidentOpened { url } => {
            format!("Opened the resident WebUI in the browser: {url}").into()
        }
        Msg::WebuiResidentRunningManually { url } => {
            format!("The resident WebUI service is running; open it in a browser: {url}").into()
        }
        Msg::WebuiCannotStopProcess { binary, pids } => {
            format!("cannot stop the processes running {binary} (pid {pids})").into()
        }
        Msg::WebuiCannotReplace { target } => format!("cannot replace {target}").into(),
        Msg::WebuiRolledBack => "Rolled this install back to the state it was in before.".into(),
        Msg::WebuiRestoredPort { port } => {
            format!("Restored the resident service on its previous port {port}.").into()
        }
        Msg::WebuiRestoredNotStarted { port, log } => format!(
            "Registered the resident service on its previous port {port} again, but it did not \
             start. Log: {log}"
        )
        .into(),
        Msg::WebuiRollbackFailed { error } => format!(
            "Rolling back failed ({error}); run atomcode webui --uninstall-service to clean up."
        )
        .into(),
        Msg::WebuiFixedPortRequired => {
            "The resident service needs a fixed port; --port 0 cannot be used.".into()
        }
        Msg::WebuiPortInUse { port } => format!(
            "Port {port} is already in use (a foreground atomcode webui, or an IDE daemon). Stop \
             it first, or pick another port with --port."
        )
        .into(),
        Msg::WebuiReadLoginItemFailed => {
            "Could not read the existing login item; nothing was changed".into()
        }
        Msg::WebuiReadLegacyItemFailed => {
            "Could not read the login item from the earlier version; nothing was changed".into()
        }
        Msg::WebuiInstallFailed { note } => {
            format!("Installing the resident WebUI service failed. {note}").into()
        }
        Msg::WebuiNotListening { port, log } => format!(
            "The resident WebUI service did not start on 127.0.0.1:{port}. Log: {log}"
        )
        .into(),
        Msg::WebuiInstalled { opened } => format!(
            "The WebUI is now a resident service (starts at login, reachable from this machine \
             only).\n{opened}\nFrom now on `atomcode webui` opens it directly; \
             uninstall: atomcode webui --uninstall-service"
        )
        .into(),
        Msg::WebuiStillRunning { dir, login_item } => format!(
            "The resident WebUI service is still running, so {dir} was not removed; \
             login item {login_item}"
        )
        .into(),
        Msg::WebuiLoginItemUnregistered => "unregistered".into(),
        Msg::WebuiLoginItemNotUnregistered => "could not be unregistered either".into(),
        Msg::WebuiCannotRemoveDir { dir } => {
            format!("The resident service was unregistered, but {dir} cannot be removed").into()
        }
        Msg::WebuiUnregisterFailed => {
            "Stopped and removed the resident WebUI service, but unregistering the login item \
             failed"
                .into()
        }
        Msg::WebuiUninstalled => "Uninstalled the resident WebUI service.".into(),
        Msg::WebuiStateRegistered => "registered".into(),
        Msg::WebuiStateMissing => "not registered".into(),
        Msg::WebuiStateUnknown { why } => format!("unknown ({why})").into(),
        Msg::WebuiStatusRunning { version, url } => {
            format!("running, version {version}, {url}").into()
        }
        Msg::WebuiVersionUnknown => "unknown".into(),
        Msg::WebuiStatusNotRunning => "not running".into(),
        Msg::WebuiStatusWithLegacyItem { registered } => format!(
            "{registered} (a login item from an earlier version is present; reinstalling or \
             uninstalling handles it)"
        )
        .into(),
        Msg::WebuiStatusLegacyUnreadable { registered, error } => format!(
            "{registered} (the login item from an earlier version could not be read: {error})"
        )
        .into(),
        Msg::WebuiStatus {
            registered,
            port,
            running,
            binary,
            log,
        } => format!(
            "WebUI resident service: {registered}\nPort {port}: {running}\nProgram: {binary}\n\
             Log: {log}"
        )
        .into(),
        Msg::WebuiServiceLoopbackOnly => {
            "The resident service binds to this machine only (127.0.0.1); to expose it on the \
             network, run atomcode webui --host in the foreground."
                .into()
        }
        Msg::UninstallAborted { error } => {
            format!("atomcode uninstall: {error} — nothing was cleaned up.").into()
        },
        Msg::CloudEnabled => "Huawei Cloud sandbox integration enabled. Restart the session; discover tools with mcp_search (server: huaweicloud).\nCredentials stay outside chat: configure HW_ACCESS_KEY/HW_SECRET_KEY in your launcher environment or use the upstream Devkit's local auth init. Cloud actions retain native MCP approval.".into(),
        Msg::CloudDisabled => "Huawei Cloud disabled for new sessions. Restart or disable the live server in /mcp. No cloud resources were removed.".into(),
        Msg::CloudDoctorChecksOk => "Node >=22.19: OK\nnpm: OK\nCredentials: not inspected (configure locally, never in chat)".into(),
        Msg::CloudDoctorBundledOk => "Bundled adapter and dependencies: OK".into(),
        Msg::CloudNpmMissing => "npm is missing; install Node.js >=22.19 with npm".into(),
        Msg::CloudNodeMissing => "Node.js is missing; install Node.js >=22.19 with npm".into(),
        Msg::CloudNpmUnavailable => "npm is unavailable; repair your Node.js installation".into(),
        Msg::CloudNodeTooOld => "Huawei Cloud requires Node.js >=22.19; update your local Node.js installation".into(),
        Msg::CloudDepsIncomplete => "Huawei Cloud runtime dependencies are incomplete; remove the integration cache and run atomcode cloud enable again".into(),
        Msg::CloudNpmRunFailed => "could not run npm; install Node.js >=22.19 with npm".into(),
        Msg::CloudDepsInstallFailed => "Huawei Cloud dependency installation failed; check npm registry/network access and retry. Integration was not enabled.".into(),
        Msg::CloudNotEnabled => "Huawei Cloud is not enabled.".into(),
        Msg::CloudDependencies { dependencies } => format!("Local dependencies: {dependencies}").into(),
        Msg::CloudStatus { state, approval, bundled } => format!("Huawei Cloud: {state}\nScope: user; sandbox preview + diagnostics\nDiscovery: existing MCP search policy (default on)\nApproval: {approval}\nBundled upstream: {bundled}").into(),
        Msg::CloudStateNotEnabled => "not enabled".into(),
        Msg::CloudStateDisabled => "disabled".into(),
        Msg::CloudStateEnabled => "enabled".into(),
        Msg::CloudDepsReady => "ready".into(),
        Msg::CloudDepsNotReady => "not ready; enable/reconnect in MCP to retry, or run atomcode cloud doctor".into(),
        Msg::CloudApprovalGranted => "user-configured trust or automatic approval grants are present".into(),
        Msg::CloudApprovalNone => "no server trust or automatic approval grants".into(),

        Msg::GitAuthRemembered => "Passphrase saved in the OS keyring. The key is loaded in the current agent with the requested lifetime; future hosts will attempt automatic loading.".into(),
        Msg::GitAuthLoaded { count } => format!("Loaded {count} registered SSH keys into the existing agent.").into(),
        Msg::GitAuthAutoLoadFailed => "Registered SSH keys could not be loaded automatically. Check that the OS keyring is unlocked, then run /git-auth unlock to retry.".into(),
        Msg::GitAuthAgentUnidentified => "Could not confirm that the running SSH agent is the system's OpenSSH agent, so the passphrase was not saved and the key was not loaded. On Linux, remembering a passphrase is not supported yet: run ssh-add <key path> in a terminal, then start AtomCode from that terminal.".into(),
        Msg::GitAuthForgotten => "Saved passphrase removed and automatic loading disabled. Already-loaded keys remain usable until removed from each agent or their lifetime expires; remove this identity externally for immediate revocation.".into(),
        Msg::GitAuthPassphrasePrompt => "SSH key passphrase (hidden): ".into(),
        Msg::GitAuthRememberTerminalOnly => "Run remember yourself in an external terminal; passphrases are never accepted through arguments or piped stdin".into(),
        Msg::GitAuthSshAgent { agent } => format!("SSH agent: {agent}").into(),
        Msg::GitAuthRegistered { registered, pending_cleanup, missing, unavailable } => format!("Keys with saved credentials: {registered} · Pending cleanup: {pending_cleanup} · Missing credentials: {missing} · Unable to check: {unavailable}").into(),
        Msg::GitAuthSockInherited { inherited } => format!("SSH_AUTH_SOCK inherited: {inherited}").into(),
        Msg::GitAuthCredHelper { helper } => format!("Git credential helper: {helper}").into(),
        Msg::GitAuthLocalOnly => "Local checks only; remote authentication and push permission are NOT verified.".into(),
        Msg::GitAuthHelperCaveat => "A helper setting may be empty/reset or scoped to another remote; its presence does not prove a usable credential.".into(),
        Msg::GitAuthUnattendedSsh => "For unattended SSH, load the intended key into your agent in an external terminal before starting {brand}. Ensure the daemon/container sees that agent too; a confirmation-required key can still need a person.".into(),
        Msg::GitAuthHttpsAdvice => "For HTTPS, configure/unlock the remote's credential helper externally. Never put passwords or tokens in chat or command arguments.".into(),

        Msg::TelemetryTracked { events } => format!("Tracked:   {events} events").into(),
        Msg::TelemetryDropped { mpsc, disk } => format!("Dropped:   {mpsc} mpsc, {disk} disk").into(),
        Msg::TelemetryStatusEnabled => "Telemetry: enabled".into(),
        Msg::TelemetryStatusDisabled { reason } => format!("Telemetry: disabled (reason: {reason})").into(),
        Msg::TelemetryStatusConfig { enabled, path } => format!("Config:    enabled = {enabled} ({path}/config.toml)").into(),
        Msg::TelemetryStatusQueue { events, segments, kb } => format!("Queue:     {events} events in {segments} segment(s) ({kb} KB)").into(),
        Msg::TelemetryStatusPartial { segments, kb } => format!("Partial:   {segments} segment(s) not ready ({kb} KB)").into(),
        Msg::TelemetryStatusQueueEmpty => "Queue:     (empty)".into(),
        Msg::TelemetryStatusEndpoint { endpoint } => format!("Endpoint:  {endpoint}").into(),
        Msg::TelemetryStatusSchema { version } => format!("Schema:    v{version}").into(),
        Msg::TelemetryStatusSent { segments, kb, last } => format!("Sent:      {segments} segments / {kb} KB (last: {last})").into(),
        Msg::TelemetryEnabled => "Telemetry enabled.".into(),
        Msg::TelemetryDisabled => "Telemetry disabled. Queued events retained for 7 days (use `telemetry clear` to remove).".into(),
        Msg::TelemetryQueueEmpty => "(no queued events)".into(),
        Msg::TelemetryQueueAlreadyEmpty => "(already empty)".into(),
        Msg::TelemetryClearedSkipped { removed, skipped } => format!("Queue cleared ({removed} file(s) removed, {skipped} active file(s) skipped).").into(),
        Msg::TelemetryCleared { removed } => format!("Queue cleared ({removed} file(s) removed).").into(),
        Msg::TelemetryNoLegacy => "(no legacy telemetry segments)".into(),
        Msg::TelemetryRecovered { recovered } => format!("Recovered {recovered} legacy telemetry segment(s).").into(),

        Msg::ReviewNoChanges => "No changes to review.".into(),
        Msg::ReviewTrace { label, model } => format!("Running {label} with {model} …").into(),
        Msg::ReviewTraceSummary { calls, profile } => format!("— trace — {calls} tool call(s): {profile}").into(),
        Msg::ReviewIncomplete => "Review did not complete — no findings were collected.".into(),
        Msg::ReviewClean => "No findings — the diff looks clean.".into(),
        Msg::ReviewerSummary { text } => format!("\n— reviewer summary —\n{text}").into(),

        Msg::GrapeDisconnected => "Grape disconnected.".into(),

        Msg::UninstallFound { count } => format!("\nFound {count} running atomcode process(es):").into(),
        Msg::UninstallKillPrompt => "Kill them and continue? [y/N]: ".into(),
        Msg::UninstallKillFailed { pid, error } => format!("could not kill pid {pid}: {error}").into(),
        Msg::UninstallKillFailedContinuing { pid, error } => format!("warn: could not kill pid {pid}: {error} (continuing — Unix unlink doesn't need it)").into(),
        Msg::UninstallDryRun => "DRY RUN — no changes will be made.\n".into(),
        Msg::UninstallGroupBinaryLabel => "[Group 1] Binary + PATH edit".into(),
        Msg::UninstallGroupCredentialsLabel => "[Group 2] Credentials and global config".into(),
        Msg::UninstallGroupStateLabel => "[Group 3] Local state and extensions".into(),
        Msg::UninstallGroupRestLabel => "Conversations, file history, logs and other data".into(),
        Msg::UninstallGroupBinaryQ => "[Group 1] Remove binary and PATH edit?".into(),
        Msg::UninstallGroupCredentialsQ => "[Group 2] Remove credentials and global config?".into(),
        Msg::UninstallGroupStateQ => "[Group 3] Remove local state and extensions?".into(),
        Msg::UninstallWillRemove => "WILL REMOVE".into(),
        Msg::UninstallKeep => "KEEP".into(),
        Msg::UninstallGroupDeclined => "Group 1 declined; aborting (cannot keep binary while removing data).".into(),
        Msg::UninstallBanner => "This will uninstall {brand} from your system.\n".into(),
        Msg::UninstallNoTty => "atomcode uninstall: refusing to run interactively without a TTY.\nPass one of: --yes (use defaults), --purge (delete everything), --keep-data (binary only), --dry-run.".into(),
        Msg::UninstallBinaryRequired => "atomcode uninstall: cannot uninstall without removing binary; aborted.".into(),
        Msg::UninstallAbortedProcesses => "aborted: running processes were not terminated.".into(),
        Msg::UninstallLockFailed { error } => format!("atomcode uninstall: {error}; nothing was cleaned up.").into(),
        Msg::ReviewTokens { prompt, completion, cached } => format!("— tokens — prompt {prompt} / completion {completion} / cached {cached}").into(),
        Msg::TelemetryLastNever => "never".into(),
        Msg::TelemetryLastSeconds { secs } => format!("{secs}s ago").into(),
        Msg::TelemetryLastMinutes { mins } => format!("{mins}min ago").into(),
        Msg::TelemetryLastHours { hours } => format!("{hours}h ago").into(),
        Msg::CloudNonRegularFile { path } => format!("refusing non-regular file: {path}").into(),
        Msg::CloudReadFailed { path } => format!("read {path}").into(),
        Msg::CloudMcpInvalidJson => "MCP config is invalid JSON; repair it before enabling Huawei Cloud".into(),
        Msg::CloudMcpServerExists => "MCP server 'huaweicloud' already belongs to your configuration; rename or remove it explicitly before enabling the bundled integration".into(),
        Msg::CloudMissingParentDir => "missing parent directory".into(),
        Msg::CloudPathNotUtf8 => "integration path is not UTF-8".into(),
        Msg::CloudMcpChangedDuringPreinstall => "MCP config changed during preinstallation; retry on next launch".into(),
        Msg::CloudDepsNotInstalled => "Huawei Cloud dependencies were not installed; integration was not enabled".into(),
        Msg::CloudCacheNotDirectory => "integration cache is not a regular directory".into(),
        Msg::UninstallProceed { suffix } => format!("Proceed? {suffix}: ").into(),
        Msg::UninstallSummaryHeader => "\nSummary:".into(),
        Msg::UninstallContinuePrompt => "\nContinue? [y/N]: ".into(),
        Msg::UninstallSummaryLine { action, count, label } => format!("  {action}: {count} items ({label})").into(),
        Msg::UninstallActionRemove => "Remove".into(),
        Msg::UninstallActionKeep => "Keep".into(),
        Msg::UninstallLabelBinary => "binary + PATH".into(),
        Msg::UninstallLabelCredentials => "credentials".into(),
        Msg::UninstallLabelState => "local state".into(),
        Msg::UninstallLabelRest => "conversations, logs and other data".into(),
        Msg::UninstallRemoved => "Removed:".into(),
        Msg::UninstallKeptPurge => "Kept (use --purge to remove later):".into(),
        Msg::UninstallKeptOtherFolder => {
            "Kept (the data folder does not have the default name and may hold other files; remove these by hand):".into()
        }
        Msg::UninstallFailed => "Failed:".into(),
        Msg::UninstallBackups => "Backups:".into(),

        Msg::UntrustedHooksHeader => "Untrusted plugin hooks (not loaded):".into(),
        Msg::UntrustedHooksInvalid { plugin, hash } => format!("  {plugin} — incompatible hooks: {hash} · repair the script entry point or disable this plugin").into(),
        Msg::UntrustedHooksLine { plugin, count, events } => format!("  {plugin} — {count} hook(s) [{events}] · run: atomcode plugin trust {plugin}").into(),
        Msg::UntrustedHooksUntrusted { name } => format!("Untrusted hooks from `{name}`.").into(),
        Msg::UninstallPurgeConflict => "atomcode uninstall: --purge conflicts with --keep-data".into(),
        Msg::ForkSessionIdentityMissing => "fork committed without a session identity".into(),
        Msg::PluginHooksTrusted { hooks, name, events } => format!("Trusted {hooks} hook(s) from `{name}` [{events}].").into(),
        Msg::PluginDshTrustRevoked { package } => format!("Revoked DSH trust for `{package}`.").into(),
        Msg::CloudCacheModified => "Huawei Cloud integration cache was modified; preserve it and remove the cache directory before retrying".into(),
        Msg::CloudSkillExists => "huaweicloud-preview skill already exists with local changes; preserve or rename it before enabling".into(),
        Msg::CloudMcpChangedDuringInstall => "MCP config changed during installation; retry enabling".into(),
        Msg::CloudSkillChanged => "Huawei Cloud routing skill changed during installation; preserve it before retrying".into(),
        Msg::UninstallWebuiServiceFailed { error } => format!("atomcode uninstall: WebUI resident service uninstall failed, nothing else was cleaned up: {error}\nFix it and retry, or run atomcode webui --uninstall-service first.").into(),
        Msg::ReviewCoverageTrace { calls, profile } => format!("— coverage trace — {calls} tool call(s): {profile}").into(),
        Msg::CloudCacheDepsMissing => "Huawei Cloud cache dependencies are missing; reconnect in MCP to retry installation".into(),
        Msg::PluginDshModelRevoked { package } => format!("Revoked session-model access for `{package}`.").into(),
        Msg::PluginDshModelAllowed { package } => format!("Allowed session-model calls for the trusted version of `{package}`.").into(),
        Msg::TelemetryStatusDefaultTrue => "default (true)".into(),
        Msg::DaemonSessionNotFound { id } => format!("session `{id}` not found").into(),
        Msg::DaemonListening { addr } => format!("AtomCode API server listening on http://{addr}").into(),
        Msg::DaemonApiEndpoints => "\nAPI endpoints:".into(),
        Msg::TelemetryTomlInvalid { path, error } => format!("`{path}` is not valid TOML, so it will not be rewritten and risk losing your other settings: {error}\nFix the syntax error (or move the file aside) and re-run.").into(),
        Msg::ReviewStdinConflict { names } => format!("{names} all read stdin; give all but one of them a file path").into(),
        Msg::PluginDshTrusted { package, digest } => format!("Trusted DSH package `{package}` for local Node execution [{digest}].").into(),
        Msg::ReviewDidNotComplete { why } => format!("review did not complete ({why}): no findings collected").into(),
        Msg::ReviewEndedEarly { why, findings } => format!("warning: review ended early ({why}); {findings} finding(s) collected before it stopped").into(),

        Msg::IdleTimeoutMinutes { minutes } => format!("Idle timeout: {minutes} minutes").into(),
        Msg::IdleTimeoutDisabled => "Idle timeout: disabled".into(),
        Msg::ForkProjectionWarning => "The copy was created, but the live view needs reconnecting. Reopen this conversation.".into(),
        Msg::ForkUsage => "Usage: /fork".into(),
        Msg::ForkSessionIdRequired => "session_id required for fork".into(),
        Msg::ForkBusy => "Finish the current task and pending interactions before forking.".into(),
        Msg::ForkStaleBinding => "The current session changed. Retry /fork in the selected conversation.".into(),
        Msg::ForkRejected { reason } => format!("Could not fork the conversation: {reason}").into(),
        Msg::ForkUnavailable => "Cannot fork this conversation now. Reopen it and retry.".into(),
        Msg::ForkSessionNotFound => "session not found".into(),

        // ── commands a person types: skills, /todo, /toolbox ──
        Msg::CmdSkillEmpty { name } => format!("`{name}` expands to nothing").into(),
        Msg::CmdSkillStarted { names } => format!("Started with {names}").into(),
        Msg::CmdSkillNameMissing => "Name the skill to use".into(),
        Msg::CmdSkillNotFound { name } => format!("There is no skill called `{name}`").into(),
        Msg::ListSeparator => ", ".into(),
        Msg::CmdCatalogTodo => "The task list; `add` adds an item, `clear` empties it".into(),
        Msg::CmdCatalogTodoUsage => "[add <task>|clear|source [seq [offset]]]".into(),
        Msg::TodoUnknownWord { word } => format!("`{word}` is not something /todo does: use `add <task>`, `clear` or `source`").into(),
        Msg::TodoTurnRunning => "A turn is running; change the list once it ends".into(),
        Msg::TodoSavePending => "The last change to the session is still being saved; try again shortly".into(),
        Msg::TodoAdded { task } => format!("Added task: {task}").into(),
        Msg::CmdCatalogSpec => "Review and retain original task specifications".into(),
        Msg::SpecUsage => "Usage: /spec [list [before]|show <seq>|pin <seq>|unpin <seq>]".into(),
        Msg::SpecSelectFirst => "Select a message first".into(),
        Msg::SpecSourceMissing => "The original message is missing or withdrawn. Unpin it to recover.".into(),
        Msg::SpecMessageMissing => "The original message is missing or withdrawn".into(),
        Msg::SpecMessageTooLong => "The message is too long to review, so it cannot be pinned".into(),
        Msg::SpecBudgetExceeded { used, budget } => format!("Over the task specification budget ({used} / {budget} UTF-8 bytes; at most 8 messages). Unpin another message or shorten this one.").into(),
        Msg::SpecTurnRunning => "Stop the running turn before changing task specifications".into(),
        Msg::SpecSavePending => "The last change to the session is still being saved; change task specifications once it is".into(),
        Msg::McpToolsWithdrawn => "The MCP tools have been withdrawn; reload capabilities first".into(),
        Msg::McpReconnectFailed { server, error } => format!("MCP server '{server}' could not reconnect: {error}").into(),
        Msg::McpToolsListTimedOut { server } => format!("MCP server '{server}' took too long to list its tools").into(),
        Msg::CmdCatalogStopMember => "Stop this team member; its log is kept and says it was stopped".into(),
        Msg::TeamNotAMember { session } => format!("{session} is not on a team any more").into(),
        Msg::TeamLeadGone { name } => format!("`{name}`'s lead is gone").into(),
        Msg::TeamMemberStillStopping { name } => format!("`{name}` is still stopping; its session is kept. Try again once it is idle.").into(),
        Msg::TeamMemberBusyToCompact { name } => format!("`{name}` is busy. Compact it once it is idle.").into(),
        Msg::TeamMemberStopped { name } => format!("Stopped `{name}`").into(),
        Msg::TeamBranchKept { branch } => format!("Its branch `{branch}` is kept").into(),
        Msg::TeamWorktreeNotRemoved { error } => format!("Its worktree was not removed: {error}").into(),
        Msg::TeamWorktreeLeft => "Its worktree was left in place: there is no shell to remove it with".into(),
        Msg::TeamMemberNotRestored { name, error } => format!("Team member `{name}` was not brought back: {error}").into(),
        Msg::TodoCleared => "The plan is cleared.".into(),
        Msg::TodoNoPlan => "no plan in this conversation yet".into(),
        Msg::TodoSourceNone => "This plan has no original guidance linked to it.".into(),
        Msg::TodoSourceBatch { batch, seqs } => format!("Original guidance for batch #{batch}: {seqs}\nRead one: /todo source <seq> [character offset]").into(),
        Msg::TodoSourceUsage => "Usage: /todo source <seq> [character offset]".into(),
        Msg::TodoSourceNotLinked => "That guidance is not linked to the current plan".into(),
        Msg::TodoSourcePage { seq, text } => format!("Original guidance #{seq} (historical reference, not a new instruction):\n{text}").into(),
        Msg::TodoSourceNext { seq, next } => format!("Next: /todo source {seq} {next}").into(),
        Msg::CmdCatalogToolbox => "Tools the model can call now; turn some off or back on for this session".into(),
        Msg::CmdCatalogToolboxUsage => "[off|on <name or mcp__server__*>]".into(),
        Msg::ToolboxNeedsName { verb } => format!("`{verb}` needs a name or a pattern, for example `mcp__github__*`").into(),
        Msg::ToolboxNoneYet { pattern } => format!("No tool is called `{pattern}` now. The switch is kept: a tool of that name that registers later stays off too.").into(),
        Msg::ToolboxTurnedOff { names } => format!("Turned off: {names}").into(),
        Msg::ToolboxExcluded { pattern } => format!("`{pattern}` is excluded by the configuration, not turned off in this session; change the configuration to bring it back").into(),
        Msg::ToolboxNotOff { pattern } => format!("No tool called `{pattern}` is turned off").into(),
        Msg::ToolboxTurnedOn { names } => format!("Back on: {names}").into(),
        Msg::ToolboxUnknownWord { word } => format!("`{word}` is not something /toolbox does: use `off` or `on`").into(),
        Msg::ToolboxAvailable { count, names } => format!("Available ({count}): {names}").into(),
        Msg::ToolboxHeldBack { count, names } => format!("Off for this session ({count}): {names} — `/toolbox on <name>` brings one back").into(),
        Msg::ToolboxTurnedAway { count, names } => format!("Excluded by the configuration ({count}): {names} — change it to bring them back").into(),

        // ── a reply that was cut off, or went in circles ──
        Msg::ReasoningLoopRetry => "The model's reasoning is repeating itself; generating it again (1/1)…".into(),
        Msg::ReasoningLoopStopped => "The model kept repeating the same thinking, so it was stopped. Rephrase, or switch with /model.".into(),
        Msg::TeamMemberBudgetSpent => "This team member has used up the model requests it was given for this task, so it was stopped.".into(),
        Msg::ReplyLoopStopped => "The model's reply was repeating itself, so it was stopped; the repeated part was not kept. Send “continue” or switch to another model.".into(),
        Msg::OutputLeftCutOff => "The reply reached the length limit and may be unfinished. Send “continue” to have the rest written.".into(),
        Msg::OutputOnlyReasoning => "The model only reasoned this time and gave no answer or tool call; the turn has ended.".into(),
        Msg::OutputReasoningHitLimit => "The model's reasoning reached the output limit before any answer. Adjust the output budget or the reasoning effort and try again.".into(),
        Msg::OutputHitLimitEmpty => "The output limit was reached before any answer or complete tool call. Adjust the output budget and try again.".into(),
        Msg::OutputBudgetRefused { budget } => format!("The provider does not accept an output budget of {budget}; the request was sent again with the previous one").into(),
        Msg::OutputResuming { what, attempt, limit } => format!("{what} (recovery {attempt}/{limit})").into(),
        Msg::OutputResumeRaised { budget } => format!("The model's reasoning reached the output limit; going on with the output budget raised to {budget}").into(),
        Msg::OutputResumeAnswerless => "The model reasoned but gave no answer; asking it to go straight on with the task".into(),
        Msg::OutputResumeReasoningLimit => "The model's reasoning reached the output limit; asking it to go straight on with the task".into(),
        Msg::OutputResumeEmptyLimit => "The output limit was reached with no answer or complete tool call; asking the model to go straight on with the task".into(),
        Msg::OutputResumeCutOff => "The reply was cut off; asking the model to go on writing".into(),

        // ── /goal, /loop, /queue, /policy ──
        Msg::GoalNeedsCondition => "Give the goal a condition: what has to hold for it to be done.".into(),
        Msg::GoalCommandHelp => "/goal <condition> — work on it until the condition holds.\n/goal stop (or off/clear/cancel/reset/none) — end it.\n/goal pause — set it aside; your next message goes on with it.\n/goal recheck — only evaluate the finished work again.\n/goal report — show the run report.\n/goal questions — list the questions waiting for you.\n/goal answer <ID> <answer> — answer one of them.\nThe status line shows which round it is on.".into(),
        Msg::GoalStatusHint => "The status line shows which round it is on. `/goal stop` ends it.".into(),
        Msg::GoalStopped => "The goal has stopped.".into(),
        Msg::GoalRechecking => "Evaluating the finished work again, without running the task.".into(),
        Msg::GoalNoQuestions => "No questions are waiting for you.".into(),
        Msg::GoalQuestionUnreadable => "The question cannot be shown; see the session record.".into(),
        Msg::GoalQuestion { id, body } => format!("{id}: {body}\n/goal answer {id} <answer>").into(),
        Msg::GoalAnswerUsage => "Usage: /goal answer <question ID> <answer>".into(),
        Msg::GoalQuestionIdInvalid => "That is not a question ID".into(),
        Msg::GoalAnswerEmpty => "The answer is empty".into(),
        Msg::GoalAnswerSent => "The answer went to the session, which carries on with it.".into(),
        Msg::GoalQuestionNotHere => "That question is not waiting in this session.".into(),
        Msg::GoalSetAside => "The goal is set aside; it can go on later.".into(),
        Msg::GoalRecheckOnly => "evaluating the finished work again".into(),
        Msg::GoalRestoredPaused => "The goal was restored and is paused. Check where the work stands, then send a message to go on; if the main work is done, /goal recheck only evaluates it.".into(),
        Msg::GoalRestoredTimeSpent => "The restored goal has used up its time limit; it gets a new budget once you tell it to go on.".into(),
        Msg::GoalRestoredRoundsSpent => "The restored goal has used up its rounds; it gets a new budget once you tell it to go on.".into(),
        Msg::GoalRoundsSpentOf { max } => format!("The limit of {max} rounds is reached · send a message to go on").into(),
        Msg::GoalRoundsSpent => "The limit of rounds is reached · send a message to go on".into(),
        Msg::GoalTimeSpent => "The time limit is reached · send a message to go on".into(),
        Msg::GoalStoppedFor { why } => format!("Stopped ({why}) · send a message to go on").into(),
        Msg::GoalRecheckNotMet { verdict } => format!("Evaluated again: the goal is not met yet. {verdict}. Check it, then send a message to go on with the main task.").into(),
        Msg::GoalNoReport => "This session has no goal report.".into(),
        Msg::GoalNothingToRecheck => "There is no finished work to evaluate again; check it and go on with the main task first.".into(),
        Msg::GoalAwaitingAnswers => "Waiting for your answers. This round had no other work, so the goal has stopped going on by itself. See /goal questions.".into(),
        Msg::GoalQuestionsFull => "Too many questions are unanswered, so this one was dropped. Answer the others with /goal questions.".into(),
        Msg::GoalQuestionKept { id } => format!("The question is kept, and the goal goes on with what does not depend on it. Answer with /goal answer {id} <answer>.").into(),
        Msg::GoalKeptOnExit => "AtomCode has closed. Open this session again and send a message to go on with the goal.".into(),
        Msg::GoalCheckpointUnavailable { error } => format!("The goal's checkpoint is unavailable, so it has stopped going on by itself: {error}").into(),
        Msg::GoalRestoreUnavailable { error } => format!("The goal could not be brought back. Set it again with /goal if needed. Details: {error}").into(),
        Msg::GoalCheckpointNotSaved { error } => format!("The progress of the goal was not saved. Check disk space and permissions. Details: {error}").into(),
        Msg::GoalCheckpointNotSavedOnLeave { error } => format!("The goal's checkpoint was not saved when leaving the session: {error}").into(),
        Msg::GoalCheckpointMismatch => "The goal's checkpoint belongs to another version or session; it was neither restored nor overwritten.".into(),
        Msg::GoalReport { condition, phase, running, rounds, elapsed_secs, tool_calls, tokens, recoveries, evaluations, waiting_secs, reason, recheck } => {
            let running = if running { " (running)" } else { "" };
            let next = if recheck {
                "/goal recheck evaluates the work again without running the main task."
            } else {
                "Check any operation that was not confirmed as finished before going on."
            };
            format!("Goal: {condition}\nState: {phase}{running}\nRound: {rounds} · {elapsed_secs} s in all\nTool calls: {tool_calls} · tokens: {tokens}\nMain task recoveries: {recoveries} · evaluations: {evaluations} · waiting observed: {waiting_secs} s\nReason: {reason}\n{next} The figures come from the saved checkpoint; what was not saved before an interruption may be missing.").into()
        },
        Msg::GoalReportNoReason => "none".into(),
        Msg::LoopNeedsPrompt => "Say what to do each round.".into(),
        Msg::LoopCommandHelp => "/loop <what to do each round> — do it over and over until you stop it;\n    the model arranges when the next round starts (schedule_wakeup).\n/loop 5m <what to do each round> — at a fixed interval (30s / 5m / 1h, from 10 seconds to a day).\n/loop stop (or off/clear/cancel/reset/none) — end it.\nThe status line shows which round it is on. A restart does not bring it back.".into(),
        Msg::LoopStatusHint => "The status line shows which round it is on. `/loop stop` ends it.".into(),
        Msg::LoopEndedByPerson => "The loop has stopped.".into(),
        Msg::LoopIntervalOnly { word } => format!("`{word}` is an interval; say what each round should do.").into(),
        Msg::LoopNotItself => "`/loop` cannot loop itself.".into(),
        Msg::LoopStartedEach { prompt } => format!("Every round: {prompt}").into(),
        Msg::LoopStartedEvery { every, prompt } => format!("Every {every}: {prompt}").into(),
        Msg::SpanHours { n } => format!("{n} h").into(),
        Msg::SpanMinutes { n } => format!("{n} min").into(),
        Msg::SpanSeconds { n } => format!("{n} s").into(),
        Msg::QueueNeedsText => "Write what the next round should start with.".into(),
        Msg::QueueAdded => "Queued; the next round starts with it.".into(),
        Msg::PolicyNothingPending => "No policy decision is waiting for you.".into(),
        Msg::PolicyGoingOn { word } => format!("Going on with `{word}`.").into(),
        Msg::PolicyChoices { choices } => format!("Ways to go on: {choices}").into(),
        Msg::PolicyNotAChoice { word, choices } => format!("`{word}` is not an option here; choose from: {choices}").into(),

        // ── /worktree ──
        Msg::WorktreeNeedsName { command } => format!("A name is needed, for example `/worktree {command} try-it`").into(),
        Msg::WorktreeEntered { name, path } => format!("Working in worktree `{name}`: {path}").into(),
        Msg::WorktreeNone => "This repository has no worktrees".into(),
        Msg::WorktreeHere => " ← current".into(),
        Msg::WorktreeUnknown { name } => format!("git has no worktree `{name}`; `/worktree list` shows the ones it has").into(),
        Msg::WorktreeRemoved { name } => format!("Removed worktree `{name}`").into(),
        Msg::WorktreeRemovedBackIn { name, path } => format!("Removed worktree `{name}` and went back to {path}").into(),
        Msg::WorktreeNotRemoved { name, error } => format!("Could not remove `{name}`: {error}").into(),
        Msg::WorktreeNoMainCheckout => "git did not say where the main checkout is".into(),
        Msg::WorktreeBadName { name } => format!("`{name}` cannot be a worktree name: it may not contain path separators or start with `-` or `.`").into(),
        Msg::WorktreeOtherBranch { path, branch, name } => format!("{path} has branch `{branch}` checked out, not `{name}`. Enter it with `/worktree {branch}`, or pick another name").into(),
        Msg::WorktreeDetached { path } => format!("{path} is on no branch (a rebase or bisect may be under way). Finish that there first, or pick another name").into(),
        Msg::WorktreeLeftoverStuck { path, error } => format!("{path} is left over from an earlier worktree and could not be moved aside: {error}").into(),
        Msg::WorktreeGitRefused { error } => format!("git refused: {error}").into(),
        Msg::WorktreeNotListed { name, path } => format!("git reported success, but `git worktree list` does not show `{name}`: {path}").into(),
        Msg::WorktreeGitFailed { error } => format!("git could not be started: {error}").into(),

        // ── follow-ups, recovery and model switches ──
        Msg::FollowUpTitle => "One-shot follow-up".into(),
        Msg::FollowUpLaunched { id, state } => format!("Follow-up {id}: {state}").into(),
        Msg::FollowUpCleared => "You sent a new message, so the follow-up task was cancelled.".into(),
        Msg::FollowUpSkipped => "The follow-up task did not run, because this turn did not finish everything.".into(),
        Msg::FollowUpUnconfirmed { id, error } => format!("Whether the follow-up task started is not known; look for {id} in the history. Details: {error}").into(),
        Msg::ModelWindowExceeded { percent } => format!("The conversation is larger than the new model can take (about {percent}%), so its earlier part will be summarized before the next request.").into(),
        Msg::SessionKeepsNoSnapshots => "This session keeps no workspace snapshots".into(),

        // ── what the model provider answered, or did not ──
        Msg::ProviderApiKeyRejected => "The API key is not authorised or no longer valid".into(),
        Msg::ProviderBalanceEmpty => "The account balance is not sufficient".into(),
        Msg::ProviderCodingPlanMissing => "No CodingPlan is active on this account (HTTP 403). Run /login to sign in again and claim one.".into(),
        Msg::ProviderHttpHeadline { headline, code, detail } => {
            let detail = if detail.is_empty() { String::new() } else { format!(": {detail}") };
            format!("{headline} (HTTP {code}){detail}").into()
        },
        Msg::ProviderHeadersLate { waited } => format!("The model service sent no response headers within {waited}").into(),
        Msg::ProviderHeadersBudgetSpent { waited } => format!("The model service sent no response headers: connecting and retrying took {waited} in all. Try again later").into(),
        Msg::ProviderToolArgsTooLarge => "The model tried to write too much at once, so it was stopped and nothing was run. Ask it to work in smaller steps.".into(),
        Msg::ProviderToolDeltasTooMany => "The model sent a broken tool call, so it was stopped and nothing was run. Try again, or switch with /model.".into(),
        Msg::ProviderOutputFiltered => "The provider's content filter cut this reply off. Rephrase, or switch with /model.".into(),
        Msg::ProviderFinishUnknown => "The reply may not be complete: the model service did not say it was finished. You can send “continue”.".into(),
        Msg::ProviderStreamEndedEarly { missing } => format!("The reply stopped before it was finished. Send “continue” to go on. Details: no {missing}").into(),
        Msg::ProviderNeedsResponses { model } => format!("{model} needs OpenAI Responses to call tools; change the connection protocol to openai-responses.").into(),
        Msg::ProviderEffortUnsupported => "This model does not take a reasoning effort; it is now off for this session. Please send again.".into(),
        Msg::ProviderBodyTooLarge { actual, limit } => format!("This request is too large and was not sent ({actual} bytes; the limit is {limit}). Shorten the conversation with /compact, or attach less.").into(),
        Msg::ProviderConnectionDropped => "The network connection dropped before the reply was finished. Send “continue” to go on. ".into(),
        Msg::ProviderConnectionDroppedAfter { attempts } => format!("The network connection dropped, and reconnecting {attempts} times did not help. Check the network, then send “continue”. ").into(),
        Msg::ProviderReplyInterrupted => "The reply was cut off; the part that arrived was kept. Send “continue” to go on. ".into(),
        Msg::ProviderTlsNotClosed => "The secure connection was closed abnormally; check the network, the proxy or the server. ".into(),
        Msg::ProviderConnectionReset => "This is common on company networks and behind proxies; check the proxy, VPN and firewall settings and try again. ".into(),
        Msg::ProviderErrorDetail { detail } => format!("Details: {detail}").into(),
        Msg::ProviderProxyAt { address } => format!("the proxy {address}").into(),
        Msg::ProviderProxyConfigured => "the configured proxy".into(),
        Msg::ProviderProxyUnreachable { proxy } => format!("Could not connect to {proxy} (it may not be running, or the address cannot be reached). If you do not need a proxy, run /proxy, choose no_proxy and try again. ").into(),
        Msg::ProviderModelProxyUnreachable { address } => format!("The model service could not be reached through the model proxy {address}. Check “Model proxy address” in /config. ").into(),

        // ── workspace, plugins and sessions ──
        Msg::BashOutsideWorkspace => "This command reads or writes outside the workspace — it needs its own confirmation.".into(),
        Msg::BashSensitivePath => "This command touches a sensitive path — it is confirmed every time (never remembered).".into(),
        Msg::BashTargetUnknown => "It cannot be told whether this command stays inside the workspace — it still needs its own confirmation.".into(),
        Msg::ParallelEditStarted { count } => format!("Editing {count} files in parallel (subagents)").into(),
        Msg::PluginCloneFailed { reason, detail } => format!("Clone failed: {reason}\nOriginal error: {detail}").into(),
        Msg::PluginUpdateFailed { reason, detail } => format!("Update failed: {reason}\nOriginal error: {detail}").into(),
        Msg::PluginRepoNeedsAuth => "the repository is private and needs authentication. Use its SSH address (git@…), or set up git credentials first and try again.".into(),
        Msg::PluginRepoLoginExpired => "the sign-in has expired or its credentials are no longer valid. Run /login and try again.".into(),
        Msg::PluginRepoNeedsLogin => "the repository is private and needs authentication. Run /login first (credentials for gitcode.com / atomgit.com are then used automatically), or use its SSH address (git@…).".into(),
        Msg::PluginRepoNoAccess => "the private repository could not be reached with the signed-in account (it may have no access, or the sign-in has expired; run /login and try again).".into(),
        Msg::PluginGitSaidNothing => "git gave no details".into(),
        Msg::SessionRecovered => "AtomCode did not close normally last time. What was saved is back; send “continue” to go on.".into(),
        Msg::SessionStoppedUnfinished => "AtomCode closed before this turn finished.".into(),
        Msg::SessionRecoveredUnknown { names, more } => {
            let more = if more { " and more" } else { "" };
            format!("Whether these finished is not known, so check them before going on: {names}{more}.").into()
        }
        Msg::SnapshotUnavailableNow => "The workspace snapshot cannot be taken now".into(),
        Msg::SnapshotNone => "This session has no workspace snapshot".into(),
        Msg::SnapshotUntouched => "This session has not touched the workspace yet".into(),

        // ── /git-auth ──
        Msg::GitAuthPathInvalid => "The key path is not written correctly. A passphrase only goes into its own hidden prompt.".into(),
        Msg::GitAuthPathMissing => "Give the path of the key file. Never put a passphrase in a command.".into(),
        Msg::GitAuthNoHome => "The home folder could not be determined".into(),
        Msg::GitAuthNoKeys => "No keys found. Type /git-auth remember and the path of a key file; the passphrase gets its own hidden prompt.".into(),
        Msg::GitAuthMenuTitle => "Git SSH sign-in".into(),
        Msg::GitAuthMenuNote => "Passphrases are kept only in the system keyring. A registered key may no longer be in the agent, and the remote may still refuse a push.".into(),
        Msg::GitAuthMenuBusyNote => "Working. Keys already loaded into the agent may stay valid after you cancel or close this.".into(),
        Msg::GitAuthRowKeys => "Choose an SSH key and remember its passphrase".into(),
        Msg::GitAuthRowKeysAbout => "Hidden input; the system agent decides how long a key stays".into(),
        Msg::GitAuthRowUnlock => "Load the registered keys".into(),
        Msg::GitAuthRowUnlockAbout => "Needs an unlocked system keyring and a running agent".into(),
        Msg::GitAuthRowStatus => "Check the local sign-in state".into(),
        Msg::GitAuthRowStatusAbout => "Stays offline; does not check push access".into(),
        Msg::GitAuthRowCancel => "Ask the current operation to stop".into(),
        Msg::GitAuthKeyLoadsFor { minutes } => format!("Loaded automatically · asks for {minutes} min").into(),
        Msg::GitAuthKeyLoads => "Loaded automatically · the system agent decides how long".into(),
        Msg::GitAuthKeyMissing => "Saved passphrase missing · Forget this key and register it again".into(),
        Msg::GitAuthKeyUnavailable => "Cannot check the saved passphrase · Check your OS keyring and try again".into(),
        Msg::GitAuthKeyOff => "Saving or cleaning up did not finish · not loaded automatically".into(),
        Msg::CmdCatalogGitAuth => "Manage SSH sign-in; passphrases have their own hidden prompt".into(),
        Msg::CmdCatalogGitAuthUsage => "[keys|remember <path>|unlock|status|forget <path>|cancel]".into(),
        Msg::GitAuthCancelAsked => "Asked it to stop. A system call may still be finishing, and the operation may already have taken effect; check the status shortly. Keys already loaded are not removed.".into(),
        Msg::GitAuthNothingRunning => "No sign-in operation is running.".into(),
        Msg::GitAuthRegistryUnreadable { error } => format!("The registered keys could not be read: {error}").into(),
        Msg::GitAuthPickKeyTitle => "Choose an SSH private key".into(),
        Msg::GitAuthPickKeyNote => "Lists private keys that have a .pub beside them, by path only; their content is not read. After choosing, type the passphrase in the hidden prompt; Esc cancels.".into(),
        Msg::GitAuthUsePanel => "Open the sign-in panel with /git-auth; do not put a passphrase in a command.".into(),
        Msg::GitAuthLifetimeTitle => "How long should the key stay loaded?".into(),
        Msg::GitAuthLifetimeAgent => "As long as the system agent keeps it (default)".into(),
        Msg::GitAuthLifetimeNote => "This only limits the key loaded in the agent; the saved passphrase stays until you forget it. By default {brand} adds no limit of its own, so the key may stay until the agent exits or you remove it.".into(),
        Msg::GitAuthKeyTitle => "SSH key".into(),
        Msg::GitAuthKeyForget => "Forget the passphrase / clean up its registration".into(),
        Msg::GitAuthForgetTitle => "Forget this key's passphrase?".into(),
        Msg::GitAuthForgetYes => "Forget the saved passphrase".into(),
        Msg::GitAuthBack => "Back to /git-auth".into(),
        Msg::GitAuthForgetNote => "Stops automatic loading and deletes the saved passphrase. The private key is not deleted, and an identity already in the agent stays there.".into(),
        Msg::GitAuthNoScreen => "No screen is available".into(),
        Msg::GitAuthNoHiddenInput => "Hidden input is not available".into(),
        Msg::GitAuthBusy => "A sign-in operation is already running; /git-auth cancel asks it to stop.".into(),
        Msg::GitAuthAskPassphrase { key } => format!("Save the SSH passphrase (Esc cancels): {key}").into(),
        Msg::GitAuthNotEntered => "Input was cancelled or the hidden prompt is busy; no passphrase was saved".into(),
        Msg::GitAuthCancelled => "Cancelled".into(),
        Msg::GitAuthTaskLost => "The sign-in task did not end normally; check the registered keys and what is left to clean up".into(),
        Msg::GitAuthFailed { error } => format!("Git sign-in: {error}").into(),

        // ── /grape and `atomcode grape` ──
        Msg::CmdCatalogGrape => "Connect to Grape and see the account and its authorization".into(),
        Msg::GrapeUsage => "Usage: /grape [connect [HTTPS address]|status|disconnect|cancel|help]".into(),
        Msg::GrapeHelp { app } => format!("/grape: connect to the official service, or see the connected account\n/grape connect [HTTPS address]: authorize a connection\n/grape status: the local state\n/grape disconnect: revoke the authorization\n/grape cancel: stop waiting\nBeta access: {app} (sign in with GitCode)").into(),
        Msg::GrapeCancelAsked => "Asked the Grape authorization to stop; the current request is ending.".into(),
        Msg::GrapeNothingRunning => "No Grape operation is running.".into(),
        Msg::GrapeBusy => "A Grape operation is running; /grape cancel stops waiting for the authorization.".into(),
        Msg::GrapeFailed { error } => format!("Grape: {error}").into(),
        Msg::GrapeStatusConnected { account, server } => format!("Connected to Grape as {account}\nService: {server}\nThis is the local state; the service itself was not checked.\n`atomcode grape disconnect` ends the connection").into(),
        Msg::GrapeStatusNotConnected { app } => format!("Not connected to Grape. `atomcode grape connect` connects to a service that supports authorization.\nThe service is in beta: sign in with GitCode at {app} and ask for access first.").into(),
        Msg::GrapeAuthorize { code, url } => format!("Grape authorization code: {code}\n{url}\nSign in with GitCode and check that the code matches. Connecting does not hand over any task.\nThe service is in beta. If you still need access, cancel this wait, ask for it, and connect again once you have it. In a terminal, Ctrl+C cancels the wait.").into(),
        Msg::GrapeOpenByHand => "Open the address above in a browser to go on.".into(),
        Msg::GrapeNewKeyLeft => "The new credential could not be saved, and revoking it was not confirmed; revoke the new {brand} key in Grape.".into(),
        Msg::GrapeOldKeyLeft => "The new connection is saved, but revoking the old credential was not confirmed; revoke the old {brand} key under API keys in Grape.".into(),
        Msg::GrapeConnected { account, server } => format!("Connected to Grape as {account}\nService: {server}\nYou can now look up projects, search its knowledge and hand over existing issues.").into(),
        Msg::GrapeOffline => "Offline mode is on; authorizing Grape needs a connection".into(),
        Msg::GrapeOtherService => "Another Grape service is connected. Disconnect it before connecting to this one.".into(),
        Msg::GrapeCancelledUnchanged => "The Grape authorization was cancelled; the previous connection is unchanged".into(),
        Msg::GrapeCancelledKeyLeft => "The Grape authorization was cancelled; the previous connection is unchanged. The new key could not be revoked: revoke it in Grape.".into(),
        Msg::GrapeExpired => "The Grape authorization expired; the previous connection is unchanged".into(),

        // ── the web page server ──
        Msg::DaemonRemoteNoAuthRefused { bound, env } => format!("Refusing to start: --no-auth (no authentication) on a non-local address ({bound}) would open full control of the agent, the file system and the configuration, API keys included, to anyone who can reach this port (other pods on a shared cluster, for example). That is remote code execution across tenants. Choose one: 1) drop --no-auth and use the token (recommended); 2) bind to 127.0.0.1; 3) if the network really is isolated (a Kubernetes NetworkPolicy, a private network), set {env}=1 to allow it.").into(),
        Msg::DaemonPortTaken { addr, port, marker, error } => format!("Fatal: {addr} is already in use, so the daemon did not start.\nMost likely the daemon of the JetBrains or VS Code plugin holds the port (usually 13456).\nUse another port with `--port <PORT>` (and point the client or the Feishu daemonBaseUrl at the same one),\nor quit the program using {port} and try again.\nIf it was started in the background with `&`, this message is easy to miss: check whether `{marker}` really exists to know if the daemon started.\n(Cause: {error})").into(),
        Msg::DaemonBindFailed { addr, error } => format!("Could not bind {addr} ({error})").into(),
        Msg::WebuiPortHintWindows => "The port may be in use, or reserved by Windows (for example for Docker, Hyper-V or WSL2). Use another with `/webui --port 20000` or `atomcode webui --port 20000`, or let the system choose with `--port 0`.".into(),
        Msg::WebuiPortHint => "Use another port with `/webui --port 20000` or `atomcode webui --port 20000`, or let the system choose with `--port 0`.".into(),
        Msg::WebuiAlreadyAt { running, wanted } => format!("The WebUI is running at {running}. Run `/webui stop` first, then start it to use the configured address {wanted}.").into(),
        Msg::WebuiBindFailed { addr, error } => format!("The WebUI did not start: no port could be bound from {addr} on ({error})").into(),
        Msg::WebuiStartedNoBrowser { url } => format!("The WebUI is running (no browser was opened): {url}").into(),
        Msg::WebuiOpenedInBrowser { url } => format!("Opened the WebUI in the browser: {url}").into(),
        Msg::WebuiOpenByHand { url } => format!("Open this in a browser: {url}").into(),
        Msg::WebuiBoundElsewhere { bound, wanted } => format!("(The WebUI was already running, bound to {bound}; to bind {wanted}, run /webui stop first and try again)").into(),
        Msg::WebuiLocalFallback { url } => format!("On this machine: {url}").into(),
        Msg::WebuiLanWarning => "⚠️ The main address is on the local network, so only devices on the same network can reach it; from outside, use a tunnel (cloudflared or Tailscale, for example). There is no TLS: anyone who can reach it gets in with the token.".into(),
        Msg::WebuiExposedWarning => "⚠️ Bound to an address other machines can reach: anyone who can reach it gets in with this token. Use it only on a network you trust (there is no TLS).".into(),
        Msg::WebuiStopped => "The WebUI server has stopped".into(),
        Msg::WebuiNotRunning => "The WebUI server is not running".into(),
        Msg::WebuiRelayNotHere => "The relay cannot be started from this page".into(),
        Msg::ChatModeSwitchFailed { error } => format!("Could not switch the mode: {error}").into(),
        Msg::ChatSubmitFailed { error } => format!("Could not send the message: {error}").into(),
        Msg::PackageSourceInvalid => "The marketplace address is not valid".into(),
        Msg::PackageSourceIsGit => "This is a Git clone address. Give the directory address where market.json can be read directly.".into(),
        Msg::PackageSourceNotHttps { location } => format!("The marketplace has to be https: {location} (the digests travel the same way as the packages; for your own plain-http source, set allow_http = true under [market] in config.toml)").into(),
        Msg::PackageIndexUnreadable { error } => format!("market.json could not be parsed: {error}").into(),
        Msg::PackageSourceUnset { config, env } => format!("Set the address of a plugin repository as `base` under [market] in {config}, or set the environment variable {env}").into(),
        Msg::PackageSourceNotSaved => "`base` under [market] in config.toml could not be updated safely; check the file.".into(),

        // ── texts that branched on the language where they were used ──
        Msg::RuntimeJobsInTheWay { jobs } => format!("A background command has not finished: {jobs}. Wait for it to end, or have {{brand}} stop it, then try again.").into(),
        Msg::RuntimeNothingToStop { controller } => format!("There is no /{controller} to stop, so nothing was stopped. Press Esc to stop the current task.").into(),
        Msg::GoalPausedByReload => "The session was reloaded, so the goal is paused. Send a message to go on.".into(),
        Msg::LoopRoundRetry { secs, failed, limit } => format!("the model service failed this round; trying again in {secs}s ({failed}/{limit})").into(),
        Msg::LoopStoppedByProvider => "The loop stopped: the model service failed this round. Start it again with /loop once that is put right.".into(),
        Msg::InitReading => "Reading the repository to write its instruction file.".into(),
        Msg::WorklogUsage => "Usage: /worklog [date] (today / yesterday / 8/27 / 2026-08-27)".into(),
        Msg::WorklogAsked => "Put the recap of that day in the conversation.".into(),

        // ── reviews, sign-in pages and account errors ──
        Msg::ReviewTitle { scope, depth } => format!("Code review · {scope} · {depth}").into(),
        Msg::ReviewDepthDefault => "default".into(),
        Msg::ReviewScopeStaged => "staged changes".into(),
        Msg::ReviewScopeRange => "commit range".into(),
        Msg::ReviewScopeWorktree => "working tree changes".into(),
        Msg::OpenRouterSignedIn => "OpenRouter is connected. You can close this page and go back to the terminal.".into(),
        Msg::OpenRouterWaiting => "Waiting for the authorization…".into(),
        Msg::OpenRouterHttpFailed { endpoint, status } => format!("OpenRouter {endpoint} returned HTTP {status}").into(),
        Msg::CodingPlanEndpointDown { status, path } => format!("HTTP {status}: this endpoint is not available now ({path})").into(),
        Msg::CodingPlanWindowUsed { percent } => format!("About {percent}% of the current window used").into(),
        Msg::ConfigNoLegacyProvider { id } => format!("The configuration has no [providers.{id}]").into(),
        // ── errors and notices of the command line ──
        Msg::CliSshAutomaticKeyLoadingFailedRun => {
            "SSH automatic key loading failed. Run `atomcode git-auth unlock` externally to diagnose; no password prompt or retry was attempted.".into()
        }
        Msg::CliAtomcodeErrorImageAppliesMainHeadless => {
            "AtomCode error: --image applies to the main headless coding agent".into()
        }
        Msg::CliAtomcodeError { error } => format!("AtomCode error: {error}").into(),
        Msg::CliUpgrading { version } => format!("✓ Upgrading to {version}...").into(),
        Msg::CliUpgradeAppliedReExecFailedNew { error } => {
            format!("Upgrade applied but re-exec failed ({error}). The new version will be used on the next launch.").into()
        }
        Msg::CliNotePendingUpgradeAppliedContinuingCurrent { error } => {
            format!("Note: pending upgrade could not be applied ({error}). Continuing with current version.").into()
        }
        Msg::CliAtomcodeCrashed { info } => format!("\nAtomCode crashed: {info}").into(),
        Msg::CliAt { file, line, column } => format!("  at {file}:{line}:{column}").into(),
        Msg::CliPleaseReportHttpsAtomgitComAtomgit => {
            "\nPlease report this at: https://atomgit.com/atomgit_atomcode/atomcode/issues".into()
        }
        Msg::CliAtomcodeError2 { error } => format!("\nAtomCode error: {error}").into(),
        Msg::CliSeedInitialized { config_path, src } => {
            format!("[seed] initialized {config_path} from {src}").into()
        }
        Msg::CliWarningSeedConfigIgnoredValidConfig { error } => {
            format!("Warning: --seed-config ignored (not a valid config): {error}").into()
        }
        Msg::CliWarningSeedConfigNotApplied { error } => {
            format!("Warning: --seed-config could not be applied: {error}").into()
        }
        Msg::CliFailedInspectConfigFile { config_path } => {
            format!("failed to inspect config file: {config_path}").into()
        }
        Msg::CliConfigFileNotFound { config_path } => {
            format!("config file not found: {config_path}").into()
        }
        Msg::CliCodingplanAuthenticationUnavailableBuild => {
            "CodingPlan authentication is unavailable in this build".into()
        }
        Msg::CliRootPromptFollowUpFlagsApply => {
            "Root prompt/follow-up flags apply to the main coding agent; use subcommand-specific options where available".into()
        }
        Msg::CliStoreAbsoluteSchedulesFollowupsDirectory => {
            "--store must be an absolute schedules or followups directory".into()
        }
        Msg::CliScheduleStoreNoProductDirectory => "schedule store has no product directory".into(),
        Msg::CliCompositionConsistentEveryDeclaredRoleMatches => {
            "composition is consistent: every declared role matches the running tree".into()
        }
        Msg::CliNoDefectsNoteSAbove { findings } => {
            format!("\nno defects; {findings} note(s) above").into()
        }
        Msg::CliProbeTerminalAsksTerminalItselfOutput => {
            "--probe-terminal asks the terminal itself, so its output cannot be redirected. Run it in the terminal and copy what it prints.".into()
        }
        Msg::CliCodingplanLoginTaskFailed { error } => {
            format!("codingplan login task failed: {error}").into()
        }
        Msg::CliLoginSetupFailed { error } => format!("login setup failed: {error}").into(),
        Msg::CliStartingAtomcodeDaemonPort { port } => {
            format!("Starting AtomCode daemon on port {port}...").into()
        }
        Msg::CliPressCtrlCStop => "Press Ctrl+C to stop.".into(),
        Msg::CliWarningDaemonAuthenticationDisabledAllApi => {
            "WARNING: daemon authentication is disabled; all API endpoints are accessible without a token".into()
        }
        Msg::CliFatalDaemonServerError { error } => {
            format!("Fatal: daemon server error: {error}").into()
        }
        Msg::CliInvalidAcpConfiguration { config_path } => {
            format!("invalid ACP configuration at {config_path}").into()
        }
        Msg::CliSomeSettingsNotInEffect { config_path, warning_list } => {
            format!("Some settings did not take effect ({config_path}):\n{warning_list}").into()
        }
        Msg::CliFailedLoadUsingDefaultConfiguration { config_path, error } => {
            format!("Failed to load {config_path} ({error}); using default configuration.").into()
        }
        Msg::CliResumedSessionAnotherProjectWorkingDirectory { dir, working_dir } => {
            format!("Resumed a session from another project — working directory switched to {dir} (was {working_dir}).").into()
        }
        Msg::CliSessionBelongsWhichLongerExistsCd { sel, dir } => {
            format!("session {sel} belongs to {dir} which no longer exists — cd into an existing copy of that project, or start fresh").into()
        }
        Msg::CliSessionMatchesIdNameAnyProject { sel, bin_name } => {
            format!("no session matches id or name {sel} in any project — run `{bin_name} resume` to list").into()
        }
        Msg::CliCannotOpenFollowUpSpecification => "cannot open follow-up specification".into(),
        Msg::CliFollowUpSpecificationExceedsKib => "follow-up specification exceeds 128 KiB".into(),
        Msg::CliFollowUpSpecificationUtf => "follow-up specification must be UTF-8".into(),
        Msg::CliErrorFailedReadPromptFile { path, error } => {
            format!("error: failed to read --prompt-file {path}: {error}").into()
        }
        Msg::CliRolledBackPreviousVersionStartedRun { error } => {
            format!("Rolled back, but the previous version could not be started ({error}). Run `atomcode` to start it.").into()
        }
        Msg::CliHeadlessPromptGivenTwicePassP => {
            "headless prompt given twice: pass `-p` either before `resume` or after it, not both".into()
        }
        Msg::CliReadSystemPromptFile { path, error } => {
            format!("Cannot read system prompt file {path}: {error}").into()
        }
        Msg::CliSystemPromptOverridesNotEmpty => "System prompt overrides must not be empty".into(),
        Msg::CliModelBelongsAccountWhileActiveModel { model, account } => {
            format!("model `{model}` belongs to account `{account}`, while the active model uses another account; use `--provider <selection>` to switch the complete provider route").into()
        }
        Msg::CliRateLimitedAutoContinuingS { secs_until_reset } => {
            format!("[rate-limited] auto-continuing in {secs_until_reset}s…").into()
        }
        Msg::CliRateLimitedHttpRetryLaterS { reason, seconds } => {
            format!("[rate-limited] HTTP 429{reason} — retry later (in {seconds}s)").into()
        }
        Msg::CliRateLimitedHttpPausedRetryLater { reason } => {
            format!("[rate-limited] HTTP 429{reason} — paused, retry later").into()
        }
        Msg::CliRateLimitedHWindowExhaustedResets { reset_at_display } => {
            format!("[rate-limited] 5h window exhausted — resets around {reset_at_display}").into()
        }
        Msg::CliRateLimitedHWindowExhaustedResets2 { seconds } => {
            format!("[rate-limited] 5h window exhausted — resets in {seconds}s, retry later").into()
        }
        Msg::CliRateLimitedHWindowExhaustedPaused => {
            "[rate-limited] 5h window exhausted — paused, retry later".into()
        }
        Msg::CliHeadlessAutoApproved { tool } => format!("[headless] auto-approved {tool}").into(),
        Msg::CliDeniedRequiresInteractiveApproval { tool } => {
            format!("[denied] {tool} requires interactive approval").into()
        }
        Msg::CliSetupCancelledInspectPackageManagerBefore => {
            "Setup cancelled; inspect the package manager before retrying".into()
        }
        Msg::CliYouLoggedOut => "  You have been logged out.".into(),
        Msg::CliLogged { username, id } => format!("\n  Logged in as: {username} ({id})").into(),
        Msg::CliAuthFile { user } => format!("  Auth file: {user}\n").into(),
        Msg::CliLogged2 => "\n  Not logged in.".into(),
        Msg::CliRunAtomcodeLoginAuthenticate => "  Run 'atomcode login' to authenticate.\n".into(),
        Msg::CliHeaderRequiresTransportHttp => "--header requires --transport http".into(),
        Msg::CliTransportHttpRequiresExactlyOneUrl => {
            "--transport http requires exactly one URL".into()
        }
        Msg::CliHttpHeadersStoredJsonUseEnvironment => {
            "HTTP headers are stored in JSON. Use environment references like ${TOKEN} for secrets.".into()
        }
        Msg::CliMcpServerNotFoundConfig { name } => {
            format!("MCP server {name} not found in config").into()
        }
        Msg::CliAskingOauthMetadata { host } => {
            format!("  Asking {host} for its OAuth metadata...").into()
        }
        Msg::CliBrowserDidnTOpenOpenUrl { name } => {
            format!("  Browser didn't open? Open the URL below to authorize MCP server {name}:").into()
        }
        Msg::CliSavedOauthTokenMcpServerScope { provider, name, scopes } => {
            format!("  Saved {provider} OAuth token for MCP server {name} with {scopes} scope(s)").into()
        }
        Msg::CliRemovedSavedOauthTokenMcpServer { name } => {
            format!("  Removed saved OAuth token for MCP server {name}").into()
        }
        Msg::CliSavedOauthTokenFoundMcpServer { name } => {
            format!("  No saved OAuth token found for MCP server {name}").into()
        }
        Msg::CliNotFound { label, path } => format!("  ✗ {label} {path}  (not found)").into(),
        Msg::CliCannotReadNoneHooksRun { label, path, error } => {
            format!("  ⚠ {label} {path}  — cannot read: {error} · none of its hooks run").into()
        }
        Msg::CliParseErrorNoneHooksRun { label, path, error } => {
            format!("  ⚠ {label} {path}  — parse error: {error} · none of its hooks run").into()
        }
        Msg::CliSkippedUnknownEventNotRun { label, path, counts, names } => {
            format!("  ⚠ {label} {path}  ({counts}; skipped unknown event {names} — not run)").into()
        }
        Msg::CliGlobalNoHomeDirectory => "  ✗ Global:   (no home directory)".into(),
        Msg::CliProjectHookSAuthorizedLoadedRun { withheld } => {
            format!("    {withheld} project hook(s) NOT authorized, so not loaded · run: atomcode trust").into()
        }
        Msg::CliHooksLoaded => "  (No hooks loaded)".into(),
        Msg::CliHookMatchingFound { name } => format!("❌ No hook matching '{name}' found.").into(),
        Msg::CliHooksLoadedCheckHooksJsonHooks => {
            "\n  (No hooks loaded. Check hooks.json / .hooks.json.)".into()
        }
        Msg::CliAvailableHooksTestEventNameCommand => {
            "\nAvailable hooks (test by event name or a command substring):".into()
        }
        Msg::CliExitCode { c } => format!("exit code {c}").into(),
        Msg::CliHookCompleteTimedOutMsFailed { timeout_ms } => {
            format!("  ❌ Hook did not complete: it timed out (>{timeout_ms} ms) or failed to spawn.").into()
        }
        Msg::CliDocsHooksMdHookUsageGuide => "  docs/hooks.md - Hook usage guide".into(),
        Msg::CliPinnedDshRuntimeReady => "Pinned DSH runtime is ready.".into(),
        Msg::CliAddMarketplace { error } => format!("add marketplace: {error}").into(),
        Msg::CliMarketplaceAddFound { url } => format!("If that is the one you want, run:\n  atomcode plugin marketplace add {url}").into(),
        Msg::CliMarketplaceAddedPlugins { name, source, git_commit, plugins } => {
            format!("  marketplace `{name}` added from {source} at {git_commit} ({plugins} plugins)").into()
        }
        Msg::CliRemoveMarketplace { error } => format!("remove marketplace: {error}").into(),
        Msg::CliMarketplaceRemoved { name } => format!("  marketplace `{name}` removed").into(),
        Msg::CliUpdateMarketplace { error } => format!("update marketplace: {error}").into(),
        Msg::CliMarketplaceUpdated { name, git_commit } => {
            format!("  marketplace `{name}` updated to {git_commit}").into()
        }
        Msg::CliNoMarketplacesRegistered => "  no marketplaces registered".into(),
        Msg::CliInstalled { plugin, marketplace } => {
            format!("  installed `{plugin}@{marketplace}`").into()
        }
        Msg::CliPluginFoundMultipleMarketplacesPleaseSpecify { plugin } => {
            format!("plugin `{plugin}` found in multiple marketplaces, please specify:\n").into()
        }
        Msg::CliPluginNotFoundAnyMarketplace { plugin } => {
            format!("plugin `{plugin}` not found in any marketplace").into()
        }
        Msg::CliPluginShipsHookSTheyRun { plugin, hook_count, events } => {
            format!("Plugin `{plugin}` ships {hook_count} hook(s) on [{events}]. They will NOT run until trusted:\n  atomcode plugin trust {plugin}").into()
        }
        Msg::CliUninstalled { plugin, mp } => format!("  uninstalled `{plugin}@{mp}`").into(),
        Msg::CliPluginNotInstalled { plugin } => {
            format!("plugin `{plugin}` is not installed").into()
        }
        Msg::CliPluginInstalledMultipleMarketplacesPleaseSpecify { plugin } => {
            format!("plugin `{plugin}` installed from multiple marketplaces, please specify:\n").into()
        }
        Msg::CliPluginNoHooksNotInstalled { name } => {
            format!("plugin `{name}` has no hooks (or is not installed)").into()
        }
        Msg::CliPluginHooksMultipleInstallations { name } => {
            format!("plugin `{name}` has hooks in multiple installations:\n").into()
        }
        Msg::CliNoInstalledPlugins => "  no installed plugins".into(),
        Msg::CliDigest { digest } => format!("    digest {digest}").into(),
        Msg::CliExpectedPluginPluginMarketplaceGotEmpty => {
            "expected <plugin> or <plugin>@<marketplace>, got empty string".into()
        }
        Msg::CliPluginMarketplaceNameNotEmpty { s } => {
            format!("plugin/marketplace name must not be empty in `{s}`").into()
        }
        Msg::CliDownloadingUpdate => "==> Downloading update".into(),
        Msg::CliReplacingBinary => "==> Replacing binary".into(),
        Msg::CliUpgradedPreviousVersionKept { version, backup } => {
            format!("\n✓ Upgraded to {version} (previous version kept at {backup})").into()
        }
        Msg::CliRunAtomcodeStartNewVersion => "  Run `atomcode` to start the new version.".into(),
        Msg::CliUpgradeFailed { msg } => format!("\nupgrade failed: {msg}").into(),
        Msg::CliRolledBackExeBackup { exe, backup } => {
            format!("\n✓ Rolled back. exe={exe}, backup={backup}").into()
        }
        Msg::CliUpgradeTaskPanicked { error } => format!("upgrade task panicked: {error}").into(),
        Msg::CliRolledBackPreviousBinaryNowOther { exe, backup } => {
            format!("✓ Rolled back. Previous binary is now at {exe}, other version saved at {backup}").into()
        }
        Msg::CliRunAtomcodeStartRolledBackVersion => {
            "  Run `atomcode` to start the rolled-back version.".into()
        }
        Msg::CliCodingplanSignRequiresNetworkAccess => {
            "CodingPlan sign-in requires network access".into()
        }
        Msg::CliReAuthenticationFailed { error } => {
            format!("re-authentication failed: {error}").into()
        }
        Msg::CliCodingplanSignModelSetupFailed => "CodingPlan sign-in or model setup failed".into(),
        Msg::CliFailedSaveConfig { path, error } => {
            format!("  ⚠ Failed to save config to {path}: {error}").into()
        }
        Msg::CliNoPersistentConfigurationEntryModel { selection } => {
            format!("no persistent configuration entry for model `{selection}`").into()
        }
        Msg::CliCannotResolvePersistentModel { selection } => {
            format!("cannot resolve persistent model `{selection}`").into()
        }
        Msg::CliReasoningEffortNoLongerAllowedModel { effort, selection } => {
            format!("reasoning effort `{effort}` is no longer allowed for model `{selection}`").into()
        }
        Msg::CliNoModelConfigured { model } => format!("no model `{model}` is configured").into(),
        Msg::CliPositionQueriesRequireLineCol => "Position queries require --line and --col".into(),
        Msg::CliLocalLspDisabledSetLspEnabled => {
            "Local LSP is disabled. Set [lsp] enabled = true before probing.".into()
        }
        Msg::CliLocalLspUnavailableBuild => "Local LSP is unavailable in this build".into(),
        Msg::CliLspToolRegistrationFailed => "LSP tool registration failed".into(),
        Msg::CliLspInitializationProbeFailed => "LSP initialization probe failed".into(),
        Msg::CliLspQueryFailedSeeProbeOutput => "LSP query failed; see probe output".into(),
        Msg::CliLspProbeCancelled => "LSP probe cancelled".into(),
        Msg::CliRefusingNonRegularFile { path } => {
            format!("refusing non-regular file: {path}").into()
        }
        Msg::CliChangedRetryWithoutOverwriting { path } => {
            format!("{path} changed; retry without overwriting it").into()
        }
        Msg::CliMissingConfiguration => "Missing configuration".into(),
        Msg::CliInvalidProviderConfiguration => "Invalid provider configuration".into(),
        Msg::CliSaveDefaultModelCheckSelectionId => {
            "Cannot save default model. Check the selection ID, provider configuration and file permissions.".into()
        }
        Msg::CliReadParseModelConfiguration => "Cannot read or parse model configuration".into(),
        Msg::CliConfiguredDefaultModelMissingCatalog => {
            "Configured default model is missing from the catalog".into()
        }
        Msg::CliReadSettingsCapabilityInspection => {
            "Cannot read settings for capability inspection".into()
        }
        Msg::CliUnknownProjectCapability { id } => {
            format!("Unknown project capability: {id}").into()
        }
        Msg::CliAstGrepAlreadyAvailable => "ast-grep is already available".into(),
        Msg::CliCapabilityRequiresManualConfiguration => {
            "This capability requires manual configuration".into()
        }
        Msg::CliContext7AlreadyConfiguredNameUseInspect => {
            "Context7 is already configured or its name is in use; inspect /mcp".into()
        }
        Msg::CliSetupPlanChangedReviewNewPlan => {
            "Setup plan changed. Review the new plan before confirming.".into()
        }
        Msg::CliInstallerExitedSuccessfullyAstGrepAvailable => {
            "Installer exited successfully but ast-grep is not available on this process PATH; check the installation and restart if PATH changed".into()
        }
        Msg::CliInstallationTimedOutInspectPackageManager => {
            "Installation timed out; inspect the package manager before retrying".into()
        }
        Msg::CliAstGrepInstallationFailed { status, tail } => {
            format!("ast-grep installation failed ({status}): {tail}").into()
        }
        Msg::CliAstGrepExecutableFailedIdentityVersion => {
            "The ast-grep executable failed its identity/version check; repair it before setup".into()
        }
        Msg::CliSupportedInstallerFoundHomebrewMacosCargo => {
            "No supported installer found (Homebrew on macOS, or Cargo). Install manually: https://ast-grep.github.io/guide/quick-start".into()
        }
        Msg::CliHttpClient { error } => format!("http client: {error}").into(),
        Msg::CliFetchingManifest { error } => format!("fetching the manifest: {error}").into(),
        Msg::CliFetchingManifestHttp { status } => {
            format!("fetching the manifest: HTTP {status}").into()
        }
        Msg::CliReadingManifest { error } => format!("reading the manifest: {error}").into(),
        Msg::CliParsingManifest { error } => format!("parsing the manifest: {error}").into(),
        Msg::CliInvalidRelayReleaseVersion => "invalid relay release version".into(),
        Msg::CliReleaseNoBinary { version, target } => {
            format!("release {version} has no binary for {target}").into()
        }
        Msg::CliCreatingCacheDirectory { error } => {
            format!("creating the cache directory: {error}").into()
        }
        Msg::CliDownloadRequest { error } => format!("download request: {error}").into(),
        Msg::CliDownloadHttpNoSuchReleaseNo { status } => {
            format!("download: HTTP {status} (no such release, or no access)").into()
        }
        Msg::CliCreatingFile { error } => format!("creating the file: {error}").into(),
        Msg::CliReadingDownload { error } => format!("reading the download: {error}").into(),
        Msg::CliWritingFile { error } => format!("writing the file: {error}").into(),
        Msg::CliFlushingFile { error } => format!("flushing the file: {error}").into(),
        Msg::CliSizeMismatchExpectedBytesGot { expected_size, written } => {
            format!("size mismatch: expected {expected_size} bytes, got {written}").into()
        }
        Msg::CliSha256MismatchExpectedGot { expected_sha256, got } => {
            format!("sha256 mismatch: expected {expected_sha256}, got {got}").into()
        }
        Msg::CliMakingVerifiedDownloadExecutable { error } => {
            format!("making the verified download executable: {error}").into()
        }
        Msg::CliPublishingVerifiedDownload { error } => {
            format!("publishing the verified download: {error}").into()
        }
        Msg::CliRepoNotFound { repo } => format!("repo not found: {repo}").into(),
        Msg::CliCustomTaskChars { text } => format!("custom task ({text} chars)").into(),
        Msg::CliChangedLineS { lines } => format!("{lines} changed line(s)").into(),
        Msg::CliRulesInjectedChangedFileSChars { changed_files, section } => {
            format!("[rules] injected for {changed_files} changed file(s) ({section} chars)").into()
        }
        Msg::CliRulesLanguageRulesMatchedChangedFiles => {
            "[rules] no language rules matched the changed files".into()
        }
        Msg::CliMissingBaseUrlPassBaseUrl => {
            "missing base URL: pass --base-url, set $ATOMCODE_BASE_URL, or add base_url to the config provider".into()
        }
        Msg::CliMissingModelPassModelSetAtomcode => {
            "missing model: pass --model, set $ATOMCODE_MODEL, or add model to the config provider".into()
        }
        Msg::CliProviderBaseUrlAtomgitGitcodeSigning { base_url } => {
            format!("provider base_url '{base_url}' is an AtomGit/gitcode signing-enforced gateway, which atomcodex cannot authenticate against (it needs AtomCode's proprietary request signing). Use a standard provider with an explicit api_key — e.g. `--provider openrouter`, or set ATOMCODE_API_KEY/ATOMCODE_BASE_URL/ATOMCODE_MODEL to a plain OpenAI-compatible endpoint.").into()
        }
        Msg::CliSkillDirNotFound { d } => format!("--skill-dir not found: {d}").into(),
        Msg::CliScopeDroppedFindingSAnchoredOutside { dropped, changed_files } => {
            format!("[scope] dropped {dropped} finding(s) anchored outside the {changed_files} changed file(s)").into()
        }
        Msg::CliCoverageChangedFileSFindingsRe { uncovered, uncovered2 } => {
            format!("[coverage] {uncovered} changed file(s) had no findings; re-reviewing: {uncovered2}").into()
        }
        Msg::CliCoverageRecoveredFindingSReReview { added } => {
            format!("[coverage] recovered {added} finding(s) from the re-review").into()
        }
        Msg::CliCoverageSkippedInitialPassIncomplete { incomplete_reasons } => {
            format!("[coverage] skipped — initial pass incomplete ({incomplete_reasons})").into()
        }
        Msg::CliRetryApiErrorRetryingS { reason, backoff_secs, attempt, max_attempts } => format!("    [retry] Model service error ({reason}). Trying again in {backoff_secs}s ({attempt}/{max_attempts})").into(),
        Msg::CliFailedParseConfigToml => "failed to parse config.toml".into(),
        Msg::CliCannotReadConfigFile { path } => format!("cannot read config file: {path}").into(),
        Msg::CliMalformedConfigFile { path } => format!("malformed config file: {path}").into(),
        Msg::CliFailedReadTaskStdin => "failed to read task from stdin".into(),
        Msg::CliFailedReadTaskFile { f } => format!("failed to read task file: {f}").into(),
        Msg::CliTaskFileEmpty { f } => format!("task file is empty: {f}").into(),
        Msg::CliFailedReadSystemPromptStdin => "failed to read system prompt from stdin".into(),
        Msg::CliFailedReadSystemPromptFile { f } => {
            format!("failed to read system prompt file: {f}").into()
        }
        Msg::CliFailedReadDiffStdin => "failed to read diff from stdin".into(),
        Msg::CliFailedReadDiffFile { path } => format!("failed to read diff file: {path}").into(),
        Msg::CliFailedRunGhInstallGithubCli => {
            "failed to run `gh` — install the GitHub CLI, or pipe the diff via `--diff-file -` (e.g. for gitcode/GitLab)".into()
        }
        Msg::CliGhPrDiffFailed { pr, stderr } => {
            format!("`gh pr diff {pr}` failed: {stderr}").into()
        }
        Msg::CliCoverageCappedReReviewHighestPriority { max_coverage_rereview_files, dropped } => {
            format!("[coverage] capped re-review to {max_coverage_rereview_files} highest-priority file(s); dropped {dropped} lower-priority uncovered file(s)").into()
        }
        Msg::CliDailyExpectsValidHhMmTime => "--daily expects a valid HH:MM time".into(),
        Msg::CliWeeklyExpectsNHhMmFormat { w } => {
            format!("--weekly expects N@HH:MM format, got {w}").into()
        }
        Msg::CliWeeklyWeekdayGot { n_str } => {
            format!("--weekly weekday must be 1..7, got {n_str}").into()
        }
        Msg::CliWeeklyWeekdayGot2 { weekday } => {
            format!("--weekly weekday must be 1..7, got {weekday}").into()
        }
        Msg::CliWeeklyExpectsNHhMmValid => "--weekly expects N@HH:MM with a valid time".into(),
        Msg::CliEveryExpectsFormatLikeMGot { error } => {
            format!("--every expects format like '30m', got {error}").into()
        }
        Msg::CliEveryMinutesValuePositiveIntegerGot { minutes_str } => {
            format!("--every minutes value must be a positive integer, got {minutes_str}").into()
        }
        Msg::CliEveryMinutes => "--every minutes must be > 0".into(),
        Msg::CliCronSupportedOsAdaptersUseDaily => {
            "--cron is not supported by the OS adapters; use --daily, --weekly, --hourly or --every".into()
        }
        Msg::CliOneFrequencyFlagRequiredDailyHh => {
            "one frequency flag is required: --daily HH:MM | --weekly N@HH:MM | --every Nm | --hourly".into()
        }
        Msg::CliCannotDetermineCurrentDirectoryPassCwd => {
            "cannot determine current directory; pass --cwd".into()
        }
        Msg::CliAddedTask { id, title } => format!("  Added task {id} ({title})").into(),
        Msg::CliScheduleSavedRegistrationFailed { error } => {
            format!("[schedule] saved but registration failed: {error}").into()
        }
        Msg::CliUpdatedTask { id, revision } => format!("  Updated task {id} ({revision})").into(),
        Msg::CliScheduledTasksUseAtomcodeScheduleAdd => {
            "  No scheduled tasks. Use `atomcode schedule add` to create one.".into()
        }
        Msg::CliRemovedTask { id } => format!("  Removed task {id}").into(),
        Msg::CliScheduleRegistrationFailed { id, error } => {
            format!("[schedule] {id}: registration failed: {error}").into()
        }
        Msg::CliScheduleRegistrationFailed2 { error } => {
            format!("[schedule] registration failed: {error}").into()
        }
        Msg::CliOneShotFollowUpRequiresOriginal => {
            "one-shot follow-up requires its original admission ID and exact revision".into()
        }
        Msg::CliScheduleRunTaskDisabledSkipping { id } => {
            format!("  schedule run: task {id} is disabled, skipping").into()
        }
        Msg::CliNotRecordAdmissionRejection => "could not record admission rejection".into(),
        Msg::CliNotRecordExecutionFailure => "could not record execution failure".into(),
        Msg::CliCannotLoadScheduledTaskConfiguration => {
            "cannot load scheduled task configuration".into()
        }
        Msg::CliScheduleWorkingDirectoryNotExistTask { cwd, id } => {
            format!("[schedule] working directory {cwd} does not exist for task {id}").into()
        }
        Msg::CliWorkingDirectoryNotExist { cwd } => {
            format!("working directory does not exist: {cwd}").into()
        }
        Msg::CliOneShotFollowUpAlreadySession => {
            "one-shot follow-up already has a session; refusing to execute again".into()
        }
        Msg::CliCannotResolveAutomationConversationDirectory { previous_cwd } => {
            format!("cannot resolve automation conversation directory {previous_cwd}").into()
        }
        Msg::CliCannotResolveTaskWorkingDirectory { cwd } => {
            format!("cannot resolve task working directory {cwd}").into()
        }
        Msg::CliAutomationConversationBelongsCreateNewTask { previous_cwd } => {
            format!("automation conversation belongs to {previous_cwd}; create a new task to change its working directory").into()
        }
        Msg::CliAutomationRuntimeNoPersistentSession => "the scheduled task has no session that can be saved".into(),
        Msg::CliResolveSessionWorkingDirectoryFilter => {
            "Resolve the session working directory filter".into()
        }
        Msg::CliReadSessionCatalog { root, message } => {
            format!("Cannot read the session catalog at {root}: {message}").into()
        }
        Msg::CliSessionCatalogReportedIssueSWhile { diagnostics } => {
            format!("Session catalog reported {diagnostics} issue(s) while scanning.").into()
        }
        Msg::CliReadSessionCatalog2 => "Cannot read session catalog".into(),
        Msg::CliSavedSessionNotFound => "Saved session not found".into(),
        Msg::CliAmbiguousSessionIdAcrossProjects => "Ambiguous session ID across projects".into(),
        Msg::CliSessionRequiresNewerVersionAtomcode => {
            "Session requires a newer version of AtomCode".into()
        }
        Msg::CliSessionNoNativeEventLog => "Session has no native event log".into(),
        Msg::CliReadSessionEventHeader => "Cannot read session event header".into(),
        Msg::CliSessionHeaderIdentifyRequestedStandaloneSession => {
            "Session header does not identify the requested standalone session".into()
        }
        Msg::CliReadSessionEventLog => "Cannot read session event log".into(),
        Msg::CliSessionEventLogMissingInheritedRecords => {
            "Session event log is missing inherited records".into()
        }
        Msg::CliSkillCheckCannotEncodeReport { error } => {
            format!("skill check: cannot encode the report: {error}").into()
        }
        Msg::CliCannotReadConfig { error } => format!("cannot read config: {error}").into(),
        Msg::CliCannotParseConfig { message } => format!("cannot parse config: {message}").into(),
        Msg::CliSkillCheckCheckedLoadedErrorS { checked, loaded, errors, warnings } => {
            format!("skill check: {checked} checked, {loaded} loaded, {errors} error(s), {warnings} warning(s)").into()
        }
        Msg::CliInfoTrustShellSnippetsToolGrants { path } => {
            format!("info    {path}: [trust] shell snippets and tool grants need project authorization").into()
        }
        Msg::CliEstimatedNext { at, time_zone } => {
            format!("Estimated next: {at} · {time_zone}").into()
        }
        Msg::CliHostControlUnavailable => "the session is not responding".into(),
        Msg::CliWorkingDirectoryUnavailable => "working directory unavailable".into(),
        Msg::CliOpenSession { at } => format!("{at} · Open session").into(),
        Msg::CliPermissionsDefaultHostModel { permission_mode } => {
            format!("Permissions: {permission_mode} · Default host model").into()
        }
        Msg::CliTaskEditorOpen => "No task editor is open".into(),
        Msg::CliTaskEditorReplaced => "task editor was replaced".into(),
        Msg::CliTaskEditorNotConfirmed => "task editor was not confirmed".into(),
        Msg::CliMissingTaskRevision => "missing task revision".into(),
        Msg::CliRepeatRuleMissing => "repeat rule missing".into(),
        Msg::CliDailyTimeRequired => "daily time is required".into(),
        Msg::CliWeeklyDayTimeRequired => "weekly day and time required".into(),
        Msg::CliIntervalRequired => "interval required".into(),
        Msg::CliUnknownRepeatRule => "unknown repeat rule".into(),
        Msg::CliPermissionModeMissing => "permission mode missing".into(),
        Msg::CliUnknownWebSearchProvider => "Unknown web search provider".into(),
        Msg::CliModelsSelected => "No models selected".into(),
        Msg::CliModelsBelongOneAccount => "Models must belong to one account".into(),
        Msg::CliServerReconnectAlreadyBeingManaged => {
            "A server reconnect is already being managed".into()
        }
        Msg::CliSetupAlreadyRunningUseSetupCancel => {
            "Setup is already running; use /setup cancel first".into()
        }
        Msg::CliSetupCancelledInspectCapabilityStateBefore => {
            "Setup cancelled; inspect capability state before retrying".into()
        }
        Msg::CliSetupOperationRunning => "No setup operation is running".into(),
        Msg::CliCannotReadImage { path } => format!("cannot read image {path}").into(),
        Msg::CliCannotReadImageExpectedRegularFile { path } => {
            format!("cannot read image {path}: expected a regular file").into()
        }
        Msg::CliImageExceedsMib { path } => format!("image {path} exceeds 20 MiB").into(),
        Msg::CliInvalidImage { path, reason } => format!("invalid image {path}: {reason}").into(),
        Msg::CliVlProviderNotFoundConfig { vl_name } => {
            format!("VL provider '{vl_name}' not found in config").into()
        }
        Msg::CliVlProviderBuildFailed { vl_name } => {
            format!("VL provider '{vl_name}' build failed").into()
        }
        Msg::CliServiceDirectoryNoParent => "service directory has no parent".into(),
        Msg::CliTimedOut { tool } => format!("{tool} timed out").into(),
        Msg::CliOutputPathUtf => "output path must be UTF-8".into(),
        Msg::CliRefusingNonDirectoryBrowserArtifactsPath => {
            "refusing non-directory browser artifacts path".into()
        }
        Msg::CliMcpConfigObject => "MCP config must be an object".into(),
        Msg::CliMcpServerMapObject => "MCP server map must be an object".into(),
        Msg::CliMcpServerBrowserUseManagedIntegration => {
            "MCP server 'browser-use' is not managed by this integration; inspect /mcp instead of overwriting it".into()
        }
        Msg::CliDuplicateManagedBrowserUseEntriesKeep => {
            "duplicate managed browser-use entries; keep a single entry before setup".into()
        }
        Msg::CliBrowserUseBackendExternalPlaywrightMcp { state, scope, version } => {
            format!("Browser Use: {state}\n{scope}\nBackend: external @playwright/mcp {version}; Node 20+.\nFirst setup: atomcode browser enable --server <absolute-path-to-cli.js>\nUse /mcp to inspect live connection and project overrides. Browsers are not bundled or installed automatically.").into()
        }
        Msg::CliBrowserUseConfiguredNativeMcpApprovals { summary } => {
            format!("{summary}\nBrowser Use configured with native MCP approvals and an isolated profile. Restart or /browser reload, then describe a webpage task; browser guidance loads automatically. $browser-use remains available explicitly. No browser was launched or installed by setup. Configuration is not live activation; read-only hints and Always grants do not replace backend origin policy.").into()
        }
        Msg::CliNodeBackendContractCheckPassedBrowser { reason, summary } => {
            format!("Node: {reason}\n{summary}\nBackend contract check passed; no browser was opened. Browser binaries and live connection were not checked.").into()
        }
        Msg::CliNotStartBrowserDiagnostic => "could not start browser diagnostic".into(),
        Msg::CliMissingDiagnosticStdout => "missing diagnostic stdout".into(),
        Msg::CliBrowserDiagnosticExceededOutputLimit => {
            "browser diagnostic exceeded output limit".into()
        }
        Msg::CliBrowserDiagnosticFailedConfigurationUnchanged => {
            "browser diagnostic failed; configuration unchanged".into()
        }
        Msg::CliBrowserDiagnosticTimedOutConfigurationUnchanged => {
            "browser diagnostic timed out; configuration unchanged".into()
        }
        Msg::CliNodeLaterRequiredPinnedPlaywrightRuntime => {
            "Node 20 or later is required by the pinned Playwright runtime".into()
        }
        Msg::CliBackendPathUtf => "backend path must be UTF-8".into(),
        Msg::CliUnsupportedBrowserBackendVersionExpectedPlaywright { version } => {
            format!("unsupported browser backend version; expected @playwright/mcp {version}").into()
        }
        Msg::CliBrowserMcpConfigurationChangedDuringDiagnosis => {
            "browser MCP configuration changed during diagnosis; retry without overwriting it".into()
        }
        Msg::CliExplicitUnrestrictedOriginsRequiredRemoveSaved => {
            "explicit --unrestricted-origins is required to remove saved scope".into()
        }
        Msg::CliBrowserUseSkillLocalChangesPreserve => {
            "browser-use skill has local changes; preserve or rename it before enabling".into()
        }
        Msg::CliNodePathUtf => "Node path must be UTF-8".into(),
        Msg::CliDuplicateBrowserToolRestrictions => "duplicate browser tool restrictions".into(),
        Msg::CliInvalidSavedBrowserToolRestrictions => {
            "invalid saved browser tool restrictions".into()
        }
        Msg::CliBrowserEntryObject => "browser entry must be an object".into(),
        Msg::CliManagedBrowserConfigurationDisappeared => {
            "managed browser configuration disappeared".into()
        }
        Msg::CliMissingConfiguration2 => "missing configuration".into(),
        Msg::CliControlledUnauthenticatedHttpSDownloadsOrigin { scope, downloads, uploads } => {
            format!("{scope}; controlled unauthenticated HTTP(S) downloads: {downloads} origin(s); staged uploads: {uploads} origin(s); file-input/CDP denied").into()
        }
        Msg::CliControlledUnauthenticatedHttpSDownloadsOrigin2 { scope, downloads } => {
            format!("{scope}; controlled unauthenticated HTTP(S) downloads: {downloads} origin(s); uploads/CDP denied").into()
        }
        Msg::CliMostBrowserOriginsPermitted => "at most 256 browser origins are permitted".into(),
        Msg::CliUseExactHttpSOriginsWithout => {
            "use exact HTTP(S) origins without paths, credentials, queries or wildcards".into()
        }
        Msg::CliInvalidBrowserOrigin => "invalid browser origin".into(),
        Msg::CliBrowserOriginPolicyExceedsKib => "browser origin policy exceeds 64 KiB".into(),
        Msg::CliSavedBrowserOriginPolicyExceedsKib => {
            "saved browser origin policy exceeds 64 KiB".into()
        }
        Msg::CliInvalidBrowserOriginPolicy => "invalid browser origin policy".into(),
        Msg::CliInvalidV1BrowserOrigins => "invalid v1 browser origins".into(),
        Msg::CliBrowserPermissionValuesAllowDeny => {
            "browser permission values must be allow or deny".into()
        }
        Msg::CliInvalidVersionedBrowserPermissions => {
            "invalid versioned browser permissions".into()
        }
        Msg::CliUnsupportedInconsistentBrowserOriginPermissions => {
            "unsupported or inconsistent browser origin permissions".into()
        }
        Msg::CliDuplicateCanonicalBrowserOrigin => "duplicate canonical browser origin".into(),
        Msg::CliUnsupportedBrowserOriginPolicyVersion => {
            "unsupported browser origin policy version".into()
        }
        Msg::CliCannotReadBrowserPolicyFile => "cannot read browser policy file".into(),
        Msg::CliAbsolutePath { label } => format!("{label} must be an absolute path").into(),
        Msg::CliNotFound2 { label } => format!("{label} was not found").into(),
        Msg::CliRegularFile { label } => format!("{label} must be a regular file").into(),
        Msg::CliNodeNotInstalledInstallNodeExplicitly => {
            "Node is not installed; install Node 20+ explicitly".into()
        }
        Msg::CliDuplicateRequiredCapabilityFieldsBrowserConfiguration => {
            "duplicate required capability fields in browser configuration".into()
        }
        Msg::CliInvalidSavedBrowserCapabilityRequirements => {
            "invalid saved browser capability requirements".into()
        }
        Msg::CliUnrecognizedSavedOriginRestrictionInspectConfiguration => {
            "unrecognized saved origin restriction; inspect configuration rather than discarding it".into()
        }
        Msg::CliInvalidManagedOriginScopeVersion => "invalid managed origin scope version".into(),
        Msg::CliUnsupportedManagedOriginScopeVersion => {
            "unsupported managed origin scope version".into()
        }
        Msg::CliSavedOriginScopeRequiresExactVersion => {
            "saved origin scope requires its exact-version MCP connection contract".into()
        }
        Msg::CliInvalidSavedScopedBrowserArguments => {
            "invalid saved scoped browser arguments".into()
        }
        Msg::CliUnrecognizedSavedScopedBrowserArgumentsInspect => {
            "unrecognized saved scoped browser arguments; inspect configuration".into()
        }
        Msg::CliSavedScopedBrowserPathsAbsolute => {
            "saved scoped browser paths must be absolute".into()
        }
        Msg::CliMissingSavedBrowserOriginPolicy => "missing saved browser origin policy".into(),
        Msg::CliSavedPolicyManagedScopeVersionsDiffer => {
            "saved policy and managed scope versions differ".into()
        }
        Msg::CliOriginScopeConfigured { summary } => {
            format!("Origin scope (configured only): {summary}").into()
        }
        Msg::CliBrowserOriginOptionsMutuallyExclusive => {
            "browser origin options are mutually exclusive".into()
        }
        Msg::CliServerSelectsStockBackendUseOrigin => {
            "--server selects the stock backend; use --origin-backend and --backend-root for scope".into()
        }
        Msg::CliFirstScopedSetupRequiresOriginBackend => {
            "first scoped setup requires --origin-backend <absolute backend.cjs path>".into()
        }
        Msg::CliFirstScopedSetupRequiresBackendRoot => {
            "first scoped setup requires --backend-root <absolute installed @playwright/mcp directory>".into()
        }
        Msg::CliFirstScopedSetupNeedsAllowOrigin => {
            "first scoped setup needs --allow-origin, --deny-all-origins or --origin-policy-file".into()
        }
        Msg::CliBackendRootAbsolute => "--backend-root must be absolute".into(),
        Msg::CliBrowserBackendRootNotFound => "browser backend root was not found".into(),
        Msg::CliBrowserBackendRootDirectory => "browser backend root must be a directory".into(),
        Msg::CliBackendConfiguredUseServerStockSetup => {
            "backend not configured; use --server for stock setup, or --origin-backend/--backend-root and an explicit origin policy".into()
        }
        Msg::CliBackendRootUtf => "backend root must be UTF-8".into(),
        Msg::CliArtifactPathUtf => "artifact path must be UTF-8".into(),
        Msg::CliOriginScope { summary } => format!("Origin scope: {summary}").into(),
        Msg::CliUnsupportedScopedBrowserDoctorReport => {
            "unsupported scoped browser doctor report".into()
        }
        Msg::CliUnsupportedScopedBrowserDoctorContractConfiguration => {
            "unsupported scoped browser doctor contract; no configuration was changed".into()
        }

        // ── errors and notices of scheduled tasks ──
        Msg::ScheduleInvalidHistoryCursorIncompleteJournalRefresh => {
            "invalid history cursor or incomplete journal; refresh or repair run history".into()
        }
        Msg::ScheduleRunMetadataEventExceedsOneMib => "run metadata event exceeds one MiB".into(),
        Msg::ScheduleInvalidTaskId => "invalid task id".into(),
        Msg::ScheduleCannotReadScheduledTask => "cannot read scheduled task".into(),
        Msg::ScheduleInvalidScheduledTaskData => "invalid scheduled task data".into(),
        Msg::ScheduleTaskIdentityNotMatchFilename => {
            "task identity does not match its filename".into()
        }
        Msg::ScheduleInvalidTaskFilename => "invalid task filename".into(),
        Msg::ScheduleTaskChangedReloadBeforeEditing => "task changed; reload before editing".into(),
        Msg::ScheduleTaskAlreadyExists => "task already exists".into(),
        Msg::ScheduleTaskChangedReloadBeforeDeleting => {
            "task changed; reload before deleting".into()
        }
        Msg::ScheduleHistoryLimit => "history limit must be 1–100".into(),
        Msg::ScheduleInvalidHistoryCursorRefreshRunHistory => {
            "invalid history cursor; refresh run history".into()
        }
        Msg::ScheduleInvalidRequestId => "invalid request id".into(),
        Msg::ScheduleInvalidRunRequestId => "invalid run request id".into(),
        Msg::ScheduleTaskAlreadyRunning => "task is already running".into(),
        Msg::ScheduleTaskChangedBeforeExecutionReloadBefore => {
            "task changed before execution; reload before running".into()
        }
        Msg::ScheduleTaskDisabled => "task is disabled".into(),
        Msg::ScheduleRunRequestAlreadyAcceptedInspectHistory => {
            "run request already accepted; inspect its history".into()
        }
        Msg::ScheduleInvalidAutomationSessionId => "invalid automation session id".into(),
        Msg::ScheduleAutomationBindingBelongsAnotherTask => {
            "automation binding belongs to another task".into()
        }
        Msg::ScheduleAutomationSessionNoMatchingRunAdmission => {
            "automation session has no matching run admission".into()
        }
        Msg::ScheduleRunMetadataPersistenceUncertain => {
            "run metadata persistence is uncertain".into()
        }
        Msg::ScheduleAutomationAlreadyBoundAnotherSession => {
            "automation is already bound to another session".into()
        }
        Msg::ScheduleCannotDetermineHomeDirectory => "cannot determine home directory".into(),
        Msg::ScheduleCannotDetermineConfigDirectory => "cannot determine config directory".into(),
        Msg::ScheduleScheduledTaskRunsAtomcodeCliSeparate => {
            "a scheduled task runs the `atomcode` CLI as a separate process, and Android forbids starting one from an app (the agent runs inside the app process instead)".into()
        }
        Msg::ScheduleAtomcodeCliExecutableRequiredBesideDaemon => {
            "AtomCode CLI executable is required beside the daemon".into()
        }
        Msg::ScheduleSchedulerCommandTimedOut { program } => {
            format!("{program} scheduler command timed out").into()
        }
        Msg::ScheduleCronTasksRunProcessSchedulerYet => {
            "cron tasks are not run by the in-process scheduler yet (only interval, daily, weekly and hourly); the definition is saved, but nothing will fire it on this platform".into()
        }
        Msg::ScheduleBadTime { s } => format!("bad time {s}").into(),
        Msg::ScheduleManualTasksCannotRegisteredOsScheduler => {
            "manual tasks cannot be registered with an OS scheduler".into()
        }
        Msg::ScheduleCronSchedulesSupportedSystemdTimersUse => {
            "cron schedules are not supported on systemd timers; use a simple frequency".into()
        }
        Msg::ScheduleBadWeekday { wd } => format!("bad weekday {wd}").into(),
        Msg::ScheduleBadWeekday2 { weekday } => format!("bad weekday {weekday}").into(),
        Msg::ScheduleCronSchedulesSupportedMacosLaunchdUse => {
            "cron schedules are not supported on macOS launchd; use a simple frequency".into()
        }
        Msg::ScheduleCronSchedulesSupportedWindowsTaskScheduler => {
            "cron schedules are not supported on Windows Task Scheduler; use a simple frequency".into()
        }
        Msg::ScheduleLaunchdAvailableMacosUnix => "launchd is only available on macOS/Unix".into(),
        Msg::ScheduleTaskRunningRegisteringNewRuleEnd => {
            "the task is running, and registering its new rule would end the run; repair the registration when it has finished".into()
        }
        Msg::ScheduleTaskDefinitionDeletedOsRegistrationCleanup { error } => {
            format!("Task definition deleted; OS registration cleanup failed: {error}").into()
        }
        Msg::ScheduleInvalidOperationId => "invalid operation id".into(),
        Msg::ScheduleCancelledBeforeAutomationMutation => {
            "cancelled before automation mutation".into()
        }
        Msg::ScheduleOperationIdAlreadyUsedDifferentRequest => {
            "operation id was already used for a different request".into()
        }
        Msg::ScheduleRunRequestIdAlreadyBelongsAnother => {
            "run request id already belongs to another task".into()
        }
        Msg::ScheduleTaskChangedReloadBeforeRunning => "task changed; reload before running".into(),
        Msg::ScheduleSchedulePathValidUnicode => "schedule path must be valid Unicode".into(),
        Msg::ScheduleWorkerExitedBeforeRunInitialization { result } => {
            format!("worker exited before run initialization: {result}").into()
        }
        Msg::ScheduleTitleContainCharacters => "title must contain 1–120 characters".into(),
        Msg::ScheduleInstructionContainBytes => "instruction must contain 1–65536 bytes".into(),
        Msg::ScheduleWorkingDirectoryAbsolute => "working directory must be absolute".into(),
        Msg::ScheduleInvalidPermissionMode => "invalid permission mode".into(),
        Msg::ScheduleInvalidNotificationLevel => "invalid notification level".into(),
        Msg::ScheduleInvalidOneShotFollowUpExecution => {
            "invalid one-shot follow-up execution options".into()
        }
        Msg::ScheduleWeekday => "weekday must be 1–7".into(),
        Msg::ScheduleIntervalLeastOneMinute => "interval must be at least one minute".into(),
        Msg::ScheduleCronSupportedOsAdaptersChooseDaily => {
            "cron is not supported by the OS adapters; choose daily, weekly, hourly or an interval".into()
        }
        Msg::ScheduleTimeBetween => "time must be between 00:00 and 23:59".into(),

        // ── errors and notices of upgrades ──
        Msg::UpdaterNotResolveCurrentExecutablePath => {
            "could not resolve current executable path".into()
        }
        Msg::UpdaterExecutableNoParentDirectory { exe } => {
            format!("executable has no parent directory: {exe}").into()
        }
        Msg::UpdaterWritableCurrentUserReRunElevated { dir, error } => {
            format!("{dir} is not writable by the current user ({error}).\nRe-run with elevated privileges:  sudo atomcode upgrade\nOr reinstall into a user-writable location (e.g. ~/.local/bin).").into()
        }
        Msg::UpdaterFetchingLatestJsonReturnedHttp { status } => {
            format!("fetching latest.json returned HTTP {status}").into()
        }
        Msg::UpdaterReadingLatestJsonBody => "reading latest.json body".into(),
        Msg::UpdaterParsingLatestJsonBody { body } => {
            format!("parsing latest.json (body: {body})").into()
        }
        Msg::UpdaterDownloadingReturnedHttp { url, status } => {
            format!("downloading {url} returned HTTP {status}").into()
        }
        Msg::UpdaterReadingResponseChunk => "reading response chunk".into(),
        Msg::UpdaterLargerBinaryShouldHold { url } => {
            format!("{url} is larger than the binary it should hold").into()
        }
        Msg::UpdaterUnpackingDownload => "unpacking the download".into(),
        Msg::UpdaterReadingArchive => "reading archive".into(),
        Msg::UpdaterArchiveHoldsBytesExpected { size, expected_size } => {
            format!("archive holds {size} bytes, expected {expected_size}").into()
        }
        Msg::UpdaterCreating { dest } => format!("creating {dest}").into(),
        Msg::UpdaterUnpackingArchive => "unpacking archive".into(),
        Msg::UpdaterWritingDownloadDisk => "writing download to disk".into(),
        Msg::UpdaterArchiveChecksumMismatchExpectedGot { expected_sha256, got } => {
            format!("archive checksum mismatch: expected {expected_sha256}, got {got}").into()
        }
        Msg::UpdaterArchiveHoldsNoFile => "archive holds no file".into(),
        Msg::UpdaterDownloadingReturnedHttpReleaseExistPlatform { url, status } => {
            format!("downloading {url} returned HTTP {status} — release may not exist for this platform").into()
        }
        Msg::UpdaterFlushingDownloadDisk => "flushing download to disk".into(),
        Msg::UpdaterShortDownloadGotBytesExpected { written, expected_size } => {
            format!("short download: got {written} bytes, expected {expected_size}").into()
        }
        Msg::UpdaterChecksumMismatchPossibleCorruptionTamperingExpected { expected_sha256, got } => {
            format!("checksum mismatch — possible corruption or tampering.\n  expected: {expected_sha256}\n  got:      {got}").into()
        }
        Msg::UpdaterStat { new_bin } => format!("stat {new_bin}").into(),
        Msg::UpdaterChmod { new_bin } => format!("chmod {new_bin}").into(),
        Msg::UpdaterRenamingCurrentBinarySwapStep { exe, rolling } => {
            format!("renaming current binary {exe} -> {rolling} (swap step 1)").into()
        }
        Msg::UpdaterMovingNewBinaryPlaceFailedPrevious { error } => {
            format!("moving new binary into place failed ({error}). Previous version restored.").into()
        }
        Msg::UpdaterNotePreservePreviousVersionBackupRollback { error } => {
            format!("Note: could not preserve previous version as backup ({error}). Rollback unavailable until next upgrade.").into()
        }
        Msg::UpdaterNoteRemoveOldBackupRollbackPoint { backup, rolling } => {
            format!("Note: could not remove old backup {backup}. Rollback may point to an older version.\n  The .rolling file at {rolling} will be cleaned up on the next upgrade.").into()
        }
        Msg::UpdaterPlatformNoPublishedAtomcodeRelease { os, arch } => {
            format!("this platform has no published atomcode release ({os}/{arch})").into()
        }
        Msg::UpdaterManifestNoEntryTargetPlatformNot { target } => {
            format!("manifest has no entry for target {target} — this platform may not be in this release").into()
        }
        Msg::UpdaterCreating2 { dir } => format!("creating {dir}").into(),
        Msg::UpdaterClearing { path } => format!("clearing {path}").into(),
        Msg::UpdaterBlocking { path } => format!("blocking {path}").into(),
        Msg::UpdaterNotBlockUpdatesPointerKeptChanging { path } => {
            format!("could not block updates at {path}: the pointer kept changing").into()
        }
        Msg::UpdaterUnblocking { path } => format!("unblocking {path}").into(),
        Msg::UpdaterReading { path } => format!("reading {path}").into(),
        Msg::UpdaterParsing { path } => format!("parsing {path}").into(),
        Msg::UpdaterSerializingPendingJson => "serializing pending.json".into(),
        Msg::UpdaterWriting { path } => format!("writing {path}").into(),
        Msg::UpdaterStat2 { staged_path } => format!("stat {staged_path}").into(),
        Msg::UpdaterStagedBinarySizeChangedBetweenSessions { size, actual_size } => {
            format!("staged binary size changed between sessions (expected {size}, got {actual_size}). Discarded.").into()
        }
        Msg::UpdaterOpening { staged_path } => format!("opening {staged_path}").into(),
        Msg::UpdaterHashingStagedBinary => "hashing staged binary".into(),
        Msg::UpdaterStagedBinarySha256DriftedBetweenSessions { sha256, got } => {
            format!("staged binary sha256 drifted between sessions (expected {sha256}, got {got}). Discarded.").into()
        }
        Msg::UpdaterReExecFailed { error } => format!("re-exec failed: {error}").into(),
        Msg::UpdaterSpawningNewBinary { exe } => format!("spawning new binary {exe}").into(),
        Msg::UpdaterNoBackupFoundNothingRollBack { backup } => {
            format!("no backup found at {backup} — nothing to roll back to").into()
        }
        Msg::UpdaterRenamingSwapStep { exe, rolling } => {
            format!("renaming {exe} -> {rolling} (swap step 1)").into()
        }
        Msg::UpdaterRollbackFailedStepStateRestored { error } => {
            format!("rollback failed at step 2 ({error}); state restored").into()
        }
        Msg::UpdaterRollbackSucceededTmpFileMovedDelete { rolling, backup, error } => {
            format!("rollback succeeded but tmp file {rolling} could not be moved to {backup} ({error}).\nDelete it manually; next /upgrade will overwrite it.").into()
        }

        // ── errors and notices of sign-in, SSH keys and Grape ──
        Msg::AuthSshAgentSocketConfigured => "No SSH agent socket is configured".into(),
        Msg::AuthConnectSshAgent => "Cannot connect to SSH agent".into(),
        Msg::AuthVerifySshAgentOwnership => "Cannot verify SSH agent ownership".into(),
        Msg::AuthIdentifySshAgentProcess => "Cannot identify SSH agent process".into(),
        Msg::AuthSshAgentBelongsDifferentOsUser => {
            "SSH agent belongs to a different OS user".into()
        }
        Msg::AuthAgentIdentityVerificationUnavailablePlatform => {
            "Agent identity verification is unavailable on this platform".into()
        }
        Msg::AuthSavedCredentialsLoadSystemOpensshAgent => {
            "Saved credentials can only load into a system OpenSSH agent; custom agents require external setup".into()
        }
        Msg::AuthSshAgentExecutableSystemOwnedProtected => {
            "SSH agent executable is not system-owned and protected".into()
        }
        Msg::AuthInspectSystemSshAgentJob => "Cannot inspect system SSH agent job".into(),
        Msg::AuthAgentSocketMatchProtectedMacosOpenssh => {
            "Agent socket does not match the protected macOS OpenSSH launchd job".into()
        }
        Msg::AuthLocateWindowsSystemDirectory => "Cannot locate Windows system directory".into(),
        Msg::AuthWindowsOpensshAgentServiceUnavailable => {
            "Windows OpenSSH agent service is unavailable".into()
        }
        Msg::AuthIdentifyWindowsSshAgent => "Cannot identify Windows SSH agent".into(),
        Msg::AuthInspectWindowsSshAgent => "Cannot inspect Windows SSH agent".into(),
        Msg::AuthIdentifyWindowsSshAgentExecutable => {
            "Cannot identify Windows SSH agent executable".into()
        }
        Msg::AuthSavedCredentialsRequireSystemWindowsOpenssh => {
            "Saved credentials require the system Windows OpenSSH agent service".into()
        }
        Msg::AuthInspectWindowsOpensshService => {
            "Cannot inspect the Windows OpenSSH service".into()
        }
        Msg::AuthWindowsOpensshAgentServiceNotConfigured => {
            "Windows OpenSSH agent service is not configured".into()
        }
        Msg::AuthAgentPipeBelongRunningWindowsOpenssh => {
            "Agent pipe does not belong to the running Windows OpenSSH service".into()
        }
        Msg::AuthAgentVerificationUnsupported => "Agent verification unsupported".into(),
        Msg::AuthSystemOpensshSshAddUnavailable => "System OpenSSH ssh-add is unavailable".into(),
        Msg::AuthCreatePrivateSshKeyLoadingTerminal => {
            "Cannot create a private SSH key-loading terminal".into()
        }
        Msg::AuthInvalidSystemDirectory => "Invalid system directory".into(),
        Msg::AuthInvalidSystemPath => "Invalid system path".into(),
        Msg::AuthReadKeyLoadingTerminal => "Cannot read key-loading terminal".into(),
        Msg::AuthWriteKeyLoadingTerminal => "Cannot write key-loading terminal".into(),
        Msg::AuthStartSystemSshAdd => "Cannot start system ssh-add".into(),
        Msg::AuthSshAddRejectedKeyReachAgent => {
            "ssh-add rejected the key or could not reach the agent".into()
        }
        Msg::AuthInspectSshAddCompletion => "Cannot inspect ssh-add completion".into(),
        Msg::AuthSupplySshPassphrase => "Cannot supply SSH passphrase".into(),
        Msg::AuthSshPassphraseRejectedNoAutomaticRetry => {
            "SSH passphrase was rejected; no automatic retry".into()
        }
        Msg::AuthSshKeyLoadingTimedOut => "SSH key loading timed out".into(),
        Msg::AuthPassphraseNonemptySingleLineMostBytes => {
            "Passphrase must be a nonempty single line of at most 4096 bytes".into()
        }
        Msg::AuthInspectSshRegistrations => "Cannot inspect SSH registrations".into(),
        Msg::AuthInvalidSshRegistrationFile => "Invalid SSH registration file".into(),
        Msg::AuthInvalidSshRegistrationMetadata => "Invalid SSH registration metadata".into(),
        Msg::AuthUnsupportedSshRegistrationMetadata => {
            "Unsupported SSH registration metadata".into()
        }
        Msg::AuthSshRegistrationDirectoryCannotSymlink => {
            "SSH registration directory cannot be a symlink".into()
        }
        Msg::AuthInvalidSshRegistrationLock => "Invalid SSH registration lock".into(),
        Msg::AuthSshRegistrationsBusy => "SSH registrations are busy".into(),
        Msg::AuthCommitSshRegistrations => "Cannot commit SSH registrations".into(),
        Msg::AuthSshKeyLifetimeSeconds => "SSH key lifetime must be 60..86400 seconds".into(),
        Msg::AuthSshKeyRegularFileMostKib => {
            "SSH key must be a regular file of at most 256 KiB".into()
        }
        Msg::AuthSshKeyTooLarge => "SSH key is too large".into(),
        Msg::AuthRegisteredSshKeyChangedForgetRegister => {
            "Registered SSH key changed; forget it and register it again".into()
        }
        Msg::AuthSshRegistrationCancelled => "SSH registration cancelled".into(),
        Msg::AuthSshKeyAlreadyRegisteredForgetBefore => {
            "SSH key is already registered; forget it before replacing its registration".into()
        }
        Msg::AuthMostEightSshKeysRegistered => "At most eight SSH keys can be registered".into(),
        Msg::AuthSshRegistrationCancelledAgentKeyRemain => {
            "SSH registration cancelled; the agent key may remain loaded until expiry".into()
        }
        Msg::AuthSshRegistrationCancelledAutomaticLoadingDisabled => {
            "SSH registration cancelled; automatic loading is disabled. Check pending cleanup records".into()
        }
        Msg::AuthOsKeyringSaveFailedAutomaticLoading => {
            "OS keyring save failed; automatic loading is disabled. Retry forget to clean up; the agent key may remain loaded until removed or expired".into()
        }
        Msg::AuthSshRegistrationCancelledAutomaticLoadingDisabled2 => {
            "SSH registration cancelled; automatic loading is disabled. Check pending cleanup records and loaded agent keys".into()
        }
        Msg::AuthSshKeyNotRegistered => "SSH key is not registered".into(),
        Msg::AuthSshKeyRegisteredUseAbsoluteRegistered => {
            "SSH key is not registered (use its absolute registered path if it was deleted)".into()
        }
        Msg::AuthAutomaticLoadingDisabledKeyringDeletionFailed => {
            "Automatic loading disabled, but keyring deletion failed; retry forget to remove the saved item".into()
        }
        Msg::AuthSshRegistrationNoLongerExists => "SSH registration no longer exists".into(),
        Msg::AuthSshLoadingCancelledAlreadyLoadedIdentities => {
            "SSH loading cancelled; already-loaded identities may remain in the agent".into()
        }
        Msg::AuthStartSshKeyLoadingWorker => "Cannot start SSH key-loading worker".into(),
        Msg::AuthSshKeyLoadingFailedCheckAgent => {
            "SSH key loading failed: check the agent, unlocked OS keyring, saved passphrase and unchanged key. No interactive fallback or automatic retry was attempted".into()
        }
        Msg::AuthSaveSshPassphraseOsKeyring => {
            "Cannot save SSH passphrase in the OS keyring".into()
        }
        Msg::AuthDisableKeyringInteraction => "Cannot disable keyring interaction".into(),
        Msg::AuthOsKeyringLockedUnavailableSavedPassphrase => {
            "OS keyring is locked, unavailable, or has no saved passphrase".into()
        }
        Msg::AuthDeleteSshPassphraseOsKeyring => {
            "Cannot delete SSH passphrase from the OS keyring".into()
        }
        Msg::AuthSecretServiceRequiresSystemLibsecretSecret => {
            "Secret Service requires the system libsecret secret-tool utility".into()
        }
        Msg::AuthStartSystemSecretServiceClient => {
            "Cannot start system Secret Service client".into()
        }
        Msg::AuthProvidePassphraseSecretService => {
            "Cannot provide passphrase to Secret Service".into()
        }
        Msg::AuthInvalidSecretServiceResponse => "Invalid Secret Service response".into(),
        Msg::AuthSecretServiceUnavailableLockedReturnedInvalid => {
            "Secret Service is unavailable, locked, or returned an invalid response".into()
        }
        Msg::AuthInvalidStoredPassphrase => "Invalid stored passphrase".into(),
        Msg::AuthSecretServiceItemLockedMissing => {
            "Secret Service item is locked or missing".into()
        }
        Msg::AuthAmbiguousSecretServiceEntries => "Ambiguous Secret Service entries".into(),
        Msg::AuthOsKeyringUnsupportedPlatform => "OS keyring unsupported on this platform".into(),
        Msg::AuthGrapeUrlTooLong => "Grape URL is too long".into(),
        Msg::AuthGrapeRequiresHttpsHttpAllowedLiteral => {
            "Grape requires HTTPS (HTTP is allowed only for literal loopback); no credentials, query or fragment in its URL".into()
        }
        Msg::AuthInvalidGrapeCredentialFileReconnect => {
            "Invalid Grape credential file; reconnect".into()
        }
        Msg::AuthGrapeCredentialsPrivateChmod => {
            "Grape credentials must be private (chmod 600)".into()
        }
        Msg::AuthInvalidGrapeCredentialsReconnect => "Invalid Grape credentials; reconnect".into(),
        Msg::AuthAnotherGrapeConnectionOperationAlreadyProgress => {
            "Another Grape connection operation is already in progress".into()
        }
        Msg::AuthGrapeResponseExceedsLimit => "Grape response exceeds its limit".into(),
        Msg::AuthInvalidGrapeAuthorizationResponse => "Invalid Grape authorization response".into(),
        Msg::AuthReachGrapeAuthorizationService => {
            "Cannot reach Grape authorization service".into()
        }
        Msg::AuthGrapeAuthorizationAvailableServiceYetServer { cloud_app } => {
            format!("Grape authorization is not available on this service yet. The server must deploy AtomCode authorization support. Cloud login / beta application: {cloud_app}").into()
        }
        Msg::AuthGrapeAuthorizationUnavailableHttp { status } => {
            format!("Grape authorization unavailable (HTTP {status})").into()
        }
        Msg::AuthGrapeReturnedInvalidAuthorizationGrant => {
            "Grape returned an invalid authorization grant".into()
        }
        Msg::AuthGrapeAuthorizationPollingFailedPreviousConnection => {
            "Grape authorization polling failed; the previous connection is unchanged".into()
        }
        Msg::AuthGrapeAuthorizationFailedHttp { status } => {
            format!("Grape authorization failed (HTTP {status})").into()
        }
        Msg::AuthGrapeAuthorizationDenied => "Grape authorization was denied".into(),
        Msg::AuthGrapeAuthorizationExpiredAlreadyConsumed => {
            "Grape authorization expired or was already consumed".into()
        }
        Msg::AuthGrapeReturnedInvalidCredential => "Grape returned an invalid credential".into(),
        Msg::AuthGrapeRevocationFailedLocalConnectionRetained => {
            "Grape revocation failed; local connection retained".into()
        }
        Msg::AuthGrapeRevocationFailedHttpLocalConnection { status } => {
            format!("Grape revocation failed (HTTP {status}); local connection retained").into()
        }
        Msg::AuthRefreshSystemProxySettingsCheckProxy => {
            "could not refresh system proxy settings; check /proxy".into()
        }
        Msg::AuthInvalidProxyConfigurationCheckProxy => {
            "invalid proxy configuration; check /proxy".into()
        }
        Msg::AuthFailedBuildHttpClient => "failed to build HTTP client".into(),
        Msg::AuthFailedCreateTempAuthFile { tmp_path } => {
            format!("Failed to create temp auth file at {tmp_path}").into()
        }
        Msg::AuthFailedWriteAuthContent => "Failed to write auth content".into(),
        Msg::AuthFailedSyncAuthFile => "Failed to sync auth file".into(),
        Msg::AuthFailedAtomicallyReplaceAuthFile { tmp_path, path } => {
            format!("Failed to atomically replace auth file from {tmp_path} to {path}").into()
        }
        Msg::AuthFailedChmod { path } => format!("Failed to chmod 600 {path}").into(),
        Msg::AuthInvalidAuthFilePathPleaseUse => {
            "Invalid auth file path — please use /login again".into()
        }
        Msg::AuthFailedCreateTempAuthFileBeside { path } => {
            format!("Failed to create temp auth file beside {path}").into()
        }
        Msg::AuthFailedAtomicallyReplaceAuthFile2 { path } => {
            format!("Failed to atomically replace auth file at {path}").into()
        }
        Msg::AuthFailedWriteAuthFile { path } => {
            format!("Failed to write auth file at {path}").into()
        }
        Msg::AuthFailedChmod2 { path } => format!("Failed to chmod 700 {path}").into(),
        Msg::AuthFailedCreateParentDirectory { path } => {
            format!("Failed to create parent directory for {path}").into()
        }
        Msg::AuthFailedCreateAuthDirectory { path } => {
            format!("Failed to create auth directory {path}").into()
        }
        Msg::AuthInvalidAuthCheckResponse => "Invalid /auth/check response".into(),
        Msg::AuthOauthLoginCheckFailedAfterConsecutive { consecutive_failures } => {
            format!("OAuth login check failed after {consecutive_failures} consecutive attempts").into()
        }
        Msg::AuthPollOnceThreadPanicked => "poll_once thread panicked".into(),
        Msg::AuthFailedParseAuthTokenResponse => "Failed to parse /auth/token response".into(),
        Msg::AuthFinishThreadPanicked => "finish thread panicked".into(),
        Msg::AuthTlsFallbackAlsoFailed => "TLS 1.2 fallback also failed".into(),
        Msg::AuthStartLoginThreadPanicked => "start_login thread panicked".into(),
        Msg::AuthFailedParseAuthLoginResponse => "Failed to parse /auth/login response".into(),
        Msg::AuthBrowserDidnTOpenOpenUrl => {
            "  Browser didn't open? Open the URL below in any browser to sign in:".into()
        }
        Msg::AuthPressEscCancel => "  Press ESC to cancel".into(),
        Msg::AuthLoginPollerStoppedUnexpectedly => "login poller stopped unexpectedly".into(),
        Msg::AuthLoginCancelledUser => "login cancelled by user".into(),
        Msg::AuthFailedOpenBrowser => "Failed to open browser".into(),
        Msg::AuthAndroidOpenAuthorizationUrlShownScreen => {
            "Android: open the authorization URL shown on screen in a browser".into()
        }
        Msg::AuthRefusingOpenNonWebAuthorizationUrl => {
            "refusing to open a non-web authorization URL".into()
        }
        Msg::AuthNotOpenBrowserShellexecutewReturned { code } => {
            format!("could not open the browser: ShellExecuteW returned {code}").into()
        }
        Msg::AuthUnsupportedPlatformBrowserAutoOpen => {
            "Unsupported platform for browser auto-open".into()
        }
        Msg::AuthFailedReadBrokerResponseBody => "Failed to read broker response body".into(),
        Msg::AuthRefreshAccessTokenThreadPanicked => "refresh_access_token thread panicked".into(),
        Msg::AuthInvalidAuthTomlPleaseUseLogin => {
            "Invalid auth.toml — please use /login first".into()
        }
        Msg::AuthLoggedPleaseUseLoginFirst => "Not logged in — please use /login first".into(),
        Msg::AuthLoginAccountChangedPleaseRetryRequest => {
            "Login account changed — please retry the request".into()
        }
        Msg::AuthTokenExpiredRefreshFailed => "Token expired and refresh failed".into(),
        Msg::AuthFailedRemoveAuthFile => "Failed to remove auth file".into(),
        Msg::AuthFailedReadAuthFile { auth_path } => {
            format!("Failed to read auth file at {auth_path}").into()
        }
        Msg::AuthFailedParseAuthFile { auth_path } => {
            format!("Failed to parse auth file at {auth_path}").into()
        }
        Msg::AuthFailedCreateAuthDirectory2 => "Failed to create auth directory".into(),
        Msg::AuthFailedOpenAuthRefreshLock => "Failed to open auth refresh lock".into(),
        Msg::AuthFailedAcquireAuthRefreshLock => "Failed to acquire auth refresh lock".into(),
        Msg::AuthFailedSerializeAuthInfo => "Failed to serialize auth info".into(),
        Msg::AuthFailedWriteAuthFile2 => "Failed to write auth file".into(),
        Msg::AuthFailedSetAuthFilePermissions => "Failed to set auth file permissions".into(),
        Msg::AuthParseAuthKeysResponse => "parse /auth/keys response".into(),
        Msg::AuthAuthKeysResponseMissingKey => "/auth/keys response missing `key`".into(),
        Msg::AuthParseModelsResponse => "parse /models response".into(),
        Msg::AuthBindLoopbackCallbackPort => "bind loopback callback port".into(),
        Msg::AuthSetCallbackListenerNonBlocking => "set callback listener non-blocking".into(),
        Msg::AuthAcceptCallbackConnection => "accept callback connection".into(),

        // ── errors and notices of the configuration file ──
        Msg::ConfigCannotReadProjectSearchConfig { path, error } => {
            format!("cannot read project search config {path}: {error}").into()
        }
        Msg::ConfigCannotReadProjectSearchConfig2 { path } => {
            format!("cannot read project search config {path}").into()
        }
        Msg::ConfigProjectSearchConfigTooLarge { path } => {
            format!("project search config is too large: {path}").into()
        }
        Msg::ConfigInvalidProjectSearchConfig { path, message } => {
            format!("invalid project search config {path}: {message}").into()
        }
        Msg::ConfigProjectSearchConfigTable => "project search config must be a table".into(),
        Msg::ConfigUnknownProjectSearchSetting { key } => {
            format!("unknown project search setting: {key}").into()
        }
        Msg::ConfigInvalidProjectSearchSettingType { path } => {
            format!("invalid project search setting type in {path}").into()
        }
        Msg::ConfigProviderAccountMissingProvider { id } => {
            format!("provider account `{id}` is missing `provider`").into()
        }
        Msg::ConfigProviderAccountUsesWhichDefaultEndpoint { id, provider } => {
            format!("provider account `{id}` uses `{provider}`, which has no default endpoint; set `base_url`").into()
        }
        Msg::ConfigModelMissingModel { id } => format!("model `{id}` is missing `model`").into(),
        Msg::ConfigModelMissingAccount { id } => {
            format!("model `{id}` is missing `account`").into()
        }
        Msg::ConfigModelReferencesUnknownAccount { id, account } => {
            format!("model `{id}` references unknown account `{account}`").into()
        }
        Msg::ConfigModelContextWindow { id } => {
            format!("model `{id}` has context_window = 0").into()
        }
        Msg::ConfigModelMaxTokens { id } => format!("model `{id}` has max_tokens = 0").into(),
        Msg::ConfigDefaultModelMatchAnyModelProfile { sel } => {
            format!("default_model `{sel}` does not match any model profile").into()
        }
        Msg::ConfigProviderAccountCollidesLegacyProviderSame { id } => {
            format!("provider account `{id}` collides with a legacy provider of the same name; the new-schema account wins").into()
        }
        Msg::ConfigModelCollidesLegacyProviderSameName { id } => {
            format!("model `{id}` collides with a legacy provider of the same name; the new-schema model wins").into()
        }
        Msg::ConfigLegacyProviderNotFound { name } => {
            format!("legacy provider `{name}` not found").into()
        }
        Msg::ConfigUpgradeNewSchemaAccountModelAlready { name } => {
            format!("cannot upgrade `{name}`: a new-schema account or model already uses that id").into()
        }
        Msg::ConfigModelSelectedSetDefaultModelDefault => {
            "no model selected (set `default_model` or `default_provider`)".into()
        }
        Msg::ConfigModelNotFound { selection_id } => {
            format!("model `{selection_id}` not found").into()
        }
        Msg::ConfigModelReferencesUnknownAccount2 { selection_id, account } => {
            format!("model `{selection_id}` references unknown account `{account}`").into()
        }
        Msg::ConfigFailedReadConfig { path } => format!("Failed to read config: {path}").into(),
        Msg::ConfigFailedParseConfig { path } => format!("Failed to parse config: {path}").into(),
        Msg::ConfigProvidersIgnored { name, error } => {
            format!("[providers.{name}] was ignored: {error}").into()
        }
        Msg::ConfigCaBundleUnreadable { path, error } => {
            format!("The ATOMCODE_CA_BUNDLE environment variable was ignored: cannot read {path} ({error})").into()
        }
        Msg::ConfigCaBundleEmpty { path } => {
            format!("The ATOMCODE_CA_BUNDLE environment variable was ignored: {path} has no usable PEM certificate").into()
        }
        Msg::ConfigUnknownLspServerOption { extension, key, meant } => {
            let hint = meant.map(|meant| format!("; did you mean {meant}?")).unwrap_or_default();
            format!("[lsp.servers.{extension}] has no option {key}, so it was ignored{hint}").into()
        }
        Msg::ConfigDefaultProviderUnavailableUsing { unavailable, fallback } => {
            format!("default_provider \"{unavailable}\" was unavailable; using \"{fallback}\"").into()
        }
        Msg::ConfigDefaultProviderUnavailableValidProvidersRemain { unavailable } => {
            format!("default_provider \"{unavailable}\" was unavailable; no valid providers remain").into()
        }
        Msg::ConfigProvidersConfiguredRunLoginProvider => {
            "No providers configured — run /login or /provider".into()
        }
        Msg::ConfigSeedConfigDefaultProviderMatchAny { default_provider } => {
            format!("seed config default_provider \"{default_provider}\" does not match any [providers.*] entry").into()
        }
        Msg::ConfigQualityConfiguredGatesConfigureQualityGates => {
            "Quality has no configured gates. Configure [[quality.gates]] first.".into()
        }
        Msg::ConfigQualitySupportsMostGates => "Quality supports at most 16 gates.".into(),
        Msg::ConfigQualityGatesNeedUniqueNonemptyNames => {
            "Quality gates need unique nonempty names and nonempty commands.".into()
        }
        Msg::ConfigQualityTimeoutSecsBetween => {
            "Quality timeout_secs must be between 1 and 300.".into()
        }
        Msg::ConfigModelEffectiveWindowIgnored { id } => {
            format!("model `{id}` has effective_window = 0; it is ignored").into()
        }
        Msg::ConfigModelEffectiveWindowAboveContextWindow { id, budget, context_window } => {
            format!("model `{id}` has effective_window = {budget}, above its context_window = {context_window}; it is ignored").into()
        }
        Msg::ConfigUnknownColourUseAutoRrggbb { value, roles } => {
            format!("unknown colour `{value}`: use auto, {roles}, 0-255 or #rrggbb").into()
        }
        Msg::ConfigUnknownStatusFieldExpected { id, segments } => {
            format!("unknown status field `{id}`: expected {segments}").into()
        }
        Msg::ConfigStatusFieldListedTwice { id } => {
            format!("status field `{id}` is listed twice").into()
        }
        Msg::ConfigExpectedFieldColourGot { pair } => {
            format!("expected field=colour, got `{pair}`").into()
        }
        Msg::ConfigUnknownStatusFieldExpected2 { id, separator, segments } => {
            format!("unknown status field `{id}`: expected {separator} or {segments}").into()
        }
        Msg::ConfigStatusFieldColouredTwice { id } => {
            format!("status field `{id}` is coloured twice").into()
        }
        Msg::ConfigModeModelSelectionCannotEmpty => "Mode model selection cannot be empty".into(),
        Msg::ConfigConfigFileNotTable { parent } => {
            format!("`{parent}` in the config file is not a table").into()
        }
        Msg::ConfigConfigFileNotTable2 { parent, id } => {
            format!("`{parent}.{id}` in the config file is not a table").into()
        }
        Msg::ConfigCannotPreserveHeaderNotStored => {
            "Cannot preserve a header that is not stored".into()
        }
        Msg::ConfigProviderNotFound { provider_name } => {
            format!("provider {provider_name} not found").into()
        }
        Msg::ConfigSerializeProviderConfigurationFailed { error } => {
            format!("serialize provider configuration failed: {error}").into()
        }
        Msg::ConfigInvalidHttpHeaderName => "Invalid HTTP header name".into(),
        Msg::ConfigTransportProxyHeadersCannotOverridden => {
            "Transport and proxy headers cannot be overridden".into()
        }
        Msg::ConfigInvalidHttpHeaderValue => "Invalid HTTP header value".into(),
        Msg::ConfigDuplicateHttpHeaderName => "Duplicate HTTP header name".into(),
        Msg::ConfigInvalidScheduledTaskId { id } => {
            format!("invalid scheduled task id {id}").into()
        }
        Msg::ConfigExpectedTrueFalse => "expected true or false".into(),
        Msg::ConfigExpectedOneAutoEnabledDisabled => {
            "expected one of: auto, enabled, disabled".into()
        }
        Msg::ConfigExpectedInteger => "expected an integer".into(),
        Msg::ConfigValueBetween { min, max } => {
            format!("value must be between {min} and {max}").into()
        }
        Msg::ConfigExpectedOne { values } => format!("expected one of: {values}").into(),
        Msg::ConfigThereProxyPinNoneSetWhen => {
            "there is no proxy to pin: none was set when this program started".into()
        }
        Msg::ConfigEnterAccountFullShownAddressHides => {
            "enter the account in full; the shown address hides it".into()
        }
        Msg::ConfigActiveModelSelectionTemporaryPersistedConfig { selection } => {
            format!("active model selection `{selection}` is temporary or not persisted in config.toml").into()
        }
        Msg::ConfigExpectedIntegerBetween { max } => {
            format!("expected an integer between 1 and {max}").into()
        }
        Msg::ConfigValueLeastUseDisableAutomaticRetries => {
            "value must be at least 1; use 1 to disable automatic retries".into()
        }
        Msg::ConfigFailedReadConfigDocument { path } => {
            format!("Failed to read config document: {path}").into()
        }
        Msg::ConfigFailedParseConfigDocument { path } => {
            format!("Failed to parse config document: {path}").into()
        }
        Msg::ConfigFailedOpenConfigLock { lock_path } => {
            format!("Failed to open config lock: {lock_path}").into()
        }
        Msg::ConfigFailedLockConfig { lock_path } => {
            format!("Failed to lock config: {lock_path}").into()
        }
        Msg::ConfigFailedUnlockConfig { lock_path } => {
            format!("Failed to unlock config: {lock_path}").into()
        }
        Msg::ConfigFailedCreateConfigDirectory { parent } => {
            format!("Failed to create config directory: {parent}").into()
        }
        Msg::ConfigConfigNotUtf { path } => format!("Config is not UTF-8: {path}").into(),
        Msg::ConfigFailedCreateTemporaryConfig { parent } => {
            format!("Failed to create temporary config in {parent}").into()
        }
        Msg::ConfigFailedWriteTemporaryConfig { path } => {
            format!("Failed to write temporary config for {path}").into()
        }
        Msg::ConfigFailedSyncTemporaryConfig { path } => {
            format!("Failed to sync temporary config for {path}").into()
        }
        Msg::ConfigFailedAtomicallyReplaceConfig { path } => {
            format!("Failed to atomically replace config: {path}").into()
        }
        Msg::ConfigFailedSyncConfigDirectory { parent } => {
            format!("Failed to sync config directory: {parent}").into()
        }
        Msg::ConfigVisionPreprocessingModelNotResolve => {
            "Vision preprocessing model does not resolve".into()
        }

        // ── errors and notices of CodingPlan ──
        Msg::PlanLoggedRunAtomcodeLoginCodingplanFlow => {
            "not logged in — run `atomcode login` (or the codingplan flow) first".into()
        }
        Msg::PlanFailedBuildCodingplanHttpClient => "failed to build CodingPlan HTTP client".into(),
        Msg::PlanParseClaimV2ResponseBody { body } => {
            format!("parse claim-v2 response (body: {body})").into()
        }
        Msg::PlanParseModelsV3ResponseBody { body } => {
            format!("parse models-v3 response (body: {body})").into()
        }
        Msg::PlanParseStatusV2ResponseBody { body } => {
            format!("parse status-v2 response (body: {body})").into()
        }
        Msg::PlanParseUsageResponseBody { body } => {
            format!("parse usage response (body: {body})").into()
        }
        Msg::PlanCodingplanReturned { descriptor, status, body } => {
            format!("CodingPlan {descriptor} returned {status} — {body}").into()
        }
        Msg::PlanBuildClient { error } => format!("build client: {error}").into(),
        Msg::PlanAlreadyLogged { username } => format!("already logged in as {username}").into(),
        Msg::PlanPlanForce { plan_type } => format!("plan in force ({plan_type})").into(),
        Msg::PlanAlreadyLogged2 { display } => format!("already logged in as {display}").into(),
        Msg::PlanLoginFailed { error } => format!("login failed: {error}").into(),
        Msg::PlanAlreadyClaimedUnderReviewUsing { tier } => {
            format!("already claimed (or under review) — using {tier}").into()
        }
        Msg::PlanClaimed { tier } => format!("claimed {tier}").into(),
        Msg::PlanClaimRefused { tier } => format!("{tier} claim refused").into(),
        Msg::PlanClaimRequest { tier, error } => format!("claim {tier} request: {error}").into(),
        Msg::PlanListModelsV3 { error } => format!("list models-v3: {error}").into(),
        Msg::PlanServerReturnedEmptyModelListSet => {
            "server returned an empty model list — cannot set up any provider".into()
        }
        Msg::PlanModelsAvailablePlanServerReturnedLocked { plan_type, all_models } => {
            format!("no models available on plan {plan_type} — server returned {all_models} locked entries").into()
        }
        Msg::PlanCodingplanModelRefreshNotComplete => {
            "CodingPlan model refresh did not complete".into()
        }
        Msg::PlanPreparedProviderMissing { name } => {
            format!("prepared provider {name} is missing").into()
        }
        Msg::PlanBuildClient2 => "build client".into(),

        // ── errors and notices of the terminal screen ──
        Msg::TuiBothDefineDisableOne { id, other, name } => {
            format!("`{id}` and `{other}` both define /{name}; disable one").into()
        }
        Msg::TuiUnexpectedHostReply { value } => format!("unexpected host reply: {value}").into(),
        Msg::TuiExpectedReadableRegularFile { full } => {
            format!("{full}: expected a readable regular file").into()
        }
        Msg::TuiUnexpectedRewindReply { value } => {
            format!("unexpected rewind reply: {value}").into()
        }
        Msg::TuiUnknownStatusField { id } => format!("unknown status field `{id}`").into(),
        Msg::TuiUnknownColour { value } => format!("unknown colour `{value}`").into(),
        Msg::TuiEmptyShortcut => "empty shortcut".into(),
        Msg::TuiUnknownModifier { modifier } => format!("unknown modifier {modifier}").into(),
        Msg::TuiDuplicateModifier { modifier } => format!("duplicate modifier {modifier}").into(),
        Msg::TuiUnsupportedShortcut { text } => format!("unsupported shortcut {text}").into(),
        Msg::TuiTextShortcutNeedsCtrlAltCmd => "a text shortcut needs Ctrl, Alt or Cmd".into(),
        Msg::TuiReservedQuestions { key } => format!("{key} is reserved in questions").into(),
        Msg::TuiDuplicateShortcut { key } => format!("duplicate shortcut {key}").into(),
        Msg::TuiConflictsCustomNewline { press } => {
            format!("{press} conflicts with custom newline").into()
        }
        Msg::TuiBothBindDisableOne { owner, id, press } => {
            format!("`{owner}` and `{id}` both bind {press}; disable one").into()
        }
        Msg::TuiReservedNavigationCancellation { key } => {
            format!("{key} is reserved for navigation or cancellation").into()
        }
        Msg::TuiAlreadyAssignedAnotherAction { key } => {
            format!("{key} is already assigned to another action").into()
        }
        Msg::TuiGoalPausedGoalReport { duration } => {
            format!("Goal paused · {duration} · /goal report").into()
        }
        Msg::TuiGoalRetryingS { secs } => format!("Goal retrying · {secs}s").into(),
        Msg::TuiGoalContinuing { duration } => format!("Goal continuing · {duration}").into(),
        Msg::TuiGoalActive { duration } => format!("Goal active · {duration}").into(),
        Msg::TuiFullScreenTerminal { describe } => {
            format!("full-screen terminal on {describe}").into()
        }
        Msg::TuiConnectionAgentLauncherProvidesAgentConnection => {
            "no connection to an agent: the launcher provides `agent-connection`".into()
        }
        Msg::TuiTerminalInputFailed { error } => format!("terminal input failed: {error}").into(),
        Msg::TuiColorsNotNoneTrue { value } => {
            format!("colors `{value}` is not none, 16, 256 or true").into()
        }
        Msg::TuiCannotTakeTerminal { error } => format!("cannot take the terminal: {error}").into(),
        Msg::TuiDshIndexUnavailable => "DSH index unavailable".into(),
        Msg::TuiDshInstallOptionsUnavailable => "DSH install options unavailable".into(),
        Msg::TuiBatchModelSavingUnavailable => "Batch model saving is unavailable".into(),
        Msg::TuiPaletteKeyNotSingleCharacter { key } => {
            format!("palette key `{key}` is not a single character").into()
        }
        Msg::TuiDuplicateShortcut2 { name } => format!("duplicate shortcut {name}").into(),
        Msg::TuiCapabilityInstallationUnavailable => {
            "Capability installation is unavailable".into()
        }
        Msg::TuiAtomcodeEarlierShellLinesOmitted { omitted } => {
            format!("[atomcode: {omitted} earlier shell lines omitted]").into()
        }
        Msg::TuiSetWindowsConsoleUtfCodePages { input, output } => format!("AtomCode did not start: this console does not support UTF-8. Use Windows Terminal, or run cmd.exe /c \"chcp 65001 >nul & atomcode\". (Code pages: input {input}, output {output})").into(),
        Msg::TuiThemeNotAutoDarkLight { value } => {
            format!("theme `{value}` is not auto, dark or light").into()
        }

        // ── errors and notices of the coding runtime ──
        Msg::RunProjectPolicyChangedProposalStale => {
            "the project or policy changed; this proposal is stale".into()
        }
        Msg::RunMissingProjectSettingsDirectory => "missing project settings directory".into(),
        Msg::RunProjectSettingsDirectorySymlink => "project settings directory is a symlink".into(),
        Msg::RunInvalidPermissionWriterLock => "invalid permission writer lock".into(),
        Msg::RunSettingsRegularNonSymlinkJsonFile => {
            "settings must be a regular, non-symlink JSON file under 2 MiB".into()
        }
        Msg::RunSettingsContainMalformedPermissionRules => {
            "settings contain malformed permission rules".into()
        }
        Msg::RunFileAllowRulesAuthorizedReviewThem => {
            "the file has allow rules that are not authorized; review them first".into()
        }
        Msg::RunExpectedExactBashRule => "expected an exact Bash rule".into(),
        Msg::RunProjectSaveCannotBroadenCommandWildcard => {
            "project save cannot broaden a command into a wildcard".into()
        }
        Msg::RunEmptyCommand => "empty command".into(),
        Msg::RunDenyRuleNowBlocksCommand => "a deny rule now blocks this command".into(),
        Msg::RunSettingsObject => "settings must be an object".into(),
        Msg::RunPermissionsObject => "permissions must be an object".into(),
        Msg::RunPermissionsAllowArray => "permissions.allow must be an array".into(),
        Msg::RunPermissionsAllowContainsNonStringRule => {
            "permissions.allow contains a non-string rule".into()
        }
        Msg::RunCannotReadPermissions { path, error } => {
            format!("cannot read permissions from {path}: {error}").into()
        }
        Msg::RunInvalidPermissionSettingsExpectedRegularFile { path } => {
            format!("invalid permission settings in {path}: expected a regular file").into()
        }
        Msg::RunInvalidPermissionSettings { path, error } => {
            format!("invalid permission settings in {path}: {error}").into()
        }
        Msg::RunInvalidPermissionSettingsExpectedJsonObject { path } => {
            format!("invalid permission settings in {path}: expected a JSON object").into()
        }
        Msg::RunInvalidPermissionSettingsPermissionsObject { path } => {
            format!("invalid permission settings in {path}: permissions must be an object").into()
        }
        Msg::RunInvalidPermissionRuleExpectedToolTool { path } => {
            format!("invalid permission rule in {path} (expected Tool or Tool(pattern))").into()
        }
        Msg::RunQualityEvidenceExceedsReadLimit => {
            "Quality evidence exceeds the read limit.".into()
        }
        Msg::RunQualityEvidenceBelongsDifferentSession => {
            "Quality evidence belongs to a different session.".into()
        }
        Msg::RunCompletedQualityAttemptWaive => "No completed quality attempt to waive.".into(),
        Msg::RunUnverifiedFailedStaleResultExplicitlyWaived => {
            "Only an unverified, failed or stale result can be explicitly waived.".into()
        }
        Msg::RunUsageQualityOffStatusEvidenceWaive => {
            "Usage: /quality on|off|status|evidence|waive <reason>".into()
        }
        Msg::RunQualityRequiresReadableGitWorktreeInitial => {
            "Quality requires a readable Git worktree with an initial commit.".into()
        }
        Msg::RunQualitySnapshotExceedsMibLimit => {
            "Quality snapshot exceeds the 32 MiB limit.".into()
        }
        Msg::RunQualityFileSnapshotExceedsMibTotal => {
            "Quality file snapshot exceeds 256 MiB total or 64 MiB per file.".into()
        }
        Msg::RunQualityFileGrewBeyondMibWhile => {
            "Quality file grew beyond 64 MiB while reading.".into()
        }
        Msg::RunQualityCannotSnapshot { path } => format!("Quality cannot snapshot {path}").into(),
        Msg::RunQualityEvidencePathUnavailable => "Quality evidence path is unavailable.".into(),
        Msg::RunQualityEvidenceDirectoryUnavailable => {
            "Quality evidence directory is unavailable.".into()
        }
        Msg::RunQualityEvidenceNotSaved { error } => {
            format!("Quality evidence could not be saved: {error}").into()
        }
        Msg::RunEvidencePersistenceFailed { error } => {
            format!("Evidence persistence failed: {error}").into()
        }
        Msg::RunQualityChecking { name } => format!("Quality: checking {name}.").into(),
        Msg::RunAtomgitToolSetupFailed { error } => {
            format!("AtomGit tool setup failed: {error}").into()
        }
        Msg::RunGrapeToolSetupFailed { error } => {
            format!("Grape tool setup failed: {error}").into()
        }
        Msg::RunMcpToolDiscoveryStillRunningTry => {
            "MCP tool discovery is still running; try reconnect after it finishes".into()
        }
        Msg::RunMcpServerNotConfigured { server } => {
            format!("MCP server '{server}' is not configured").into()
        }
        Msg::RunMcpServerNoConfigFileEdit { server } => {
            format!("MCP server '{server}' has no config file to edit").into()
        }
        Msg::RunSessionSnapshotVersionUnsupportedKernelSupports { version, snapshot_version } => {
            format!("session snapshot version {version} unsupported (this kernel supports {snapshot_version}); refusing to rebind the session id to an empty conversation").into()
        }
        Msg::RunFailedReadCustomInitPrompt { path, error } => {
            format!("failed to read custom /init prompt {path}: {error}").into()
        }
        Msg::RunFailedInspectCustomInitPrompt { path, error } => {
            format!("failed to inspect custom /init prompt {path}: {error}").into()
        }
        Msg::RunCustomInitPromptUtf { path, error } => {
            format!("custom /init prompt must be UTF-8 ({path}): {error}").into()
        }
        Msg::RunCustomInitPromptEmpty { path } => {
            format!("custom /init prompt is empty: {path}").into()
        }
        Msg::RunCustomInitPromptTooLargeBytes { path, actual, max_custom_init_prompt_bytes } => {
            format!("custom /init prompt is too large: {path} is {actual} bytes; maximum is {max_custom_init_prompt_bytes} bytes").into()
        }
        Msg::RunSessionChangedWhileAcquiringLease { id } => {
            format!("session {id} changed while acquiring its lease").into()
        }
        Msg::RunSessionEarlierWriteFailedNothingMore { session_id } => {
            format!("session {session_id}: an earlier write failed; nothing more is kept").into()
        }
        Msg::RunSessionWritingLogFailed { session_id, error } => {
            format!("session {session_id}: writing its log failed: {error}").into()
        }
        Msg::RunSessionEarlierWriteFailedNothingMore2 { id } => {
            format!("session {id}: an earlier write failed; nothing more is kept").into()
        }
        Msg::RunSessionWritingLogFailed2 { id, error } => {
            format!("session {id}: writing its log failed: {error}").into()
        }
        Msg::RunSessionRuntimeHoldsNoLease { session_id } => format!("session {session_id} is not open here").into(),
        Msg::RunSessionLogCannotKeptNotRun { session_id, error } => {
            format!("session {session_id}: its log cannot be kept, so it does not run: {error}").into()
        }
        Msg::RunStopping { error } => format!("{error}; stopping it").into(),
        Msg::RunOriginalImagesNotKeptDisplay { error } => {
            format!("original images could not be kept for display: {error}").into()
        }
        Msg::RunPermissionsIgnoringMalformedRuleExpectedTool { raw } => {
            format!("[permissions] ignoring malformed rule {raw} (expected `Tool` or `Tool(pattern)`, e.g. `Bash(git *)`)").into()
        }
        Msg::RunModeModel { selection, error } => format!("Mode model {selection}: {error}").into(),
        Msg::RunModelNotSupportReasoningEffort { provider_name, effort } => {
            format!("Model {provider_name} does not support reasoning effort {effort}").into()
        }
        Msg::RunModelNotSupportRestoredReasoningEffort { provider_name, effort } => {
            format!("Model {provider_name} does not support restored reasoning effort {effort}").into()
        }
        Msg::RunInvalidQueueCheckpoint => "The saved queue of messages cannot be read".into(),
        Msg::RunInvalidDuplicateQueueReceipt => "invalid or duplicate queue receipt".into(),
        Msg::RunQualityUnavailableHost => "Quality is unavailable in this host.".into(),
        Msg::RunGoalRecheckUnavailable => "goal recheck is unavailable".into(),
        Msg::RunGoalReportUnavailable => "goal report is unavailable".into(),
        Msg::RunGoalQuestionsUnavailable => "goal questions are unavailable".into(),
        Msg::RunMcpServerDisabledEnableFirst { server } => {
            format!("MCP server '{server}' is disabled; enable it first").into()
        }
        Msg::RunChangeMcpServerSavedTurnStarted { server } => {
            format!("the change to MCP server '{server}' is saved, but a turn started before it could be applied; run /mcp reload when the turn ends").into()
        }
        Msg::RunRewindCompensationFailed { error, compensation } => {
            format!("{error}; rewind compensation failed: {compensation}").into()
        }
        Msg::RunScheduledS { delay_seconds, reason } => {
            format!("scheduled in {delay_seconds}s: {reason}").into()
        }
        Msg::RunStoppedNewToolEvidenceConsecutiveRounds { no_progress } => format!("stopped: {no_progress} rounds in a row made no progress. Tell the model what to try next.").into(),
        Msg::RunGoal { note } => format!("goal {note}").into(),
        Msg::RunEndedModelFailed => "the model request failed".into(),
        Msg::RunEndedModelSilent => "the model did not answer in time".into(),
        Msg::RunEndedLimited => "the model service is limiting requests".into(),
        Msg::RunEndedRepeating => "the model kept repeating the same steps".into(),
        Msg::RunEndedAtLimit => "the round reached its step limit".into(),
        Msg::RunEndedCancelled => "cancelled".into(),
        Msg::RunEndedEarly => "the round did not finish normally".into(),
        Msg::RunBoundedLoggedEvidenceRemainsInsufficientGoal { detail } => {
            format!("bounded logged evidence remains insufficient; goal retained: {detail}").into()
        }
        Msg::RunEvaluationRecoveryBudgetExhaustedGoalRetained { detail } => {
            format!("evaluation recovery budget exhausted; goal retained: {detail}").into()
        }
        Msg::RunEvaluatorFailedGoalRetained { error } => format!("whether it is reached could not be checked; send a message to go on. Details: {error}").into(),
        Msg::RunAccountChanged => "account changed".into(),
        Msg::RunQuotaAccountChanged => "quota account changed".into(),
        Msg::RunMcpReconnectTaskFailed { error } => {
            format!("MCP reconnect task failed: {error}").into()
        }
        Msg::RunSessionLogReadUndoRuntimeStopped { error, health } => format!("The session file could not be read for the undo, so the session was stopped ({error}; {health}). Check disk space and folder permissions, then open the session again.").into(),
        Msg::RunRewindCheckpointUpdateFailed { error } => {
            format!("rewind checkpoint update failed: {error}").into()
        }
        Msg::RunRewindCheckpointTaskFailed { error } => {
            format!("rewind checkpoint task failed: {error}").into()
        }
        Msg::RunRewindFailed { recover, error } => {
            format!("rewind {recover} failed: {error}").into()
        }
        Msg::RunRewindTaskFailed { recover, error } => {
            format!("rewind {recover} task failed: {error}").into()
        }
        Msg::RunProviderReconfigureRollbackFailed { rollback_error } => {
            format!("provider reconfigure rollback failed: {rollback_error}").into()
        }
        Msg::RunCandidateCleanupFailed { error, cleanup_error } => {
            format!("{error}; candidate cleanup failed: {cleanup_error}").into()
        }
        Msg::RunCanonicalNativeSessionHealthCheckFailed { health } => {
            format!("; canonical native session health check failed: {health}").into()
        }
        Msg::RunUndoPersistenceProvenSafeRuntimeStopped { error, detail } => format!("The undo may not have been saved, so the session was stopped ({error}{detail}). Check disk space and folder permissions, then open the session again.").into(),
        Msg::RunUndoRollbackPersistenceFailed { error } => {
            format!("undo rollback persistence failed: {error}").into()
        }
        Msg::RunUndoRollbackPersistenceFailedRuntimeStopped { error } => format!("The undo could not be taken back, so the session was stopped ({error}). Check disk space and folder permissions, then open the session again.").into(),
        Msg::RunUndoRollbackFailed { rollback_error } => {
            format!("undo rollback failed: {rollback_error}").into()
        }
        Msg::RunSnapshotRestoreFailed { error } => {
            format!("; snapshot restore failed: {error}").into()
        }
        Msg::RunConversationRestorePersistenceFailedRuntimeStopped { reason } => format!("The restored conversation could not be saved, so the session was stopped ({reason}). Check disk space and folder permissions, then open the session again.").into(),
        Msg::RunConversationRestoreRollbackFailed { rollback_error } => {
            format!("conversation restore rollback failed: {rollback_error}").into()
        }
        Msg::RunCompactionPersistenceBecameUncertainRuntimeStopped { error } => format!("The compacted conversation may not have been saved, so the session was stopped ({error}). Check disk space and folder permissions, then open the session again.").into(),
        Msg::RunSessionPersistenceBecameUncertainRuntimeStopped { error } => format!("The session may not have been saved, so it was stopped ({error}). Check disk space and folder permissions, then open the session again.").into(),
        Msg::RunTurnFailedGoalRetainedSendMessage { reason } => format!("{reason}; send a message to go on").into(),
        Msg::RunResumedPromptPreparedReplayStaysPending { error } => format!("The message left unanswered last time was not sent again. Open the session again to retry. Details: {error}").into(),
        Msg::RunCannotForkSession { error } => format!("cannot fork session: {error}").into(),
        Msg::RunPreparedSessionLeaseNot { id, other } => {
            format!("prepared session lease is for {id}, not {other}").into()
        }
        Msg::RunSessionWorkingDirectoryNotAbsolute { working_dir } => {
            format!("session working directory is not absolute: {working_dir}").into()
        }
        Msg::RunSessionWorkingDirectoryNotDirectory { working_dir } => {
            format!("session working directory is not a directory: {working_dir}").into()
        }
        Msg::RunCannotChangeDirectory { target, error } => {
            format!("cannot change directory to {target}: {error}").into()
        }
        Msg::RunWorkingDirectoryNotDirectory { canonical } => {
            format!("working directory is not a directory: {canonical}").into()
        }
        Msg::RunFailedDiscardUncommittedSession { id, error } => {
            format!("failed to discard uncommitted session {id}: {error}").into()
        }
        Msg::RunQuotaCheckTimedOut => "quota check timed out".into(),
        Msg::RunSnapshotRollbackPersistenceFailed { error } => {
            format!("snapshot rollback persistence failed: {error}").into()
        }
        Msg::RunFollowupNotStartNewTurn => "followup did not start a new turn".into(),
        Msg::RunNotReadSessionLog { error } => {
            format!("could not read the session log: {error}").into()
        }
        Msg::RunSessionPersistenceBecameUncertainWhileStopping { error } => {
            format!("session persistence became uncertain while stopping the current agent: {error}").into()
        }
        Msg::RunSessionPersistenceBecameUncertainWhileStopping2 { error } => format!("The session may not have been saved, so it was stopped ({error}). Check disk space and folder permissions, then open the session again.").into(),

        // ── errors and notices of the web service ──
        Msg::WebFailedLoadConfig { error } => format!("Failed to load config: {error}").into(),
        Msg::WebProviderNameCannotEmpty => "Provider name cannot be empty".into(),
        Msg::WebProviderNameCannot => "Provider name cannot be '.' or '..'".into(),
        Msg::WebProviderNameContainNulNewlineCarriage => {
            "Provider name cannot contain /, \\, NUL, newline, carriage return, or tab".into()
        }
        Msg::WebFailedUpdateConfig { error } => format!("Failed to update config: {error}").into(),
        Msg::WebModePreferencesSavedLiveApplicationFailed { error } => format!("The mode settings are saved, but the open session does not use them yet: {error}").into(),
        Msg::WebModelSelectionIdEmptyContainsInvalid => {
            "model selection id is empty or contains an invalid character".into()
        }
        Msg::WebSelectBetweenModels => "select between 1 and 100 models".into(),
        Msg::WebProviderAccountNotFound { account_id } => {
            format!("provider account `{account_id}` not found").into()
        }
        Msg::WebRuntimeProviderAccountsCannotModified => "this account is only for the current run and cannot be changed".into(),
        Msg::WebModelCannotEmpty => "model cannot be empty".into(),
        Msg::WebContextWindowGreaterZero => "context_window must be greater than zero".into(),
        Msg::WebMaxTokensGreaterZero => "max_tokens must be greater than zero".into(),
        Msg::WebDuplicateModelRequest { model } => {
            format!("duplicate model `{model}` in request").into()
        }
        Msg::WebModelAlreadyExistsAccount { model, account_id } => {
            format!("model `{model}` already exists in account `{account_id}`").into()
        }
        Msg::WebDuplicateModelSelectionRequest { selection_id } => {
            format!("duplicate model selection `{selection_id}` in request").into()
        }
        Msg::WebModelSelectionAlreadyExists { selection_id } => {
            format!("model selection `{selection_id}` already exists").into()
        }
        Msg::WebModelEndpointReturnedHttp { status, suffix } => {
            format!("Model endpoint returned HTTP {status}{suffix}").into()
        }
        Msg::WebProviderAccountNotFound2 => "provider account not found".into(),
        Msg::WebManagedCodingplanProviderAccount => "managed CodingPlan provider account".into(),
        Msg::WebManagedCodingplanProvider => "managed CodingPlan provider".into(),
        Msg::WebModelSelectionAlreadyExists2 { name } => {
            format!("model selection {name} already exists").into()
        }
        Msg::WebProviderAlreadyExists { name } => {
            format!("Provider '{name}' already exists").into()
        }
        Msg::WebProviderAlreadyExists2 { final_name } => {
            format!("provider {final_name} already exists").into()
        }
        Msg::WebAccountModelNotFound { name } => {
            format!("account for model {name} not found").into()
        }
        Msg::WebProviderNotFound { name } => format!("provider {name} not found").into(),
        Msg::WebProviderNotFound2 { name } => format!("Provider '{name}' not found").into(),
        Msg::WebProviderAlreadyExists3 { final_name } => {
            format!("Provider '{final_name}' already exists").into()
        }
        Msg::WebProviderVanishedAfterUpdate { final_name } => {
            format!("Provider '{final_name}' vanished after update").into()
        }
        Msg::WebProviderNotFound3 { requested } => format!("provider {requested} not found").into(),
        Msg::WebProviderVanishedAfterUpdate2 { name } => {
            format!("Provider '{name}' vanished after update").into()
        }
        Msg::WebManagedLoginCannotChangedHere { id } => {
            format!("'{id}' is managed by /login and cannot be changed here").into()
        }
        Msg::WebNotConfiguration { id } => format!("'{id}' is not in the configuration").into(),
        Msg::WebAlreadyConfiguration { id } => {
            format!("'{id}' is already in the configuration").into()
        }
        Msg::WebAlreadyUnderAccount { model } => {
            format!("'{model}' is already under this account").into()
        }
        Msg::WebLegacyEntryDisplayNameAddModel { id } => {
            format!("'{id}' is a legacy entry and has no display name; add a model to upgrade it").into()
        }
        Msg::WebUnknownReasoningLevel { level } => {
            format!("Unknown reasoning level '{level}'").into()
        }
        Msg::WebReasoningLevelNotOneModelOffers { error, allowed } => {
            format!("Reasoning level '{error}' is not one this model offers ({allowed})").into()
        }
        Msg::WebUnknownProvider { provider } => format!("Unknown provider '{provider}'").into(),
        Msg::WebUnknownProvider2 { protocol } => format!("Unknown provider '{protocol}'").into(),
        Msg::WebReasoningHistoryNotPreserveExcludeInclude { value } => {
            format!("reasoning_history '{value}' is not preserve, exclude or include").into()
        }
        Msg::WebSwitchTaskSProjectBeforeChanging => {
            "switch to the task's project before changing its automation".into()
        }
        Msg::WebWorkingDirectoryNotDirectory => "working directory is not a directory".into(),
        Msg::WebTranscriptionPackageFailed { package, error } => {
            format!("the transcription package `{package}` failed: {error}").into()
        }
        Msg::WebRecordingDirectoryNotAvailable { root, error } => {
            format!("the recording directory {root} is not available: {error}").into()
        }
        Msg::WebCannotReadRecording { path, error } => {
            format!("cannot read the recording {path}: {error}").into()
        }
        Msg::WebRecordingOutside { root } => format!("the recording is outside {root}").into(),
        Msg::WebCannotReadRecording2 { resolved, error } => {
            format!("cannot read the recording {resolved}: {error}").into()
        }
        Msg::WebRecordingBytesTooShortWavFile { size } => {
            format!("the recording is {size} bytes, too short to be a WAV file").into()
        }
        Msg::WebRecordingBytesLimit { size, max_recording_bytes } => {
            format!("the recording is {size} bytes; the limit is {max_recording_bytes}").into()
        }
        Msg::WebRecordingGrewPastByteLimitWhile { max_recording_bytes } => {
            format!("the recording grew past the {max_recording_bytes} byte limit while being read").into()
        }
        Msg::WebRecordingNotWavFile => "the recording is not a WAV file".into(),
        Msg::WebTranscriptionTaskPanicked { error } => {
            format!("the transcription task panicked: {error}").into()
        }
        Msg::WebProviderNoLongerConfigured { provider } => {
            format!("provider `{provider}` is no longer configured").into()
        }
        Msg::WebProviderNoBaseUrl { provider } => {
            format!("provider `{provider}` has no base URL").into()
        }
        Msg::WebProviderNoUsableCredential { provider } => {
            format!("provider `{provider}` has no usable credential").into()
        }
        Msg::WebCannotBuildHttpClient { error } => {
            format!("cannot build the HTTP client: {error}").into()
        }
        Msg::WebCannotReach { url, error } => format!("cannot reach {url}: {error}").into(),
        Msg::WebAnswered { url, status, detail } => {
            format!("{url} answered {status}: {detail}").into()
        }
        Msg::WebTranscriptionEndpointReturnedUnreadableJson { error } => {
            format!("the transcription endpoint returned unreadable JSON: {error}").into()
        }
        Msg::WebInvalidProjectSessionBucket => "invalid project session bucket".into(),
        Msg::WebProviderNotFound4 { resolved } => format!("Provider '{resolved}' not found").into(),
        Msg::WebProviderBuildTaskPanicked { error } => {
            format!("provider build task panicked: {error}").into()
        }
        Msg::WebProviderConstructionFailed { error } => {
            format!("provider construction failed: {error}").into()
        }
        Msg::WebSessionIdRequiredUndo => "session_id required for undo".into(),
        Msg::WebSessionNotFound { sid } => format!("session {sid} not found").into(),
        Msg::WebSessionIdRequiredContext => "session_id required for context".into(),
        Msg::WebMemoryDeletionFailedAfterEntriesRemoved { removed, path, error } => {
            format!("memory: deletion failed after {removed} entries were removed: {path}: {error}").into()
        }
        Msg::WebSessionIdRequiredCompact => "session_id required for compact".into(),
        Msg::WebModelProxy { mode } => format!("  Model proxy:  {mode}\n").into(),
        Msg::WebSessionIdRequiredCost => "session_id required for cost".into(),
        Msg::WebSessionIdRequiredTodo => "session_id required for todo".into(),
        Msg::WebQualityCommandRequiresCurrentLiveSession { error } => format!("The quality command works only in the open session: {error}").into(),
        Msg::WebSessionIdRequiredQuality => "session_id required for quality".into(),
        Msg::WebUnknownCommand { value } => format!("unknown command: {value}").into(),
        Msg::WebHomeSetGitSCredentialStore => {
            "HOME is not set: git's credential store has no place to live. Start the daemon with HOME pointing at the product tree.".into()
        }
        Msg::WebUnsupportedSchemeGiveHttpsDefaultHttp { value } => {
            format!("unsupported scheme {value}: give `https` (default) or `http`").into()
        }
        Msg::WebCannotReadLeftUntouched { path } => {
            format!("cannot read {path}; it was left untouched").into()
        }
        Msg::WebLinkFileCannotReachedLeftUntouched { path } => {
            format!("{path} is a link to a file that cannot be reached; it was left untouched").into()
        }
        Msg::WebHostNameGiveAtomgitComRepository { host } => {
            format!("not a host name: {host} (give `atomgit.com`, not a repository URL)").into()
        }
        Msg::WebEmpty { what } => format!("{what} is empty").into(),
        Msg::WebOneLine { what } => format!("{what} must be one line").into(),
        Msg::WebCloneDestinationRelativePathInsideProject { dir } => {
            format!("clone destination must be a relative path inside the project: {dir}").into()
        }
        Msg::WebDeriveDestinationDirectoryPassOneExplicitly { url } => {
            format!("cannot derive a destination directory from {url}; pass one explicitly").into()
        }
        Msg::WebCloneDestinationAlreadyExists { dir } => {
            format!("clone destination already exists: {dir}").into()
        }
        Msg::WebGitStatusFailed { error } => format!("git status failed: {error}").into(),
        Msg::WebPathRelativeInsideRepository { path } => {
            format!("path must be relative and inside the repository: {path}").into()
        }
        Msg::WebCannotInspectUntrackedFile { relative, error } => {
            format!("cannot inspect untracked file {relative}: {error}").into()
        }
        Msg::WebUntrackedDiffRequiresRegularFileInside => {
            "untracked diff requires a regular file inside the repository".into()
        }
        Msg::WebCannotResolveRepositoryRoot { error } => {
            format!("cannot resolve repository root: {error}").into()
        }
        Msg::WebCannotResolveUntrackedFile { relative, error } => {
            format!("cannot resolve untracked file {relative}: {error}").into()
        }
        Msg::WebUntrackedFileResolvesOutsideRepository => {
            "untracked file resolves outside the repository".into()
        }
        Msg::WebGitDiffExited { status } => format!("git diff exited with {status}").into(),
        Msg::WebFailedRunGit { error } => format!("failed to run git: {error}").into(),
        Msg::WebGitTimedOutAfterS { what, seconds } => {
            format!("git {what} timed out after {seconds}s").into()
        }
        Msg::WebGitExited { status } => format!("git exited with {status}").into(),
        Msg::WebFailedWaitGit { error } => format!("failed to wait for git: {error}").into(),
        Msg::WebFailedReadGitDiff { error } => format!("failed to read git diff: {error}").into(),
        Msg::WebFailedStopOversizedGitDiff { error } => {
            format!("failed to stop oversized git diff: {error}").into()
        }
        Msg::WebFailedReadGitDiffError { error } => {
            format!("failed to read git diff error: {error}").into()
        }
        Msg::WebGitDiffTimedOutAfterS { seconds } => {
            format!("git diff timed out after {seconds}s").into()
        }
        Msg::WebNoPathsGiven => "no paths given".into(),
        Msg::WebPathRelativeInsideRepository2 { raw } => {
            format!("path must be relative and inside the repository: {raw}").into()
        }
        Msg::WebAutoModeNotSavedStartupDefault => {
            "auto mode is not saved as the startup default".into()
        }
        Msg::WebModelSwitchedSavingDefaultFailed { error } => {
            format!("model switched, but saving it as default failed: {error}").into()
        }
        Msg::WebCompactCompletedWithoutResumableSessionSnapshot => {
            "compact completed without a resumable session snapshot".into()
        }
        Msg::WebCompactFailed { error } => format!("compact failed: {error}").into(),
        Msg::WebProviderReloadFailed { error } => format!("Could not switch the model: {error}").into(),
        Msg::WebProviderDeactivationFailed { error } => format!("Could not stop using this model: {error}").into(),
        Msg::WebSnapshotRestoreFailed { error } => format!("The conversation could not be restored: {error}").into(),
        Msg::WebUndoFailed { error } => format!("Could not undo: {error}").into(),
        Msg::WebProviderLongerConfiguredSelectAvailableModel { provider } => {
            format!("Provider {provider} is no longer configured. Select an available model in chat before continuing.").into()
        }
        Msg::WebConfigSavedLiveProviderSynchronizationFailed { error } => format!("The configuration is saved, but the open session does not use it yet: {error}").into(),
        Msg::WebConfigSavedLiveProviderReloadFailed { error } => format!("The configuration is saved, but the open session does not use it yet: {error}").into(),
        Msg::WebLiveEventSerializationFailed { error } => {
            format!("live event serialization failed: {error}").into()
        }
        Msg::WebLiveStreamLaggedEventsReconnect { skipped } => {
            format!("live stream lagged by {skipped} events; reconnect").into()
        }
        Msg::WebUnknownQueueAction { value } => format!("unknown queue action: {value}").into(),
        Msg::WebVlProviderNotFoundConfig { vl_name } => {
            format!("VL provider '{vl_name}' not found in config").into()
        }
        Msg::WebNoVisionModelConfigured { image_rejected } => {
            format!("{image_rejected}no vision model configured").into()
        }
        Msg::WebVisionModelNotFound { image_rejected } => {
            format!("{image_rejected}vision model not found").into()
        }
        Msg::WebSelectedVisionModelNotAcceptImages { image_rejected } => {
            format!("{image_rejected}selected vision model does not accept images").into()
        }
        Msg::WebCannotReadConfiguration { image_rejected } => {
            format!("{image_rejected}cannot read configuration").into()
        }
        Msg::WebModelNotFound { image_rejected } => {
            format!("{image_rejected}model not found").into()
        }
        Msg::WebLoadProviderConfigFailed { error } => {
            format!("load provider config failed: {error}").into()
        }
        Msg::WebProviderReloadRejected { error } => format!("Could not switch the model: {error}").into(),
        Msg::WebDetermineImageInputModel { error } => {
            format!("Cannot determine the image input model: {error}").into()
        }
        Msg::WebLiveSubmitRejected { error } => format!("Your message was not sent: {error}").into(),
        Msg::WebRequestBodyNotRead { error } => {
            format!("the request body could not be read: {error}").into()
        }
        Msg::WebSessionIdNot { field, named } => {
            format!("`{field}` must be a session id, not {named}").into()
        }
        Msg::WebSessionSwitchRejected { error } => format!("Could not switch to this session: {error}").into(),
        Msg::WebProviderNotFound5 { provider } => format!("provider {provider} not found").into(),
        Msg::WebProviderSessionRejected { error } => format!("Could not switch the model for this session: {error}").into(),
        Msg::WebStopCurrentTaskBeforeChangingMode => {
            "Stop the current task before changing a mode-bound model".into()
        }
        Msg::WebInvalidReasoningEffort { value } => {
            format!("invalid reasoning_effort: {value}").into()
        }
        Msg::WebReasoningEffortNotSupported { level, target } => {
            format!("reasoning_effort {level} not supported by {target}").into()
        }
        Msg::WebProviderNotFound6 { target } => format!("provider {target} not found").into(),
        Msg::WebReasoningEffortNotSupported2 { target } => {
            format!("reasoning_effort not supported by {target}").into()
        }
        Msg::WebSaveProviderConfigFailed { error } => {
            format!("save provider config failed: {error}").into()
        }
        Msg::WebProviderReloadRejectedConfigRollbackFailed { error, rollback } => format!("The model could not be switched ({error}), and the settings could not be put back ({rollback})").into(),
        Msg::WebUserInputRequestNotAccepted { error } => format!("Your answer was not delivered: {error}").into(),
        Msg::WebPolicyInterventionResolutionNotAccepted { error } => format!("Your choice was not delivered: {error}").into(),
        Msg::WebCannotBuildHttpClient2 { error } => {
            format!("cannot build HTTP client: {error}").into()
        }
        Msg::WebCannotFetch { url, error } => format!("cannot fetch {url}: {error}").into(),
        Msg::WebReturned { url, status } => format!("{url} returned {status}").into(),
        Msg::WebCannotRead { url, error } => format!("cannot read {url}: {error}").into(),
        Msg::WebMarketDocumentOverByteLimit { max_document_bytes } => {
            format!("market document is over the {max_document_bytes} byte limit").into()
        }
        Msg::WebCannotReadNotValidUtf { url } => {
            format!("cannot read {url}: not valid UTF-8").into()
        }
        Msg::WebCannotRead2 { file, error } => format!("cannot read {file}: {error}").into(),
        Msg::WebCannotRead3 { path, error } => format!("cannot read {path}: {error}").into(),
        Msg::WebCannotWrite { path, error } => format!("cannot write {path}: {error}").into(),
        Msg::WebMarketNotPublishProviderCalled { name } => {
            format!("the market does not publish a provider called `{name}`").into()
        }
        Msg::WebMarketEntryNoDownloadLocation => "the market entry has no download location".into(),
        Msg::WebDownloadFailed { error } => format!("download failed: {error}").into(),
        Msg::WebDownloadFailedHttp { status } => format!("download failed: HTTP {status}").into(),
        Msg::WebArtifactOverByteLimit { max_artifact_bytes } => {
            format!("artifact is over the {max_artifact_bytes} byte limit").into()
        }
        Msg::WebFileOverByteLimit { cap } => format!("file is over the {cap} byte limit").into(),
        Msg::WebCannotCreate { dir, error } => format!("cannot create {dir}: {error}").into(),
        Msg::WebMarketPublishesNoSha256 { name } => {
            format!("the market publishes no sha256 for {name}").into()
        }
        Msg::WebSha256MismatchExpectedGot { expected, actual } => {
            format!("sha256 mismatch: expected {expected}, got {actual}").into()
        }
        Msg::WebInstallTaskFailed { error } => format!("install task failed: {error}").into(),
        Msg::WebCannotCreate2 { parent, error } => {
            format!("cannot create {parent}: {error}").into()
        }
        Msg::WebCannotEncodeDataDirRegistry { error } => {
            format!("cannot encode data-dir registry: {error}").into()
        }
        Msg::WebInvalidPackageName { package } => format!("invalid package name: {package}").into(),
        Msg::WebNoCommandBuildPluginhostInstalled { package } => {
            format!("`{package}` has no command in this build (is pluginhost installed?)").into()
        }
        Msg::WebCannotRun { package, error } => format!("cannot run `{package}`: {error}").into(),
        Msg::WebPrintedNoTranscript => "it printed no transcript".into(),
        Msg::WebExited { status } => format!("it exited with {status}").into(),
        Msg::WebCannotRemove { name, error } => format!("cannot remove `{name}`: {error}").into(),
        Msg::WebProbeTaskFailed { error } => format!("probe task failed: {error}").into(),
        Msg::WebPluginhostNotInstalledBuild => "pluginhost is not installed in this build".into(),
        Msg::WebCannotRunPluginhost { error } => format!("cannot run pluginhost: {error}").into(),
        Msg::WebPluginhostExited { status } => format!("pluginhost exited with {status}").into(),
        Msg::WebInvalidPackageName2 { name } => format!("invalid package name: {name}").into(),
        Msg::WebNotInstalled { name } => format!("`{name}` is not installed").into(),
        Msg::WebNoPreviousVersionRollBack { name } => {
            format!("`{name}` has no previous version to roll back to").into()
        }
        Msg::WebCannotMoveAside { current, error } => {
            format!("cannot move {current} aside: {error}").into()
        }
        Msg::WebCannotRestorePreviousVersion { error } => {
            format!("cannot restore the previous version: {error}").into()
        }
        Msg::WebCannotKeepCurrentVersion { error } => {
            format!("cannot keep the current version: {error}").into()
        }
        Msg::WebRollbackTaskFailed { error } => format!("rollback task failed: {error}").into(),
        Msg::WebRemoveTaskFailed { error } => format!("remove task failed: {error}").into(),
        Msg::WebCannotReadBundle { path, error } => {
            format!("cannot read bundle {path}: {error}").into()
        }
        Msg::WebBundleOverSizeLimit => "bundle over the size limit".into(),
        Msg::WebBundlePathLinkNameFilePoints { path } => {
            format!("bundle path {path} is a link: name the file it points at, so the digest and the installed bytes cannot be two different things").into()
        }
        Msg::WebBundlePathNotRegularFile { path } => {
            format!("bundle path {path} is not a regular file").into()
        }
        Msg::WebBundleBytesOverByteLimit { size, max_bundle_bytes } => {
            format!("bundle is {size} bytes, over the {max_bundle_bytes} byte limit").into()
        }
        Msg::WebBundleUrlHttpsDigestTravelsPlaintext { url } => {
            format!("bundle URL must be https: {url} (its digest travels with it, so plaintext is only allowed by an operator decision: `[market] allow_http = true` in config.toml)").into()
        }
        Msg::WebBundleUrlHttps { url } => format!("bundle URL must be https: {url}").into(),
        Msg::WebEitherUrlPathRequired => "either `url` or `path` is required".into(),
        Msg::WebBundleBytesOverByteLimit2 { length, max_bundle_bytes } => {
            format!("bundle is {length} bytes, over the {max_bundle_bytes} byte limit").into()
        }
        Msg::WebCannotCreate3 { root, error } => format!("cannot create {root}: {error}").into(),
        Msg::WebCannotCreateStagingDir { error } => {
            format!("cannot create staging dir: {error}").into()
        }
        Msg::WebCannotReplace { destination, error } => {
            format!("cannot replace {destination}: {error}").into()
        }
        Msg::WebCannotInstall { destination, error } => {
            format!("cannot install into {destination}: {error}").into()
        }
        Msg::WebCannotEncodePythonLinkRegistry { error } => {
            format!("cannot encode python link registry: {error}").into()
        }
        Msg::WebPythonPackagesDirectoryMissingBundle { python_packages } => {
            format!("python_packages directory is missing in the bundle: {python_packages}").into()
        }
        Msg::WebCannotCreate4 { target_root, error } => {
            format!("cannot create {target_root}: {error}").into()
        }
        Msg::WebCannotRead4 { source, error } => format!("cannot read {source}: {error}").into(),
        Msg::WebAlreadyProvidedPackage { name, owner } => {
            format!("`{name}` is already provided by package `{owner}`").into()
        }
        Msg::WebAlreadyExistsPythonPackages { name } => {
            format!("`{name}` already exists in python-packages").into()
        }
        Msg::WebCannotLink { name, error } => format!("cannot link `{name}`: {error}").into(),
        Msg::WebCannotEncodeDataLinkRegistry { error } => {
            format!("cannot encode data link registry: {error}").into()
        }
        Msg::WebInvalidLinkName { name } => format!("invalid link name: {name}").into(),
        Msg::WebLinkTargetMissingBundle { relative, name } => {
            format!("link target is missing in the bundle: {relative} (for `{name}`)").into()
        }
        Msg::WebAlreadyLinkedPackage { name, owner } => {
            format!("`{name}` is already linked by package `{owner}`").into()
        }
        Msg::WebAlreadyExistsProductDirectory { name } => {
            format!("`{name}` already exists in the product directory").into()
        }
        Msg::WebBundleBytesOverByteLimit3 { total, max_bundle_bytes } => {
            format!("bundle is {total} bytes, over the {max_bundle_bytes} byte limit").into()
        }
        Msg::WebReadTaskFailed { error } => format!("read task failed: {error}").into(),
        Msg::WebBundleNotValidTarGz { error } => {
            format!("bundle is not a valid .tar.gz: {error}").into()
        }
        Msg::WebCorruptBundleEntry { error } => format!("corrupt bundle entry: {error}").into(),
        Msg::WebBundleMoreEntriesOverLimit { max_entries } => {
            format!("bundle has more than {max_entries} entries, over the limit").into()
        }
        Msg::WebCorruptBundlePath { error } => format!("corrupt bundle path: {error}").into(),
        Msg::WebBundleEntryEscapesPackageRoot { path } => {
            format!("bundle entry escapes the package root: {path}").into()
        }
        Msg::WebCannotCreate5 { target, error } => {
            format!("cannot create {target}: {error}").into()
        }
        Msg::WebCorruptBundleLink { error } => format!("corrupt bundle link: {error}").into(),
        Msg::WebBundleLinkNoTarget { path } => format!("bundle link {path} has no target").into(),
        Msg::WebBundleEntryRegularFileDirectorySymlink { path } => {
            format!("bundle entry {path} is not a regular file, directory, symlink or hard link").into()
        }
        Msg::WebBundleEntryBytesOverByteLimit { path, declared, max_entry_bytes } => {
            format!("bundle entry {path} is {declared} bytes, over the {max_entry_bytes} byte limit").into()
        }
        Msg::WebBundleUnpacksMoreBytes { max_unpacked_bytes } => {
            format!("bundle unpacks to more than {max_unpacked_bytes} bytes").into()
        }
        Msg::WebCannotReadBundleEntry { error } => {
            format!("cannot read bundle entry: {error}").into()
        }
        Msg::WebBundleEntryUnpacksPastByteLimit { path, cap } => {
            format!("bundle entry {path} unpacks past the {cap} byte limit").into()
        }
        Msg::WebCannotWrite2 { target, error } => format!("cannot write {target}: {error}").into(),
        Msg::WebBundleLinkNoTargetCopy { relative, link } => {
            format!("bundle link {relative} -> {link} has no target to copy").into()
        }
        Msg::WebBundleSymlinkEscapesPackageRoot { relative, link } => {
            format!("bundle symlink escapes the package root: {relative} -> {link}").into()
        }
        Msg::WebCannotCreateSymlink { target, error } => {
            format!("cannot create symlink {target}: {error}").into()
        }
        Msg::WebCannotResolveSymlinkWithoutSymlinkSupport { relative, link } => {
            format!("cannot resolve symlink {relative} -> {link} without symlink support").into()
        }
        Msg::WebCannotResolveSymlinkWithoutSymlinkSupport2 { relative, link, copy_error } => {
            format!("cannot resolve symlink {relative} -> {link} without symlink support: {copy_error}").into()
        }
        Msg::WebBundleHardLinkNoSourcePath { relative } => {
            format!("bundle hard link {relative} has no source path").into()
        }
        Msg::WebBundleHardLinkEscapesPackageRoot { relative, link } => {
            format!("bundle hard link escapes the package root: {relative} -> {link}").into()
        }
        Msg::WebCannotLink2 { target, source, error } => {
            format!("cannot link {target} to {source}: {error}").into()
        }
        Msg::WebCannotLink3 { target, source, copy_error } => {
            format!("cannot link {target} to {source}: {copy_error}").into()
        }
        Msg::WebBundleNoReadablePackageJson { error } => {
            format!("bundle has no readable package.json: {error}").into()
        }
        Msg::WebPackageJsonInvalid { error } => format!("package.json is invalid: {error}").into(),
        Msg::WebCannotSerializePackageJson { error } => {
            format!("cannot serialize package.json: {error}").into()
        }
        Msg::WebPackageNameZaZ0ZaZ0 { name } => {
            format!("package name must be [A-Za-z0-9][A-Za-z0-9._-]*, not end with a dot, and not be a reserved Windows name (CON, PRN, AUX, NUL, COM1-9, LPT1-9), got {name}").into()
        }
        Msg::WebPackageVersionEmpty => "package version is empty".into(),
        Msg::WebInvalidSymbolName { symbol } => format!("invalid symbol name: {symbol}").into(),
        Msg::WebAliasZaZ0ZaZ0End { alias } => {
            format!("alias must be [A-Za-z0-9][A-Za-z0-9._-]*, not end with a dot, and not be a reserved Windows name (CON, PRN, AUX, NUL, COM1-9, LPT1-9), got {alias}").into()
        }
        Msg::WebDataDirSingleDirectoryNameGot { directory } => {
            format!("data dir must be a single directory name, got {directory}").into()
        }
        Msg::WebPythonPackagesRelativePathInsidePackage { python_packages } => {
            format!("python_packages must be a relative path inside the package: {python_packages}").into()
        }
        Msg::WebLinkTargetRelativePathInsidePackage { relative, name } => {
            format!("link target must be a relative path inside the package: {relative} (for `{name}`)").into()
        }
        Msg::WebRequiresPackageNameGot { required } => {
            format!("requires must be a package name, got {required}").into()
        }
        Msg::WebPackageRequiresItself { name } => format!("package {name} requires itself").into(),
        Msg::WebRequiresListsTwice { required } => {
            format!("requires lists {required} twice").into()
        }
        Msg::WebDigestLowercaseHexCharactersGot { path, digest } => {
            format!("digest for {path} must be 64 lowercase hex characters, got {digest}").into()
        }
        Msg::WebDigestPathRelativePackage { path } => {
            format!("digest path must be relative to the package: {path}").into()
        }
        Msg::WebPackagePublishesDigestWhichNotLoad { name, path } => {
            format!("package {name} publishes a digest for {path}, which it does not load").into()
        }
        Msg::WebEntryRelativePathInsidePackage { entry } => {
            format!("entry must be a relative path inside the package: {entry}").into()
        }
        Msg::WebEntryNotExistBundle { entry } => {
            format!("entry does not exist in the bundle: {entry}").into()
        }
        Msg::WebLibraryRelativePathInsidePackage { library } => {
            format!("library must be a relative path inside the package: {library}").into()
        }
        Msg::WebCannotRead5 { library, error } => format!("cannot read {library}: {error}").into(),
        Msg::WebDigestMismatchExpectedGot { library, expected, actual } => {
            format!("{library}: digest mismatch (expected {expected}, got {actual})").into()
        }
        Msg::WebCommandHostItselfProvidesTakenOver { name } => {
            format!("`{name}` is a command the host itself provides and cannot be taken over by a package").into()
        }
        Msg::WebAlreadyProvidedPackage2 { name, holder } => {
            format!("`{name}` is already provided by package `{holder}`").into()
        }
        Msg::WebAlreadyExistsNotLinkCannotTaken { name, bin } => {
            format!("`{name}` already exists in {bin} and is not a link, so it cannot be taken over").into()
        }
        Msg::WebCannotRemove2 { dir, error } => format!("cannot remove {dir}: {error}").into(),
        Msg::WebNoProviderConfiguredTaskCannotStart => {
            "no provider is configured, so the task cannot start a turn".into()
        }
        Msg::WebWorkingDirectoryNotExist { working_dir } => {
            format!("working directory does not exist: {working_dir}").into()
        }
        Msg::WebCannotStartRuntime { error } => format!("the session could not start: {error}").into(),
        Msg::WebMcpNotBecomeReady { error } => format!("MCP did not become ready: {error}").into(),
        Msg::WebCannotSubmitTaskPrompt { error } => {
            format!("cannot submit the task prompt: {error}").into()
        }
        Msg::WebSnapshotUnavailable { message } => {
            format!("snapshot unavailable: {message}").into()
        }
        Msg::WebTurnEnded { reason } => format!("turn ended: {reason}").into(),
        Msg::WebApprovalRequestSDeniedOnePresent { denied } => {
            format!("{denied} approval request(s) denied: no one is present to approve a scheduled run").into()
        }
        Msg::WebSelectSessionFirst => "Select a session first".into(),
        Msg::WebSessionNotFound2 => "Session not found".into(),
        Msg::WebDirectoryExceedsEntries => "Directory exceeds 1000 entries".into(),
        Msg::WebRegularFilesPreviewed => "Only regular files can be previewed".into(),
        Msg::WebPreviewLimitedMib => "Preview is limited to 2 MiB".into(),
        Msg::WebBinaryFileCannotPreviewed => "This binary file cannot be previewed".into(),
        Msg::WebFileTooLargeDownloadBytesLimit { size, download_max_bytes } => {
            format!("File too large to download ({size} bytes, limit {download_max_bytes})").into()
        }
        Msg::WebRegularFilesDownloaded => "Only regular files can be downloaded".into(),
        Msg::WebTerminalLimitReachedPerSessionPer => {
            "Terminal limit reached (4 per session, 16 per daemon)".into()
        }
        Msg::WebTerminalNotFound => "Terminal not found".into(),
        Msg::WebExistingRegularTextFilesEdited => {
            "Only existing regular text files can be edited".into()
        }
        Msg::WebRegularFile => "Not a regular file".into(),
        Msg::WebEditingLimitedMib => "Editing is limited to 2 MiB".into(),
        Msg::WebBinaryFilesCannotEdited => "Binary files cannot be edited".into(),
        Msg::WebGitStdoutUnavailable => "Git stdout unavailable".into(),
        Msg::WebGitStderrUnavailable => "Git stderr unavailable".into(),
        Msg::WebWorkspaceNotGitRepository => "This workspace is not a Git repository".into(),
        Msg::WebTooManyGitFiltersDisableSafely => "Too many Git filters to disable safely".into(),
        Msg::WebMissingAdditions => "Missing additions".into(),
        Msg::WebMissingDeletions => "Missing deletions".into(),
        Msg::WebMissingNumstatPath => "Missing numstat path".into(),
        Msg::WebMissingRenameSource => "Missing rename source".into(),
        Msg::WebMissingRenameDestination => "Missing rename destination".into(),
        Msg::WebInvalidNumstatCount => "Invalid numstat count".into(),
        Msg::WebUnableReadGitLineStatistics => "Unable to read Git line statistics".into(),
        Msg::WebInvalidWorkspaceRelativeGitPath => "Invalid workspace-relative Git path".into(),
        Msg::WebInvalidGitStatusOutput => "Invalid Git status output".into(),
        Msg::WebGitStatusExceedsFiles => "Git status exceeds 1000 files".into(),
        Msg::WebUnableReadGitStatus => "Unable to read Git status".into(),
        Msg::WebUntrackedDiffExceedsSizeLimit => "Untracked diff exceeds its size limit".into(),
        Msg::WebUnableReadGitDiff => "Unable to read Git diff".into(),
        Msg::WebGitActionPathsStayInsideWorkspace => {
            "Git action paths must stay inside the workspace".into()
        }
        Msg::WebSelectLeastOneChangedFile => "Select at least one changed file".into(),
        Msg::WebTooManyFilesOneGitAction => "Too many files in one Git action".into(),
        Msg::WebFilesDiscarded => "Only files can be discarded".into(),
        Msg::WebDiscardingCannotLeaveWorkspace => "Discarding cannot leave the workspace".into(),
        Msg::WebUntrackedSymbolicLinkNotRemovedDiscard => {
            "An untracked symbolic link is not removed by discard".into()
        }
        Msg::WebExistingFilesDiscarded => "Only existing files can be discarded".into(),
        Msg::WebGitChangesChangedDiscardedRefreshPanel => {
            "Git changes have changed or cannot be discarded; refresh the panel".into()
        }
        Msg::WebUnableCheckStagedFiles => "Unable to check the staged files".into(),
        Msg::WebRepositoryStagedFilesOutsideWorkspaceOpen => {
            "The repository has staged files outside this workspace; open the repository root to commit them".into()
        }
        Msg::WebMissingGitStatusPath => "Missing Git status path".into(),
        Msg::WebCommitExceedsFiles => "This commit exceeds 1000 files".into(),
        Msg::WebUnableReadCommit => "Unable to read this commit".into(),
        Msg::WebLiveRuntimeOwnedProcessTuiForce => {
            "live runtime is owned by the in-process TUI; not force-releasing it".into()
        }
        Msg::WebSessionNavigationFailed { error } => {
            format!("session navigation failed: {error}").into()
        }
        Msg::WebSessionNotFoundCatalog { session_id } => {
            format!("session {session_id} not found in catalog").into()
        }
        Msg::WebSessionNotHandedTerminal { session } => {
            format!("session {session} could not be handed to the terminal").into()
        }
        Msg::WebSessionNotFoundCatalog2 { session } => {
            format!("session {session} not found in catalog").into()
        }
        Msg::WebSessionNotFound3 { session_id } => format!("session {session_id} not found").into(),
        Msg::WebMcpReadinessWaitFailed { error } => {
            format!("MCP readiness wait failed: {error}").into()
        }
        Msg::WebLiveHubJoinFailed { error } => format!("live hub join failed: {error}").into(),
        Msg::WebFailedUnbindPreviousLiveRuntime { error } => {
            format!("failed to unbind previous live runtime: {error}").into()
        }
        Msg::WebFailedSetLiveMode { error } => format!("failed to set live mode: {error}").into(),
        Msg::WebLiveHubBindFailed { error } => format!("live hub bind failed: {error}").into(),
        Msg::WebHistoryChangedReopenSessionRefreshHistory => {
            "History changed; reopen the session to refresh its history".into()
        }
        Msg::WebSessionBusy => "session busy".into(),
        Msg::WebLogoutFailed { error } => format!("Logout failed: {error}").into(),
        Msg::WebCodingplanSetupFailed { error } => {
            format!("CodingPlan setup failed: {error}").into()
        }
        Msg::WebCodingplanSetupTaskFailed { error } => {
            format!("CodingPlan setup task failed: {error}").into()
        }
        Msg::WebFailedWriteCodingplanSyncMarker { error } => {
            format!("Failed to write CodingPlan sync marker: {error}").into()
        }
        Msg::WebCodingplanAutoSyncFailed { error } => {
            format!("CodingPlan auto-sync failed: {error}").into()
        }
        Msg::WebInvalidMcpServerList => "Invalid MCP server list".into(),
        Msg::WebLiveSessionRequired => "Live session required".into(),
        Msg::WebRuntimeUnavailable { message } => format!("the session is not responding: {message}").into(),
        Msg::WebChatSessionBecameActiveWhileTurn { session_id } => {
            format!("chat session {session_id} became active while this turn started").into()
        }
        Msg::WebChatOperationNoLongerActive => "chat operation is no longer active".into(),
        Msg::WebSecurityStartingUnauthenticatedAuthFullAgent { bound, allow_remote_no_auth_env } => {
            format!("⚠ SECURITY: starting UNAUTHENTICATED (--no-auth) on {bound} — the full agent-control / filesystem / config API is reachable with NO auth. {allow_remote_no_auth_env} is set, so this is allowed; ensure real network isolation (K8s NetworkPolicy / private network), else anyone who can reach this port can read/write files, steal API keys, and run tasks as you.").into()
        }
        Msg::WebSessionCatalogCoordinatorClosed { error } => {
            format!("session catalog coordinator closed: {error}").into()
        }
        Msg::WebSessionCatalogTaskFailed { error } => {
            format!("session catalog task failed: {error}").into()
        }
        Msg::WebDirectoryNotExist { resolved } => {
            format!("Directory does not exist: {resolved}").into()
        }
        Msg::WebChanged { new_path } => format!("Changed to {new_path}").into(),
        Msg::WebFailedListProjects { error } => format!("Failed to list projects: {error}").into(),
        Msg::WebFailedUpdateWorkspace { error } => {
            format!("Failed to update workspace: {error}").into()
        }
        Msg::WebFailedListSessions { error } => format!("Failed to list sessions: {error}").into(),
        Msg::WebSessionQueryAmbiguousAcrossLocations { query, count, places } => {
            format!("session query {query} is ambiguous across {count} locations: {places}").into()
        }
        Msg::WebFailedResolveSession { error } => {
            format!("Failed to resolve session: {error}").into()
        }
        Msg::WebFailedReadSessionActivity { error } => {
            format!("Failed to read session activity: {error}").into()
        }
        Msg::WebFailedLoadSession { error } => format!("Failed to load session: {error}").into(),
        Msg::WebSelectOneNonemptyCallIdSelect => {
            "Select one nonempty call ID or select turns".into()
        }
        Msg::WebUseTurnIdTurnIdsBoth => "Use turn_id or turn_ids, not both".into(),
        Msg::WebSelectBetweenOneSixTurns => "Select between one and six turns".into(),
        Msg::WebTranscriptUnavailable { error } => {
            format!("transcript unavailable: {error}").into()
        }
        Msg::WebTranscriptTaskFailed { error } => format!("transcript task failed: {error}").into(),
        Msg::WebSessionDisplayTranscriptTimestampsUnavailable { session_id, error } => {
            format!("[session-display] transcript timestamps unavailable for {session_id}: {error}").into()
        }
        Msg::WebPresentationReferencesMissingTurnId { turn_id } => {
            format!("presentation references missing turn id {turn_id}").into()
        }
        Msg::WebFailedCreateWorkingDirectory { working_dir, error } => {
            format!("Failed to create working directory {working_dir}: {error}").into()
        }
        Msg::WebFailedCreateSession { error } => {
            format!("Failed to create session: {error}").into()
        }
        Msg::WebFailedSaveSession { error } => format!("Failed to save session: {error}").into(),
        Msg::WebSessionCreatedLiveSwitchFailed { error } => format!("The session was created, but could not be opened: {error}").into(),
        Msg::WebUnsupportedMessageRole { role } => {
            format!("Unsupported message role: {role}").into()
        }
        Msg::WebFailedSearchSessions { error } => {
            format!("Failed to search sessions: {error}").into()
        }
        Msg::WebSessionDeletedSuccessfully { id } => {
            format!("Session {id} deleted successfully").into()
        }
        Msg::WebSessionRenamed { id, name } => format!("Session {id} renamed to '{name}'").into(),
        Msg::WebFailedRenameSession { error } => {
            format!("Failed to rename session: {error}").into()
        }
        Msg::WebNoModelSelected => {
            "No model is set up yet. Sign in or add a provider first.".into()
        },
        Msg::WebProviderNotFound7 { selection } => {
            format!("Provider '{selection}' not found").into()
        }
        Msg::WebFailedCreateIsolatedWorkspaceDir { error } => {
            format!("failed to create isolated workspace dir: {error}").into()
        }
        Msg::WebFailedCreateSession2 { error } => {
            format!("failed to create session: {error}").into()
        }
        Msg::WebFailedSaveSession2 { error } => format!("failed to save session: {error}").into(),
        Msg::WebSessionNotResolved { session_id_str, error } => {
            format!("session {session_id_str} could not be resolved: {error}").into()
        }
        Msg::WebSessionNotFoundProjectBucket { session_id_str, project_bucket } => {
            format!("session {session_id_str} not found in project bucket {project_bucket}").into()
        }
        Msg::WebSessionResolvedBucketNotLoaded { id, project_hash } => {
            format!("session {id} resolved to bucket {project_hash} but could not be loaded").into()
        }
        Msg::WebWarningFailedSaveNativeSessionAfter { error } => {
            format!("Warning: Failed to save native session after early stop: {error}").into()
        }
        Msg::WebChatSessionStopped { session_id } => {
            format!("Chat session {session_id} stopped").into()
        }
        Msg::WebChatSessionNotRunning { session_id } => {
            format!("Chat session {session_id} was not running").into()
        }
        Msg::WebNoPortsAttempted => "no ports attempted".into(),
        Msg::WebNoFreePortAfterMostAttempts { max_tries, host, start_port } => {
            format!("no free port after at most {max_tries} attempts from {host}:{start_port}").into()
        }
        Msg::WebFailedBindSystemAssignedPort { error } => {
            format!("failed to bind a system-assigned port: {error}").into()
        }
        Msg::WebWebuiServerError { error } => format!("webui server error: {error}").into(),
        Msg::WebAppServerError { error } => format!("app server error: {error}").into(),
        Msg::WebRefusingBrowseFolderPickerWorksYour { what } => {
            format!("refusing to browse {what}: the folder picker works on your files").into()
        }
        Msg::WebCannotResolveSessionWorkingDirectory { error } => {
            format!("cannot resolve session working directory: {error}").into()
        }
        Msg::WebCannotOpenFile { error } => format!("cannot open file: {error}").into(),
        Msg::WebFileResolutionTaskFailed { error } => {
            format!("file resolution task failed: {error}").into()
        }
        Msg::WebRefusingCreateFolderUnder { what } => {
            format!("refusing to create a folder under {what}").into()
        }
        Msg::WebCannotCreateParentFolderNotExist { dir } => {
            format!("cannot create {dir}: its parent folder does not exist").into()
        }
        Msg::WebFatalFailedBind { addr, error } => {
            format!("Fatal: failed to bind to {addr}: {error}").into()
        }
        Msg::WebSshAutomaticKeyLoadingFailedUse => {
            "SSH automatic key loading failed. Use `atomcode git-auth unlock` in the daemon's environment to diagnose; no interactive fallback was attempted.".into()
        }
        Msg::WebWarningBindingNonLoopbackAddressDaemon { host } => {
            format!("Warning: binding to non-loopback address '{host}'. The daemon exposes sensitive endpoints (chat, file-edit, tool-execution). Ensure the network is trusted or use a reverse proxy with authentication.").into()
        }
        Msg::WebGetHealthHealthCheck => {
            "  GET    /health                        - Health check".into()
        }
        Msg::WebGetProjectGetCurrentWorkingDirectory => {
            "  GET    /project                        - Get current working directory".into()
        }
        Msg::WebPostCdChangeWorkingDirectoryLike => {
            "  POST   /cd                             - Change working directory (like /cd command)".into()
        }
        Msg::WebGetProjectsListHistoricalProjects => {
            "  GET    /projects                       - List historical projects".into()
        }
        Msg::WebGetProjectsHashSessionsListSessions => {
            "  GET    /projects/:hash/sessions        - List sessions in a project".into()
        }
        Msg::WebGetProjectsHashSessionsIdGet => {
            "  GET    /projects/:hash/sessions/:id    - Get session detail".into()
        }
        Msg::WebPostProjectsHashSessionsIdRepair => {
            "  POST   /projects/:hash/sessions/:id/repair - Inspect or repair a session".into()
        }
        Msg::WebGetSessionsListAllSessionsCross => {
            "  GET    /sessions                       - List all sessions (cross-project)".into()
        }
        Msg::WebGetSessionsSearchQKeywordSearch => {
            "  GET    /sessions/search?q=<keyword>    - Search sessions by name".into()
        }
        Msg::WebGetModelsListAvailableModels => {
            "  GET    /models                         - List available models".into()
        }
        Msg::WebPostChatStreamChatResponseSse => {
            "  POST   /chat                           - Stream chat response (SSE)".into()
        }
        Msg::WebGetConfigGetSanitizedConfig => {
            "  GET    /config                         - Get sanitized config".into()
        }
        Msg::WebPostConfigReloadReloadConfigDisk => {
            "  POST   /config/reload                  - Reload config from disk".into()
        }
        Msg::WebGetProvidersListProviders => {
            "  GET    /providers                      - List providers".into()
        }
        Msg::WebPostProvidersCreateReplaceProvider => {
            "  POST   /providers                      - Create/replace provider".into()
        }
        Msg::WebPatchProvidersNamePartiallyUpdateProvider => {
            "  PATCH  /providers/:name                - Partially update provider".into()
        }
        Msg::WebDeleteProvidersNameDeleteProvider => {
            "  DELETE /providers/:name                - Delete provider".into()
        }
        Msg::WebPostProvidersNameDefaultSetDefault => {
            "  POST   /providers/:name/default        - Set default provider".into()
        }
        Msg::WebPatchProvidersNameThinkingUpdateThinking => {
            "  PATCH  /providers/:name/thinking       - Update thinking settings".into()
        }
        Msg::WebGetSkillsListUserInvocableSkills => {
            "  GET    /skills                         - List user-invocable skills".into()
        }
        Msg::WebGetAuthStatusAuthStatus => {
            "  GET    /auth/status                    - Auth status".into()
        }
        Msg::WebPostAuthLoginStartStartOauth => {
            "  POST   /auth/login/start               - Start OAuth login".into()
        }
        Msg::WebPostAuthLoginLoginIdPoll => {
            "  POST   /auth/login/:login_id/poll      - Poll login session".into()
        }
        Msg::WebDeleteAuthLoginLoginIdCancel => {
            "  DELETE /auth/login/:login_id           - Cancel login session".into()
        }
        Msg::WebPostCodingplanSetupRunCodingplanSetup => {
            "  POST   /codingplan/setup               - Run CodingPlan setup".into()
        }
        Msg::WebGetCodingplanUsageSummaryCodingplanQuota => {
            "  GET    /codingplan/usage/summary       - CodingPlan quota summary".into()
        }
        Msg::WebGetCodingplanUsageDailyCodingplanDaily => {
            "  GET    /codingplan/usage/daily         - CodingPlan daily usage".into()
        }
        Msg::WebChangeDirectoryBody => "\nChange directory body:".into(),
        Msg::WebPathPathProjectPathGoBack => {
            "  {\"path\": \"/path/to/project\"}  or {\"path\": \"-\"} to go back".into()
        }
        Msg::WebChatRequestBody => "\nChat request body:".into(),
        Msg::WebMessageYourQuestionProviderOptional => {
            "  {\"message\": \"your question\", \"provider\": \"optional\"}".into()
        }
        Msg::WebFailedPublishPrivateDaemonTokenIde { path } => {
            format!("Failed to publish the private daemon token at {path}. IDE clients require this file. Check the directory permissions and use a filesystem that supports Windows ACLs").into()
        }
        Msg::WebDiscoveryRootNotDirectory { root } => {
            format!("discovery root is not a directory: {root}").into()
        }
        Msg::WebMissingSkillhubData => "Missing SkillHub data".into(),
        Msg::WebInvalidSkillhubCatalog => "Invalid SkillHub catalog".into(),
        Msg::WebInvalidName => "Invalid name".into(),
        Msg::WebPluginHome => "No plugin home".into(),
        Msg::WebIndexHtmlAtomcodeWebuiDistBuild { dir } => {
            format!("No index.html in {dir} (ATOMCODE_WEBUI_DIST).\nBuild the frontend into that directory, or unset the variable to use the embedded page.\n").into()
        }

        // ── errors and notices of MCP, plugins, hooks, skills and saved sessions ──
        Msg::CapHooksInspectionFailed { error } => {
            format!("hooks inspection failed: {error}").into()
        }
        Msg::CapHookConfigurationChangedSelectionFoundReopen => {
            "hook configuration changed or selection not found; reopen /hooks".into()
        }
        Msg::CapUnknownHooksAction => "unknown hooks action".into(),
        Msg::CapDisabledUnknownEventUnauthorizedProjectHooks => {
            "disabled, unknown-event or unauthorized project hooks cannot be tested".into()
        }
        Msg::CapPluginHookNeedsBashInstallGit => {
            "this plugin hook needs bash; install Git for Windows (WSL cannot run it)".into()
        }
        Msg::CapPluginInterpreterFoundAbsolutePathDirectory => {
            "plugin interpreter was not found in an absolute PATH directory".into()
        }
        Msg::CapPluginContentCannotVerified { error } => {
            format!("plugin content cannot be verified: {error}").into()
        }
        Msg::CapPluginContentChangedSinceAuthorizationReload => {
            "plugin content changed since authorization; reload and re-trust the plugin".into()
        }
        Msg::CapPluginHooksRequireScriptEntryPoint => {
            "plugin hooks require a script entry point; shell expressions are not allowed".into()
        }
        Msg::CapUnclosedQuotePluginHook => "unclosed quote in plugin hook".into(),
        Msg::CapEmptyPluginHookCommand => "empty plugin hook command".into(),
        Msg::CapPluginHookArgumentsCannotContainNul => {
            "plugin hook arguments cannot contain NUL".into()
        }
        Msg::CapPluginHookInterpreterRequiresScript => {
            "plugin hook interpreter requires a script".into()
        }
        Msg::CapPluginHookScriptRelativePluginDirectory => {
            "plugin hook script must be relative to its plugin directory".into()
        }
        Msg::CapPluginHookScriptEscapesPluginDirectory => {
            "plugin hook script escapes its plugin directory or is not a file".into()
        }
        Msg::CapPluginHookEntryPointsResideGit => {
            "plugin hook entry points cannot reside in Git metadata outside the trusted bundle".into()
        }
        Msg::CapPluginBatchHooksRequireSupportedScript => {
            "plugin batch hooks require a supported script interpreter".into()
        }
        Msg::CapPluginVerificationFailed { error } => {
            format!("plugin verification failed: {error}").into()
        }
        Msg::CapPluginVerificationTimedOutHookExecuted => {
            "plugin verification timed out; hook was not executed".into()
        }
        Msg::CapPluginHookRejected { reason } => format!("plugin hook rejected: {reason}").into(),
        Msg::CapRequireApprovalHookRequiresEnabledCatch { path, status } => {
            format!("--require-approval-hook requires an enabled catch-all PreToolUse hook with required_approval in {path} ({status})").into()
        }
        Msg::CapFailedRead { hosted_user_config } => {
            format!("Failed to read {hosted_user_config}").into()
        }
        Msg::CapMcpServerNameNotEmpty => "MCP server name must not be empty".into(),
        Msg::CapMcpServerNotDefined { server_key, hosted_user_config } => {
            format!("MCP server '{server_key}' is not defined in {hosted_user_config}").into()
        }
        Msg::CapDriverSuppliedMcpServerConfigFile => {
            "a driver-supplied MCP server has no config file to edit".into()
        }
        Msg::CapFailedWriteMcpConfig { path } => {
            format!("Failed to write MCP config to {path}").into()
        }
        Msg::CapMcpConfigRootJsonObject => "MCP config root must be a JSON object".into(),
        Msg::CapMcpServerNotDefined2 { server_key, origin } => {
            format!("MCP server '{server_key}' is not defined in {origin}").into()
        }
        Msg::CapMcpServerEntryNotObject { server_key } => {
            format!("MCP server '{server_key}' entry is not an object").into()
        }
        Msg::CapFailedSerializeMcpConfig => "Failed to serialize MCP config".into(),
        Msg::CapFailedReadMcpConfig { path } => {
            format!("Failed to read MCP config from {path}").into()
        }
        Msg::CapContainsCommentsRewritingDeleteThemEdit { origin } => {
            format!("{origin} contains comments, and rewriting it would delete them. Edit the file by hand, or remove the comments and retry.").into()
        }
        Msg::CapFailedParseMcpConfigJson { origin } => {
            format!("Failed to parse MCP config JSON from {origin}").into()
        }
        Msg::CapFailedParseMcpConfig { origin } => {
            format!("Failed to parse MCP config from {origin}").into()
        }
        Msg::CapMcpServerEitherCommandStdioUrl { name } => {
            format!("MCP server '{name}' must have either 'command' (stdio) or 'url' (http)").into()
        }
        Msg::CapMcpServerUnsupportedAuthType { name, value } => {
            format!("MCP server '{name}' has unsupported auth.type '{value}'").into()
        }
        Msg::CapServerNameHttpsUrlRequired => "a server name and an HTTPS URL are required".into(),
        Msg::CapJsonObject { key } => format!("{key} must be a JSON object").into(),
        Msg::CapMcpServerAlreadyExistsConfigurationPreserved { name } => {
            format!("MCP server '{name}' already exists; its configuration was preserved").into()
        }
        Msg::CapCommandNotEmpty => "command must not be empty".into(),
        Msg::CapExpectedHttpSMcpUrl => "Expected an HTTP(S) MCP URL".into(),
        Msg::CapExpectedHttpSMcpUrlWithout => {
            "Expected an HTTP(S) MCP URL without embedded credentials".into()
        }
        Msg::CapRefusingReplaceSymlinkedMcpConfig => {
            "Refusing to replace a symlinked MCP config".into()
        }
        Msg::CapFailedConfigureHttpMcpServer { path } => {
            format!("Failed to configure HTTP MCP server in {path}").into()
        }
        Msg::CapUrlNotEmpty => "url must not be empty".into(),
        Msg::CapProviderNotEmpty => "provider must not be empty".into(),
        Msg::CapNotObject { key } => format!("{key} is not an object").into(),
        Msg::CapMcpServerNotDefined3 { server, origin } => {
            format!("MCP server '{server}' is not defined in {origin}").into()
        }
        Msg::CapServerEntryNotObject { server } => {
            format!("server '{server}' entry is not an object").into()
        }
        Msg::CapAutoapproveNotArray => "autoApprove is not an array".into(),
        Msg::CapFailedBuildMcpOauthHttpClient => "failed to build MCP OAuth HTTP client".into(),
        Msg::CapFailedRead2 { hosted_tokens } => format!("Failed to read {hosted_tokens}").into(),
        Msg::CapFailedRead3 { path } => format!("Failed to read {path}").into(),
        Msg::CapInvalid { path } => format!("Invalid {path}").into(),
        Msg::CapFailedOpenLock { path } => format!("Failed to open the lock of {path}").into(),
        Msg::CapFailedLock { path } => format!("Failed to lock {path}").into(),
        Msg::CapFailedWrite { path } => format!("Failed to write {path}").into(),
        Msg::CapFailedSerializeMcpAuth => "Failed to serialize MCP auth".into(),
        Msg::CapMcpServerOauthTokenExpiredRefresh { server_name } => {
            format!("MCP server {server_name} OAuth token is expired and has no refresh token").into()
        }
        Msg::CapMcpServerOauthTokenExpiredSaved { server_name } => {
            format!("MCP server {server_name} OAuth token is expired and has no saved token endpoint").into()
        }
        Msg::CapMcpServerOauthTokenExpiredSaved2 { server_name } => {
            format!("MCP server {server_name} OAuth token is expired and has no saved client id").into()
        }
        Msg::CapFailedRefreshMcpOauthToken => "Failed to refresh MCP OAuth token".into(),
        Msg::CapMcpOauthRefreshFailedHttp { status } => {
            format!("MCP OAuth refresh failed: HTTP {status}").into()
        }
        Msg::CapFailedParseMcpOauthRefreshResponse => {
            "Failed to parse MCP OAuth refresh response".into()
        }
        Msg::CapMcpServerHttpUseOauthAuth { name } => {
            format!("MCP server '{name}' is HTTP but does not use OAuth auth").into()
        }
        Msg::CapMcpServerUsesStdioOauthLogin { name } => {
            format!("MCP server '{name}' uses stdio; OAuth login only applies to HTTP MCP servers").into()
        }
        Msg::CapInvalidOauthAuthorizationEndpoint => "Invalid OAuth authorization endpoint".into(),
        Msg::CapOauthStateMismatch => "OAuth state mismatch".into(),
        Msg::CapFailedExchangeMcpOauthCode => "Failed to exchange MCP OAuth code".into(),
        Msg::CapMcpOauthTokenExchangeFailedHttp { status } => {
            format!("MCP OAuth token exchange failed: HTTP {status}").into()
        }
        Msg::CapFailedParseMcpOauthTokenResponse => {
            "Failed to parse MCP OAuth token response".into()
        }
        Msg::CapGithubOauthClientIdRequired => "GitHub OAuth client id is required".into(),
        Msg::CapGithubMcpOauthBringYourOwn { server_name } => {
            format!("GitHub MCP OAuth (the bring-your-own GitHub OAuth App flow) requires --client-secret-env or auth.client_secret_env in mcp.json.\nIf '{server_name}' is a standard remote MCP server (most are), you probably don't need this flow at all: drop --provider/--client-id (and the `provider`/`client_id` fields in mcp.json) and run `atomcode mcp login {server_name}` — it auto-discovers OAuth (RFC 9728/8414) and registers a client dynamically (RFC 7591), no client secret needed.").into()
        }
        Msg::CapGithubMcpOauthClientSecretEnvironment { client_secret_env } => {
            format!("GitHub MCP OAuth client secret environment variable {client_secret_env} is not set").into()
        }
        Msg::CapFailedExchangeGithubOauthCode => "Failed to exchange GitHub OAuth code".into(),
        Msg::CapGithubOauthTokenExchangeFailedHttp { status } => {
            format!("GitHub OAuth token exchange failed: HTTP {status}").into()
        }
        Msg::CapFailedParseGithubOauthTokenResponse => {
            "Failed to parse GitHub OAuth token response".into()
        }
        Msg::CapMcpOauthRequestFailed { what, url } => {
            format!("MCP OAuth {what} request failed for {url}").into()
        }
        Msg::CapReachNetworkLooksUnreachableHereHost { host } => {
            format!("Could not reach {host}: the network looks unreachable from here, or this host needs a proxy (set HTTPS_PROXY, or ATOMCODE_PROXY_MODE=no_proxy to stop using one)").into()
        }
        Msg::CapMcpOauthNoUrlCandidateTry { what } => {
            format!("MCP OAuth: no {what} URL candidate to try").into()
        }
        Msg::CapMcpOauthResourceMetadataAuthorizationServers => {
            "MCP OAuth resource metadata has no authorization_servers".into()
        }
        Msg::CapAddClientId { register, name, user_dir, entry } => {
            format!("{register}\nThen add its client id to \"{name}\" in {user_dir}:\n{entry}").into()
        }
        Msg::CapAddClientIdMcpJsonProject { register, name, entry } => {
            format!("{register}\nThen add its client id to \"{name}\" in .mcp.json at the project root:\n{entry}").into()
        }
        Msg::CapSuppliedClientStartedSessionReadFile { name } => {
            format!("\"{name}\" was supplied by the client that started this session, not read from a file: that client has to include a pre-registered auth.client_id for it.").into()
        }
        Msg::CapMcpOauthNeedsPreRegisteredClient { name, user_dir } => {
            format!("MCP OAuth for \"{name}\" needs a pre-registered client_id: its authorization server does not support dynamic client registration (RFC 7591).\n{user_dir}").into()
        }
        Msg::CapFailedDynamicallyRegisterMcpOauthClient => {
            "Failed to dynamically register MCP OAuth client".into()
        }
        Msg::CapMcpOauthDynamicClientRegistrationFailed { name, status, user_dir, body } => {
            format!("MCP OAuth dynamic client registration for \"{name}\" failed: HTTP {status} — the authorization server rejected the request.\n{user_dir}\nResponse: {body}").into()
        }
        Msg::CapMcpOauthDynamicClientRegistrationFailed2 { status, body } => {
            format!("MCP OAuth dynamic client registration failed: HTTP {status}\nResponse: {body}").into()
        }
        Msg::CapFailedParseMcpOauthDynamicClient => {
            "Failed to parse MCP OAuth dynamic client registration response".into()
        }
        Msg::CapFailedBindLocalOauthCallbackListener => {
            "Failed to bind local OAuth callback listener".into()
        }
        Msg::CapFailedAcceptOauthCallback => "Failed to accept OAuth callback".into(),
        Msg::CapFailedPollOauthCallbackListener => {
            "Failed to poll the OAuth callback listener".into()
        }
        Msg::CapFailedReadOauthCallback => "Failed to read OAuth callback".into(),
        Msg::CapMcpOauthLoginCancelledBeforeBrowser => {
            "MCP OAuth login was cancelled before the browser came back".into()
        }
        Msg::CapMcpOauthLoginTimedOutAfter { seconds } => {
            format!("MCP OAuth login timed out after {seconds}s waiting for the browser").into()
        }
        Msg::CapInvalidOauthCallbackRequest => "Invalid OAuth callback request".into(),
        Msg::CapInvalidOauthCallbackUrl => "Invalid OAuth callback URL".into(),
        Msg::CapOauthCallbackNotIncludeCode => "OAuth callback did not include code".into(),
        Msg::CapOauthCallbackNotIncludeState => "OAuth callback did not include state".into(),
        Msg::CapAndroidOpenAuthorizationUrlShownAbove => {
            "Android: open the authorization URL shown above in a browser".into()
        }
        Msg::CapNotOpenBrowserShellexecutewReturned { result } => {
            format!("could not open the browser: ShellExecuteW returned {result}").into()
        }
        Msg::CapMcpFailedLoadConfig { error } => {
            format!("[mcp] Failed to load config: {error}").into()
        }
        Msg::CapMcpWithheldUntrustedProjectServer { name } => {
            format!("[mcp] withheld untrusted project server: {name}").into()
        }
        Msg::CapMcpFailedConnectServer { error } => {
            format!("[mcp] Failed to connect server: {error}").into()
        }
        Msg::CapMcpRegistryShutDown => "MCP registry is shut down".into(),
        Msg::CapMcpServerInitializeTimedOut { name } => {
            format!("MCP server '{name}' initialize timed out").into()
        }
        Msg::CapChangedToolListNotRead { error } => {
            format!("the changed tool list could not be read: {error}").into()
        }
        Msg::CapToolsListFailed { error } => format!("tools/list failed: {error}").into(),
        Msg::CapMcpFailedListTools { server_name, error } => {
            format!("[mcp] Failed to list tools from {server_name}: {error}").into()
        }
        Msg::CapMcpServerRequiresOauthRunAtomcode { server_name } => {
            format!("MCP server {server_name} requires OAuth; run `atomcode mcp login {server_name}` or `/mcp login {server_name}`").into()
        }
        Msg::CapNotRefreshLoginMcpServer { server, error } => {
            format!("could not refresh the login of MCP server {server}: {error}").into()
        }
        Msg::CapMcpServerOauthTokenExpiredRun { server, error } => {
            format!("MCP server {server} OAuth token is expired; run `atomcode mcp login {server}` ({error})").into()
        }
        Msg::CapFailedSpawnMcpServer { command } => {
            format!("Failed to spawn MCP server: {command}").into()
        }
        Msg::CapMcpServerExitedWhileStarting { status } => {
            format!("MCP server exited while starting ({status})").into()
        }
        Msg::CapAutoInstalledPluginMarketplaceCommit { mp_name, git_commit } => {
            format!("✓ Auto-installed plugin marketplace `{mp_name}` (commit {git_commit}).").into()
        }
        Msg::CapMarketplaceInstalledYetRunPluginMarketplace { url, error } => {
            format!("marketplace `{url}` not installed yet — run `/plugin marketplace add {url}` when ready. Cause: {error}").into()
        }
        Msg::CapInstalledPluginMarketplace { plugin, marketplace, mp_name } => {
            format!("  ✓ Installed plugin `{plugin}@{marketplace}` from marketplace `{mp_name}`.").into()
        }
        Msg::CapAutoInstallPluginFailed { plugin, mp_name, error } => {
            format!("auto-install of plugin `{plugin}@{mp_name}` failed: {error}").into()
        }
        Msg::CapNotEnumerateMarketplacesAutoUpdate { error } => {
            format!("could not enumerate marketplaces for auto-update: {error}").into()
        }
        Msg::CapUpdatedMarketplace { name, git_commit, git_commit2 } => {
            format!("✓ Updated marketplace `{name}` ({git_commit} → {git_commit2}).").into()
        }
        Msg::CapAutoUpdateMarketplaceFailed { name, error } => {
            format!("⚠ auto-update of marketplace `{name}` failed: {error}").into()
        }
        Msg::CapAutoUpdateMarketplaceFailed2 { name, reason } => {
            format!("auto-update of marketplace `{name}` failed: {reason}").into()
        }
        Msg::CapAutoUpdateSkippedMarketplacesSeeLog { failures, names, first_reason } => {
            format!("auto-update skipped for {failures} marketplaces ({names}) — {first_reason} (see log for details)").into()
        }
        Msg::CapUsePluginRelativeScriptPythonPython { event, command, error } => {
            format!("{event}: {command}: {error}; use a plugin-relative script with python/python3/node/sh/bash").into()
        }
        Msg::CapPluginPathsUtf => "plugin paths must be UTF-8".into(),
        Msg::CapPluginDirectoryCannotRead => "plugin directory cannot be read".into(),
        Msg::CapPluginHomeNotConfigured => "plugin home not configured".into(),
        Msg::CapSerializeTrustMap => "serialize trust map".into(),
        Msg::CapWriteTrustStore => "write trust store".into(),
        Msg::CapNoPluginHome => "no plugin home".into(),
        Msg::CapPluginInstallDirAlreadyExistsRegistered { target_abs } => {
            format!("plugin install dir already exists and is registered: {target_abs}").into()
        }
        Msg::CapFailedRemoveStaleInstallDir { target_abs } => {
            format!("failed to remove stale install dir {target_abs}").into()
        }
        Msg::CapClone { url } => format!("clone {url}").into(),
        Msg::CapGitSubdirClone { url, path } => format!("git-subdir clone {url} ({path})").into(),
        Msg::CapCopy { src } => format!("copy {src}").into(),
        Msg::CapGitSubdirSourceEmptyPath => "git-subdir source has empty path".into(),
        Msg::CapGitSubdirClone2 => "git-subdir clone".into(),
        Msg::CapSpawnGitSparseCheckout => "spawn git sparse-checkout".into(),
        Msg::CapGitSparseCheckoutFailed { stderr } => {
            format!("git sparse-checkout failed: {stderr}").into()
        }
        Msg::CapSpawnGitCheckoutGitSubdir => "spawn git checkout (git-subdir)".into(),
        Msg::CapGitCheckoutFailed { stderr } => format!("git checkout failed: {stderr}").into(),
        Msg::CapGitSubdirPathNotFoundRepo { sub, clone_url } => {
            format!("git-subdir path `{sub}` not found in repo {clone_url}").into()
        }
        Msg::CapGithubRepoOwnerNameFormGot { repo } => {
            format!("github repo must be in `owner/name` form, got `{repo}`").into()
        }
        Msg::CapGithubRepoContainsDisallowedCharacters { repo } => {
            format!("github repo `{repo}` contains disallowed characters").into()
        }
        Msg::CapGithubRepoSegmentNotStart { repo } => {
            format!("github repo `{repo}` segment must not start with '-'").into()
        }
        Msg::CapNoHomeDirExpand => "no home dir to expand `~`".into(),
        Msg::CapLocalPluginSourceNotExist { expanded } => {
            format!("local plugin source does not exist: {expanded}").into()
        }
        Msg::CapInvalidPluginCopyDestination => "invalid plugin copy destination".into(),
        Msg::CapSymbolicLinksNotSupportedPluginCopies { src } => {
            format!("symbolic links are not supported in plugin copies: {src}").into()
        }
        Msg::CapPluginCopySourceNotDirectory { src } => {
            format!("plugin copy source is not a directory: {src}").into()
        }
        Msg::CapPluginCopySourceDestinationOverlap { src, dst } => {
            format!("plugin copy source and destination overlap: {src} -> {dst}").into()
        }
        Msg::CapPluginCopyDestinationAlreadyExists { dst } => {
            format!("plugin copy destination already exists: {dst}").into()
        }
        Msg::CapPluginCopyDestinationNoParent => "plugin copy destination has no parent".into(),
        Msg::CapSymbolicLinksNotSupportedPluginCopies2 { from } => {
            format!("symbolic links are not supported in plugin copies: {from}").into()
        }
        Msg::CapUnsupportedFileTypePluginCopy { from } => {
            format!("unsupported file type in plugin copy: {from}").into()
        }
        Msg::CapActivatePluginCopy { dst } => format!("activate plugin copy {dst}").into(),
        Msg::CapSpawnGitCheckout => "spawn git checkout".into(),
        Msg::CapGitCheckoutFailed2 { rev, stderr } => {
            format!("git checkout {rev} failed: {stderr}").into()
        }
        Msg::CapPluginSourcePathContainsDisallowedComponents { source } => {
            format!("plugin source path '{source}' contains disallowed components").into()
        }
        Msg::CapMarketplaceNotRegistered { marketplace } => {
            format!("marketplace `{marketplace}` not registered").into()
        }
        Msg::CapPluginNotFoundMarketplace { plugin, marketplace } => {
            format!("plugin `{plugin}` not found in marketplace `{marketplace}`").into()
        }
        Msg::CapMarketplaceCloneMissingRunPluginUpdate { marketplace } => {
            format!("marketplace `{marketplace}` clone is missing — run `/plugin update {marketplace}` to restore it").into()
        }
        Msg::CapPluginMissingManifest { plugin } => {
            format!("plugin `{plugin}` missing from manifest").into()
        }
        Msg::CapPluginNameSanitizedEmptyString { plugin } => {
            format!("plugin name `{plugin}` sanitized to empty string").into()
        }
        Msg::CapPluginUsesUnsupportedSourceTypeInstalled { plugin, raw } => {
            format!("plugin `{plugin}` uses an unsupported source type and cannot be installed by this build: {raw}").into()
        }
        Msg::CapCannotDetermineCurrentWorkingDirectory => {
            "cannot determine current working directory".into()
        }
        Msg::CapNoProjectPluginsRootScope { scope } => {
            format!("no project plugins root for scope {scope}").into()
        }
        Msg::CapPluginSourceDirectoryNotExist { source_abs } => {
            format!("plugin source directory does not exist: {source_abs}").into()
        }
        Msg::CapNoProjectStateFileScope { scope } => {
            format!("no project state file for scope {scope}").into()
        }
        Msg::CapPluginAlreadyInstalledProject { dest_abs } => {
            format!("plugin already installed in project at {dest_abs}").into()
        }
        Msg::CapFailedRemoveStaleProjectInstallDir { dest_abs } => {
            format!("failed to remove stale project install dir {dest_abs}").into()
        }
        Msg::CapCopyPluginProjectDir { dest_abs } => {
            format!("copy plugin to project dir {dest_abs}").into()
        }
        Msg::CapPluginAlreadyInstalledProjectScope { id, scope } => {
            format!("plugin `{id}` already installed in project scope {scope}").into()
        }
        Msg::CapInvalidPluginMarketplaceKey => "invalid plugin or marketplace key".into(),
        Msg::CapNoPluginState => "no plugin state".into(),
        Msg::CapPluginNotInstalled => "plugin is not installed".into(),
        Msg::CapUnknownMarketplace => "unknown marketplace".into(),
        Msg::CapPluginMissingMarketplace => "plugin missing from marketplace".into(),
        Msg::CapInstallationChangedDuringRefresh => "installation changed during refresh".into(),
        Msg::CapPluginFilesMissingMarketplace => "plugin files missing from the marketplace".into(),
        Msg::CapMissingPluginParent => "missing plugin parent".into(),
        Msg::CapPluginFilesMissingDownload => "plugin files missing from the download".into(),
        Msg::CapNotRestorePreviousPlugin { saved, error } => {
            format!("could not restore previous plugin from {saved}: {error}").into()
        }
        Msg::CapUnsupportedPluginSource => "unsupported plugin source".into(),
        Msg::CapReCloneMarketplace { marketplace } => {
            format!("re-clone marketplace `{marketplace}`").into()
        }
        Msg::CapPluginNotInstalled2 { id } => format!("plugin `{id}` not installed").into(),
        Msg::CapPluginNotInstalledProjectScope { id, scope } => {
            format!("plugin `{id}` not installed in project scope {scope}").into()
        }
        Msg::CapRead { path } => format!("read {path}").into(),
        Msg::CapParse { path } => format!("parse {path}").into(),
        Msg::CapSpawnGit => "spawn git".into(),
        Msg::CapVersionExitedError { name } => {
            format!("`{name} --version` exited with error").into()
        }
        Msg::CapMarketplaceNameSanitizedEmptyString { raw_mp_name } => {
            format!("marketplace name `{raw_mp_name}` sanitized to empty string").into()
        }
        Msg::CapMarketplaceAlreadyExistsRemoveFirst { mp_name } => {
            format!("marketplace `{mp_name}` already exists; remove first").into()
        }
        Msg::CapDirectoryAlreadyExistsRegisteredRemoveManually { target } => {
            format!("directory {target} already exists but is not registered; remove it manually").into()
        }
        Msg::CapRename { tmp_dir, target, error } => {
            format!("rename {tmp_dir} -> {target}: {error}").into()
        }
        Msg::CapSpawnGitClone => "spawn git clone".into(),
        Msg::CapGitCloneFailed { stderr } => format!("git clone failed: {stderr}").into(),
        Msg::CapMarketplaceFoundOnPlatform { given, url } => {
            format!("`{given}` is not on GitHub, or you have no access to it. {url} has the same name but may belong to somebody else, so it was not added.").into()
        }
        Msg::CapMarketplaceNotOnGithub { given, host } => {
            format!("`{given}` is not on GitHub, or you have no access to it; {host} does not show it either. Check the name; for a private repository use its SSH address (git@…), and for another host write it out, such as `gitlab.com/{given}`.").into()
        }
        Msg::CapMarketplaceLookedUpOnGithub { error, given, host } => {
            format!("{error}\n`{given}` was looked up on GitHub; for a repository on {host} write `{host}/{given}`.").into()
        }
        Msg::CapSpawnGitPull => "spawn git pull".into(),
        Msg::CapGitPullFailed { stderr } => format!("git pull failed: {stderr}").into(),
        Msg::CapSpawnGitRevParse => "spawn git rev-parse".into(),
        Msg::CapGitRevParseFailed { stderr } => format!("git rev-parse failed: {stderr}").into(),
        Msg::CapSpawnGitLsRemote => "spawn git ls-remote".into(),
        Msg::CapGitLsRemoteFailed { stderr } => format!("git ls-remote failed: {stderr}").into(),
        Msg::CapGitLsRemoteReturnedHeadSha => "git ls-remote returned no HEAD sha".into(),
        Msg::CapMarketplaceNotFound { name } => format!("marketplace `{name}` not found").into(),
        Msg::CapMarketplaceInstalledPluginsUninstallThemFirst { name } => {
            format!("marketplace `{name}` has installed plugins; uninstall them first").into()
        }
        Msg::CapReCloneMarketplace2 { name } => format!("re-clone marketplace `{name}`").into(),
        Msg::CapMalformedGitUrl { url } => format!("malformed git url: {url}").into(),
        Msg::CapUnsupportedMalformedGitUrl { url } => {
            format!("unsupported or malformed git url: {url}").into()
        }
        Msg::CapGitUrlMissingHost { url } => format!("git url missing host: {url}").into(),
        Msg::CapGitUrlMissingRepositoryPath { url } => {
            format!("git url missing repository path: {url}").into()
        }
        Msg::CapUnsupportedGitUrlScheme { scheme } => {
            format!("unsupported git url scheme: {scheme}").into()
        }
        Msg::CapCannotInferNameUrl { url } => format!("cannot infer name from url: {url}").into(),
        Msg::CapCannotAuthorize { what } => format!("cannot authorize {what}").into(),
        Msg::CapModelUsageNotPersistedCostIncomplete { error } => {
            format!("model usage could not be persisted; /cost may be incomplete: {error}").into()
        }
        Msg::CapUnsupportedVersionExpected { version, inflight_snapshot_version } => {
            format!("unsupported version {version} (expected {inflight_snapshot_version})").into()
        }
        Msg::CapPromptSessionAnsweringWhenStoppedRead { id, error } => {
            format!("the prompt session {id} was answering when it stopped could not be read and was dropped: {error}").into()
        }
        Msg::CapStaleUnsafeCheckpointSessionReplayedCommitted { id } => {
            format!("a stale or unsafe checkpoint for session {id} was not replayed; the committed conversation was retained").into()
        }
        Msg::CapPendingReplaySessionReadRetractionAny { id, error } => {
            format!("the pending replay of session {id} could not be read; its retraction, if any, will not be replayed: {error}").into()
        }
        Msg::CapPreviousRunSessionStoppedMidTurn { id, turn } => {
            format!("the previous run of session {id} stopped mid-turn: turn {turn} never recorded its end, so the conversation resumes with that turn left unfinished").into()
        }
        Msg::CapPromptSessionAcceptedBeforeTurnAnswered { id, error } => {
            format!("the prompt session {id} accepted before its turn was answered could not be marked for replay: {error}").into()
        }
        Msg::CapFileIdNotMatchStoredId { id, other } => {
            format!("file id {id} does not match stored id {other}").into()
        }
        Msg::CapLeaseIdMatchImportedMetaId { id, other } => {
            format!("lease id {id} does not match imported meta id {other}").into()
        }
        Msg::CapHeaderBelongsDifferentSession { path } => {
            format!("{path}: header belongs to a different session").into()
        }
        Msg::CapNativeSessionSidecarsNoMetadata { key } => {
            format!("native session {key} has sidecars but no metadata").into()
        }
        Msg::CapFileIdNotMatchStoredId2 { expected_id, id } => {
            format!("file id {expected_id} does not match stored id {id}").into()
        }
        Msg::CapTimestampSecondsNotFitEpochMilliseconds { seconds } => {
            format!("timestamp {seconds} seconds does not fit epoch milliseconds").into()
        }
        Msg::CapMutationChangedSessionId { expected, id } => {
            format!("mutation changed session id from {expected} to {id}").into()
        }
        Msg::CapBelongsUidUidRunsTakeBack { at, owner, me, group } => {
            format!("{at} belongs to uid {owner}, not to uid {me} this runs as; to take it back: sudo chown -R {me}:{group} {at}").into()
        }
        Msg::CapBelongsUidNotUidRuns { at, owner, me } => {
            format!("{at} belongs to uid {owner}, not to uid {me} this runs as").into()
        }
        Msg::CapNotWritableModeFixChmod { at, mode, bits } => {
            format!("{at} is not writable (mode {mode}); to fix it: chmod {bits} {at}").into()
        }
        Msg::CapWorkspaceBaselineTurnMissing { turn_id } => {
            format!("workspace baseline for turn {turn_id} is missing").into()
        }
        Msg::CapCodeRewindTurnUnavailableWorkspaceSnapshot { turn_id } => {
            format!("code rewind for turn {turn_id} is unavailable: workspace snapshot objects are missing").into()
        }
        Msg::CapRewindPointNoLongerAvailable { turn_id } => {
            format!("rewind point {turn_id} is no longer available").into()
        }
        Msg::CapNotClearRecoveryJournal { clear } => {
            format!("could not clear recovery journal: {clear}").into()
        }
        Msg::CapRewindReceiptBelongsSessionNot { session_id, session_id2 } => {
            format!("rewind receipt belongs to session {session_id}, not {session_id2}").into()
        }
        Msg::CapPendingRewindTransactionUnreadable { error } => {
            format!("pending rewind transaction is unreadable: {error}").into()
        }
        Msg::CapPendingRewindRecoveryFailed { error } => {
            format!("pending rewind recovery failed: {error}").into()
        }
        Msg::CapTurnSavedLastSavedStateIntact { error } => {
            format!("this turn could not be saved ({error}); the last saved state is intact — resolve the error and retry").into()
        }
        Msg::CapCompactionSavedLastSavedStateIntact { error } => {
            format!("the compaction could not be saved ({error}); the last saved state is intact — resolve the error and compact again").into()
        }
        Msg::CapTurnSPromptCheckpointedCrashNow { error } => {
            format!("this turn's prompt could not be checkpointed ({error}); a crash now would lose it").into()
        }
        Msg::CapTurnSCheckpointUpdatedResumeAfter { error } => {
            format!("this turn's checkpoint could not be updated ({error}); a resume after a crash may offer its prompt again").into()
        }
        Msg::CapTurnSRewindPointSavedRewind { error } => {
            format!("this turn's rewind point could not be saved ({error}); `/rewind` will not offer it").into()
        }
        Msg::CapUnsupportedVersionMaximum { version, ledger_version } => {
            format!("unsupported version {version} (maximum {ledger_version})").into()
        }
        Msg::CapMoreRewindPoints => "more than 100 rewind points".into(),
        Msg::CapInvalidRewindFileTotals => "invalid rewind file totals".into(),
        Msg::CapRewindPointOneWorkspaceTree => "rewind point has only one workspace tree".into(),
        Msg::CapRewindTurnIdsNotStrictlyIncreasing => {
            "rewind turn ids are not strictly increasing".into()
        }
        Msg::CapUnsupportedVersionMaximum2 { version, transaction_version } => {
            format!("unsupported version {version} (maximum {transaction_version})").into()
        }
        Msg::CapRetainedRewindPointsPrefixPreviousPoints => {
            "retained rewind points are not a prefix of previous points".into()
        }
        Msg::CapRestoredFilesRequireRecoveryTree => "restored files require a recovery tree".into(),
        Msg::CapLegacyRewindStoreUnavailable { git_dir } => {
            format!("legacy rewind store is unavailable at {git_dir}").into()
        }
        Msg::CapLegacyRewindStoreMarkerUnsafe { marker } => {
            format!("legacy rewind store marker is unsafe at {marker}").into()
        }
        Msg::CapUnsupportedLegacyRewindStoreVersion { version } => {
            format!("unsupported legacy rewind store version {version}").into()
        }
        Msg::CapLegacyRewindOperationLockUnsafe { process_lock_path } => {
            format!("legacy rewind operation lock is unsafe at {process_lock_path}").into()
        }
        Msg::CapWorkspaceSnapshotObjectsMissingTurn { turn_id } => {
            format!("workspace snapshot objects are missing for turn {turn_id}").into()
        }
        Msg::CapSnapshotContainsMissingUnreadableObjectsWorkspace { tree } => {
            format!("snapshot {tree} contains missing or unreadable objects; workspace was not restored").into()
        }
        Msg::CapLegacyMemberOccupies { session } => {
            format!("legacy member occupies {session}").into()
        }
        Msg::CapStoredIdentityNotMatch { session } => {
            format!("stored identity does not match {session}").into()
        }
        Msg::CapCreatingHeaderMeta { id, other, id3 } => {
            format!("creating {id} with header {other} and meta {id3}").into()
        }
        Msg::CapAlreadyExists { existing } => format!("{existing} already exists").into(),
        Msg::CapUnreadableLastRecord { path } => format!("{path}: unreadable last record").into(),
        Msg::CapInvalidPreviewRecord { path, index } => {
            format!("{path}:{index}: invalid preview record").into()
        }
        Msg::CapSeq { path, index, seq, message } => {
            format!("{path}:{index} (seq {seq}): {message}").into()
        }
        Msg::CapCannotCutByteLogBackBytes { path, size, mark } => {
            format!("{path}: cannot cut a {size}-byte log back to {mark} bytes").into()
        }
        Msg::CapMissingHeader { id } => format!("{id}: missing header").into(),
        Msg::CapNoHeader { path } => format!("{path}: no header").into(),
        Msg::CapEventLineExceedsSizeLimit { path } => {
            format!("{path}: event line exceeds size limit").into()
        }
        Msg::CapCannotReadConfiguredSkillDirectory { error } => {
            format!("cannot read configured skill directory: {error}").into()
        }
        Msg::CapSymlinkTargetMissing { reason } => {
            format!("symlink target is missing: {reason}").into()
        }
        Msg::CapNotRegularFile { reason } => format!("not a regular file: {reason}").into(),
        Msg::CapUnknownToolAllowedToolsMcpPlugin { name } => {
            format!("unknown tool `{name}` in allowed-tools; MCP and plugin tools are not validated here").into()
        }
        Msg::CapReferencedFileNotExist { relative } => {
            format!("referenced file does not exist: {relative}").into()
        }
        Msg::CapOverridden { source } => format!("overridden by {source}").into(),
        Msg::CapSkillScanDepthLimitExceededMaximum { max_depth } => {
            format!("skill scan depth limit exceeded (maximum grouping depth: {max_depth})").into()
        }
        Msg::CapCannotReadSkillDirectory { error } => {
            format!("cannot read skill directory: {error}").into()
        }
        Msg::CapCannotResolveSkillDirectory { error } => {
            format!("cannot resolve skill directory: {error}").into()
        }
        Msg::CapCannotReadDirectoryEntry { error } => {
            format!("cannot read directory entry: {error}").into()
        }
        Msg::CapUnclosedAllowedToolsList => "unclosed allowed-tools list".into(),
        Msg::CapUnbalancedAllowedToolsPattern => "unbalanced allowed-tools pattern".into(),
        Msg::CapEmptyAllowedToolsListEntry => "empty allowed-tools list entry".into(),
        Msg::CapUnclosedAllowedToolsPatternQuote => {
            "unclosed allowed-tools pattern or quote".into()
        }
        Msg::CapAllowedToolsListEntriesEachName => {
            "allowed-tools list entries must each name one tool or pattern".into()
        }
        Msg::CapInvalidAllowedToolsPattern => "invalid allowed-tools pattern".into(),
        Msg::CapInvalidArgsValueExpectedRequiredOptional { value } => {
            format!("invalid args value `{value}` (expected `required`, `optional`, or `none`)").into()
        }
        Msg::CapSkillNameCharacters => "skill name must be 1-64 characters".into(),
        Msg::CapSkillNameInvalidCharacters => "skill name has invalid characters".into(),
        Msg::CapSkillNameBadSlashHyphenPosition => {
            "skill name has a bad slash/hyphen position".into()
        }
        Msg::CapSomeFilesRestoredBackupRemainsRestore { backup_dir } => {
            format!("Some files were not restored. Backup remains at {backup_dir} — restore manually with `cp -r`").into()
        }
        Msg::RunFollowUpPromptContainUtfBytes => "follow-up prompt must contain 1..16384 UTF-8 bytes".into(),
        Msg::RunNewSessionFollowUpModePlan => "new-session follow-up mode must be plan or accept_edits".into(),
        Msg::RunExplicitFollowUpContextExceedsUtf => "explicit follow-up context exceeds 65536 UTF-8 bytes; nothing was truncated".into(),
        Msg::RunFollowUpCwdValidUnicodeRefusing => "follow-up cwd must be valid Unicode; refusing a lossy path".into(),
        Msg::RunFollowUpCwdExistingAbsoluteDirectory => "follow-up cwd must be an existing absolute directory".into(),
        Msg::RunFollowUpRequiresConfiguredModelSelection => "follow-up requires a configured model selection".into(),
        Msg::RunHostSupportNewSessionFollowUps => "host does not support new-session follow-ups".into(),
        Msg::RunInvalidFollowUpAdmissionResponse => "invalid follow-up admission response".into(),
        Msg::RunHostNotSupportFollowUpHistory => "host does not support follow-up history".into(),
        Msg::CliSwitchRejectedUnexpectedReasonTryAgain => "The switch was rejected for an unexpected reason. Try again; if it persists, open a new session.".into(),
        Msg::CliUndoHistoryExtendFarRequestedAvailable { requested, available } => format!("Undo history does not extend that far: {requested} requested, {available} available. Try again with a smaller step.").into(),
        Msg::CliModelProviderUnavailableCheckProviderSetup => "The model provider is unavailable. Check the provider setup and try again.".into(),
        Msg::CliConfiguredModelProviderNotSupportedBuild => "The configured model provider is not supported on this build.".into(),
        Msg::CliModelProviderNeedsAuthenticationSignSet => "The model provider needs authentication. Sign in or set its credentials, then try again.".into(),
        Msg::CliModelProviderConfiguredConfigureOneTry => "No model provider is configured. Configure one, then try the switch again.".into(),
        Msg::CliSessionSwitchCancelledBeforeFinished => "The session switch was cancelled before it finished.".into(),
        Msg::CliSessionAlreadyOpenAnotherAtomcodeWindow { id } => format!("Session {id} is already open in another AtomCode window; close it there before switching.").into(),
        Msg::CliSessionFoundOneSessionsInvolvedSwitch => "Session not found: one of the sessions involved in this switch is no longer available. Refresh the session list and try again.".into(),
        Msg::CliSessionSProjectDirectoryUnavailableBelongs => "The session's project directory is unavailable or belongs to another storage bucket.".into(),
        Msg::CliNewRuntimeNoSession => "the new session could not be opened".into(),
        Msg::CliOriginScopeDenyAllOrigins => "Origin scope: deny all origins.".into(),
        Msg::CliOriginScopeNotEnforcedStockBackend => "Origin scope: not enforced by the stock backend.".into(),
        Msg::CliOriginScopeDenyAllOriginsConfigured => "Origin scope: deny all origins (configured only).".into(),
        Msg::CliDenyAllOrigins => "deny all origins".into(),
        Msg::CliBrowserUseDisabledConfigurationReloadBrowser => "Browser Use disabled in configuration. Reload with /browser reload. Disabling cannot interrupt or undo dispatched browser operations.".into(),
        Msg::CliEnabledConfigurationLiveConnectionNotQueried => "enabled in configuration (live connection not queried)".into(),
        Msg::CliDisabledConfiguration => "disabled in configuration".into(),
        Msg::CliNotConfigured => "not configured".into(),
        Msg::CliCannotReadAnswer { error } => format!("cannot read the answer: {error}").into(),
        Msg::CliAccountIdAlreadyExistsNotOverwritten { name } => format!("{name}: an account with that id already exists — not overwritten").into(),
        Msg::CliEndpointSpeaksProtocolWeSupportImported { id, protocol } => format!("{id}: this endpoint speaks a protocol we do not support ({protocol}) — not imported").into(),
        Msg::CliNoEndpointFoundImport { id } => format!("{id}: no endpoint was found to import").into(),
        Msg::CliConfirmAccountBeforeWriting => "confirm this account before writing it".into(),
        Msg::CliLoadLspConfiguration => "load LSP configuration".into(),
        Msg::CliRequiresTrust => "requires trust".into(),
        Msg::CliUnavailable { reason } => format!("unavailable ({reason})").into(),
        Msg::CliUsePluginInspectInstallationScopes => "Use /plugin to inspect the installation scopes.\n".into(),
        Msg::CliDigestAppliesDshPackagesDshNpm => "--digest applies to DSH packages (dsh:<npm-name>) only".into(),
        Msg::CliUsePluginSelectInstallationScopeRemove => "Use /plugin to select the installation scope to remove.\n".into(),
        Msg::CliUninstalled2 { plugin, marketplace } => format!("  uninstalled `{plugin}@{marketplace}`").into(),
        Msg::CliApproveBuildRequiresDshInstallation => "--approve-build requires a DSH installation".into(),
        Msg::CliTerminatedSignal => "terminated by signal".into(),
        Msg::CliExitCodeHookRequestedBlockCc => "exit code 2 — hook requested a block (CC contract)".into(),
        Msg::CliExitCode2 => "exit code 0".into(),
        Msg::CliTestingHook { event } => format!("\n🔧 Testing Hook ({event})").into(),
        Msg::CliAddedGithubOauthMcpServer { name, path } => format!("  Added GitHub OAuth MCP server {name} → {path}").into(),
        Msg::CliAddedMcpServerHttpHeaderS { name, path, headers } => format!("  Added MCP server {name} → {path} (http, {headers} header(s))").into(),
        Msg::CliAddedMcpServerStdioArgS { name, path, target, args } => format!("  Added MCP server {name} → {path} (stdio: {target} + {args} arg(s))").into(),
        Msg::CliSetup { error } => format!("setup: {error}").into(),
        Msg::CliImport { error } => format!("import: {error}").into(),
        Msg::CliRunFailedSeeExecutionSessionDetails => "Run failed; see the execution session for details".into(),
        Msg::CliRuntimeStoppedBeforeTurnTerminal => "the session stopped before the turn finished".into(),
        Msg::CliWarning { notice } => format!("Warning: {notice}").into(),
        Msg::CliDefaultModel => "No default model.".into(),
        Msg::CliConfiguredModels => "No configured models.".into(),
        Msg::CliUtcScheduleZone { at, time_zone } => format!("~{at} (UTC; schedule zone: {time_zone})").into(),
        Msg::CliRegistration { error } => format!("  registration: {error}").into(),
        Msg::CliSessionUsageRecordsPromptCompletionCached { reason, records, prompt, completion, cached, completion2 } => format!("Session {reason} ({records} usage records)\nPrompt: {prompt}  Completion: {completion}  Cached: {cached}  Total: {completion2}").into(),
        Msg::CliWorkingDirectoryUnavailable2 => " [working directory unavailable]".into(),
        Msg::CliRequiresNewerAtomcode => " [requires a newer AtomCode]".into(),
        Msg::CliSavedSessions => "No saved sessions.".into(),
        Msg::CliQuotaWindowsReported => "No quota windows reported.".into(),
        Msg::CliUnknownCommand { name } => format!("Unknown command: {name}").into(),
        Msg::CliMissingInstalledPackageDigest => "Missing installed package digest".into(),
        Msg::CliCancellingSetup => "Cancelling setup…".into(),
        Msg::CliSetupAlreadyFinished => "Setup has already finished".into(),
        Msg::CliFailedStopSessionSharing { error } => format!("\nFailed to stop session sharing: {error}").into(),
        Msg::CliNoParentDir => "no parent dir".into(),
        Msg::CliWritePath { error } => format!("write Path: {error}").into(),
        Msg::CliOpenEnvironmentKey { error } => format!("open Environment key: {error}").into(),
        Msg::CliSudoNotSupportedPlatform => "sudo not supported on this platform".into(),
        Msg::CliSudoRmFailed => "sudo rm failed".into(),
        Msg::CliNotKillPid { pid } => format!("could not kill pid {pid}").into(),
        Msg::CliNoticeMarker => "notice marker".into(),
        Msg::CliSelfUpdateRenameSlot => "self-update rename slot".into(),
        Msg::CliSelfUpdateProbeLeftover => "self-update probe leftover".into(),
        Msg::CliSelfUpdatePartialDownload => "self-update partial download".into(),
        Msg::CliSelfUpdateBackup => "self-update backup".into(),
        Msg::CliVisionModelAcceptImagesVisionPreprocessor => "no vision: the model does not accept images and no vision_preprocessor_provider is configured".into(),
        Msg::CliVisionModelAcceptImagesConfigurationRead => "no vision: the model does not accept images and the configuration could not be read to find a vision_preprocessor_provider".into(),
        Msg::ScheduleExecutionEndedBeforeTerminalResultRecorded => "execution ended before a terminal result was recorded".into(),
        Msg::SchedulePreviousWorkerExitedWithoutTerminalRecord => "previous worker exited without a terminal record".into(),
        Msg::ScheduleAndroidSystemSchedulerAppRegisterThere => "Android has no system scheduler this app can register with, so there is no registration to install. Tasks are run by the app itself while it is open: a task stops when the app is killed, and there is no wakeup that starts it.".into(),
        Msg::ScheduleFailed { prog, stderr } => format!("{prog} failed: {stderr}").into(),
        Msg::ScheduleLaunchAdmittedInspectTaskHistoryBefore => "launch was admitted; inspect task history before requesting another run".into(),
        Msg::ScheduleOsSchedulerUnavailable => "OS scheduler unavailable".into(),
        Msg::ScheduleHostLocal { offset } => format!("host local ({offset})").into(),
        Msg::UpdaterSettingsCatalogueNoAutoUpdate => "the settings catalogue has no `auto_update`".into(),
        Msg::UpdaterWaitingSpawnedBinaryExit => "waiting for spawned binary to exit".into(),
        Msg::UpdaterFailedFetchLatestJson => "failed to fetch latest.json".into(),
        Msg::UpdaterFileHeldGuardedSecuritySoftwareAntivirus => "the file is held or guarded — security software (antivirus, Controlled Folder Access) or another atomcode upgrading at the same time; allow atomcode in the security software, close other atomcode windows, and try again".into(),
        Msg::AuthTermuxDnsConfigurationNoValidNameservers => "Termux DNS configuration has no valid nameservers".into(),
        Msg::AuthTermuxDnsConfigurationExceedsKib => "Termux DNS configuration exceeds 64 KiB".into(),
        Msg::AuthTermuxDnsConfigurationUnreadableCheckPrefix => "Termux DNS configuration is unreadable; check PREFIX/etc/resolv.conf".into(),
        Msg::AuthInvalidTermuxDnsSearchDomain => "Invalid Termux DNS search domain".into(),
        Msg::AuthTermuxDnsNameservers => "No Termux DNS nameservers".into(),
        Msg::AuthInvalidTermuxDnsConfiguration => "Invalid Termux DNS configuration".into(),
        Msg::AuthConfirmSshAgentSystemSOpenssh => "Cannot confirm that the SSH agent is the system's OpenSSH agent, so no key was loaded and no passphrase saved. Load the key with ssh-add instead".into(),
        Msg::AuthSshRegistrationCommitFailedAutomaticLoading => "SSH registration commit failed; automatic loading remains disabled. Retry forget for keyring cleanup".into(),
        Msg::AuthSshRegistrationCommitFailedSavedPassphrase => "SSH registration commit failed; saved passphrase removed (agent key may remain loaded until removed or expired)".into(),
        Msg::AuthUseCompleteGrapeHttpsUrl => "Use a complete Grape HTTPS URL".into(),
        Msg::AuthProxyAuthenticationRequiredCheckProxy => "Proxy authentication required — check /proxy".into(),
        Msg::AuthFailedSendRefreshTokenRequestBroker => "Failed to send refresh token request to broker".into(),
        Msg::AuthFailedCallAuthLogin => "Failed to call /auth/login".into(),
        Msg::AuthFailedCallAuthToken => "Failed to call /auth/token".into(),
        Msg::AuthOauthLoginCheckFailedHttp { status } => format!("OAuth login check failed (HTTP {status})").into(),
        Msg::AuthFailedCallAuthCheck => "Failed to call /auth/check".into(),
        Msg::ConfigProxyAddressLookLikeHttpHost => "a proxy address must look like http://host:port or https://host:port".into(),
        Msg::ConfigModelProxyAddressSetNetworkModel => "the model proxy has no address; set network.model_proxy.all (/config)".into(),
        Msg::ConfigDefaultProxyPinnedVars { count } => format!("default_proxy ({count} pinned vars)").into(),
        Msg::ConfigDefaultProxyNoPinnedEnvCaptured => "default_proxy (no pinned env captured)".into(),
        Msg::ConfigNotRegularFile => "not a regular file".into(),
        Msg::ConfigVisionPreprocessingModelSupportImageInput => "Vision preprocessing model must support image input".into(),
        Msg::ConfigWindowsNotApplyOwnerCredentialAcl => "Windows did not apply the owner-only credential ACL".into(),
        Msg::ConfigInvalidWindowsFilePath => "invalid Windows file path".into(),
        Msg::PlanAuthenticationFailedRunAtomcodeLoginAgain { status } => format!("authentication failed ({status}) — run `atomcode login` again").into(),
        Msg::PlanConfigurationUnchanged => "configuration unchanged".into(),
        Msg::PlanCodingplanAccountChangedDuringRefresh => "CodingPlan account changed during refresh".into(),
        Msg::PlanAlreadyLogged3 => "already logged in".into(),
        Msg::PlanListModelsV32 => "list models-v3".into(),
        Msg::PlanFailedFetchModelList => "Failed to fetch model list".into(),
        Msg::PlanLogged => "Not logged in".into(),
        Msg::TuiBrowserReload => "browser reload".into(),
        Msg::TuiGoalActive2 => "Goal active".into(),
        Msg::TuiGoalPaused => "Goal paused".into(),
        Msg::TuiGoalRecovering => "Goal recovering".into(),
        Msg::TuiGoalContinuing2 => "Goal continuing".into(),
        Msg::TuiGoalEvaluating => "Goal evaluating".into(),
        Msg::TuiGoalPausedGoalReport2 => "Goal paused · /goal report".into(),
        Msg::TuiAbout { member } => format!("about {member}").into(),
        Msg::TuiCompactionSummary => "compaction summary".into(),
        Msg::TuiBytesWentStderrKept { n, path } => format!("{n} bytes went to stderr; kept at {path}").into(),
        Msg::TuiConsoleDrawEscapeSequencesUseAnsi => "this console cannot draw escape sequences; use an ANSI-capable terminal (such as Windows Terminal) or run `atomcode webui`".into(),
        Msg::TuiWindowsInteractiveModeRequiresConsoleInput => "Windows interactive mode requires console input and output; this terminal provides pipes. In MobaXterm, launch with `winpty atomcode.exe` (for a local build: `winpty ./target/release/atomcode.exe`), or use Windows Terminal.".into(),
        Msg::RunMcpNotEnabled => "MCP is not enabled".into(),
        Msg::RunNoModelSignedDelegatedWork => "no model is signed in for delegated work".into(),
        Msg::RunTodoEagerAlwaysUnsupportedProviderType => "[todo] eager=always is unsupported by provider type ollama; using preferred".into(),
        Msg::RunExternalSnapshotSessionMatchCanonicalNative { id } => format!("external snapshot for session {id} does not match the canonical native snapshot").into(),
        Msg::RunSkillsExtraDirsEntriesNonemptyPaths => "[skills] extra_dirs entries must be nonempty paths; ~user is not supported".into(),
        Msg::RunSkillsExpandExtraDirsUserHome => "[skills] cannot expand ~ in extra_dirs: user home is unavailable".into(),
        Msg::RunSubagentRequestedBypassWithoutAllowanceContext { name } => format!("Subagent `{name}` asks to run without approval, which is not allowed here, so it can only read.").into(),
        Msg::RunSubagentUnknownPermissionUsingRead { name, p } => format!("Subagent `{name}`: permission `{p}` in config.toml is not known, so it can only read.").into(),
        Msg::RunSubagentSkipping { name, reason } => format!("Subagent `{name}` is not available: {reason}").into(),
        Msg::RunSubagentSkippingTimeoutSecsPositive { name } => format!("Subagent `{name}` is not available: timeout_secs in config.toml has to be greater than 0.").into(),
        Msg::RunSubagentSkippingExternalAgentUnknownKind { name, kind } => format!("Subagent `{name}` is not available: the kind `{kind}` in config.toml is not known.").into(),
        Msg::RunToolRequiresApprovalUnderOrdinarySafety => "This tool requires approval under the ordinary safety policy.".into(),
        Msg::RunProjectChangedApprovalStale => "The project changed; this approval is stale.".into(),
        Msg::RunWorkingDirectoryUnavailableApprovalRequired => "Working directory is unavailable; approval required.".into(),
        Msg::RunInvalidRetryMaxAttemptsExpectedLeast => "invalid retry_max_attempts: expected at least 1 (1 disables automatic retries)".into(),
        Msg::RunManagedSignedAccountsSupportCustomHttp => "Managed signed accounts do not support custom HTTP headers".into(),
        Msg::RunGatewayAuthenticationUnavailableBuild { base_url } => format!("gateway authentication is unavailable in this build: {base_url}").into(),
        Msg::RunEvidenceWriteFailed { error } => format!("; evidence write failed: {error}").into(),
        Msg::RunTurnEndedBeforeQualityVerificationCompleted { stop } => format!("Turn ended before quality verification completed: {stop}").into(),
        Msg::RunQualityCurrentlySupportsForegroundOrdinaryTasks => "Quality currently supports foreground ordinary tasks only. Delegation and background execution require disabling quality while idle.".into(),
        Msg::RunAllConfiguredChecksPassedRecordedWorkspace => "All configured checks passed for the recorded workspace version.".into(),
        Msg::RunFilesChangedWhileChecksRunningVerification => "Files changed while checks were running. Verification is invalid; files were retained.".into(),
        Msg::RunConfiguredCheckFailedDeniedExecutionReceipt => "A configured check failed, was denied, or has no execution receipt. Files were retained.".into(),
        Msg::RunContinuingUpdatedUserInputChecksRun => "Continuing with updated user input; checks must run again.".into(),
        Msg::RunNewUserInputSupersededVerificationAttempt => "New user input superseded this verification attempt.".into(),
        Msg::RunCompletedToolResult => "No completed tool result.".into(),
        Msg::RunChecksCompletedTask => "No checks have completed for this task.".into(),
        Msg::RunQualityEvidenceStorageOutsideGitWorktree => "Quality evidence storage must be outside the Git worktree.".into(),
        Msg::RunNewTaskStartedNotVerified => "A new task has started; it has not been verified.".into(),
        Msg::RunStopDelegatedAgentsBeforeStartingOrdinary => "Stop delegated agents before starting an ordinary quality task.".into(),
        Msg::RunUserSExecutionLimitsProhibitVerification => "The user's execution limits prohibit verification. No checks ran; quality is not certified.".into(),
        Msg::RunWorkspaceChangesSinceTaskStartedChecks => "No workspace changes since this task started; checks were not run.".into(),
        Msg::RunQualityRunMissing => "Quality run is missing.".into(),
        Msg::RunQualityRequiresUtfGitPaths => "Quality requires UTF-8 Git paths.".into(),
        Msg::RunQualityRequiresUtfGitConfigKeys => "Quality requires UTF-8 Git config keys.".into(),
        Msg::RunQualityGitSnapshotTimedOut => "Quality Git snapshot timed out.".into(),
        Msg::RunEvidenceNotSaved => "Evidence was not saved.".into(),
        Msg::RunQualityConfiguredGates { state, gates, detail } => format!("Quality: {state}\nConfigured gates: {gates}\n{detail}").into(),
        Msg::RunWorkspaceConfiguredGatesChangedWorkspaceRead => "Workspace or configured gates changed, or the workspace could not be read after verification.".into(),
        Msg::RunQualityDisabledExistingEvidenceRetainedDisabling => "Quality disabled. Existing evidence is retained; disabling is not a passing verification.".into(),
        Msg::RunQualityEnabledOrdinaryTasksConfiguredChecks => "Quality enabled for ordinary tasks. Configured checks use normal tool approvals; failures preserve your files.".into(),
        Msg::RunHumanWaiverPreviousResult { reason, reason2 } => format!("Human waiver: {reason}. Previous result: {reason2}").into(),
        Msg::RunPreviousProcessEndedWithoutCompletedVerification => "The previous process ended without completed verification.".into(),
        Msg::RunAnswerDeclined => "No answer (declined).".into(),
        Msg::RunCodingRuntimeUnavailable => "the session is not running; open it again".into(),
        Msg::RunEndedActiveAgentNotStopSafely => "ended: active agent did not stop safely".into(),
        Msg::RunEndedSessionPersistenceBecameUncertain => "ended: session persistence became uncertain".into(),
        Msg::RunRuntimeStoppedBeforeCanonicalSnapshotAvailable => "the session stopped before the conversation could be read".into(),
        Msg::RunNativeSessionHealthProbePanicked => "native session health probe panicked".into(),
        Msg::RunCanonicalSnapshotChangedBeforeUndoRollback => "canonical snapshot changed before undo rollback".into(),
        Msg::RunNativeUndoRollbackLostSessionBinding => "native undo rollback lost its session binding".into(),
        Msg::RunCanonicalSnapshotChangedBeforeUndoCommit => "canonical snapshot changed before undo commit".into(),
        Msg::RunRuntimeUnavailable => "the session is not running; open it again".into(),
        Msg::RunRuntimeReplaced => "the session was replaced by another one".into(),
        Msg::RunRuntimeClosed => "the session is closed".into(),
        Msg::RunEvaluatorTaskFailed => "evaluator task failed".into(),
        Msg::RunNotBuildEvaluatorProvider => "could not build evaluator provider".into(),
        Msg::RunForkSourceNoLongerCurrentSession => "fork source is no longer the current session".into(),
        Msg::RunForkRequiresPersistedSession => "fork requires a persisted session".into(),
        Msg::RunChangeProductDataDirectoriesWhileKeeping => "cannot change product data directories while keeping an active session; restart with the intended data directory and explicitly resume the session".into(),
        Msg::RunMcpUnavailableRuntime => "MCP cannot be used in this session".into(),
        Msg::RunStopDelegatedAgentsBeforePausingResuming => "Stop delegated agents before pausing or resuming all MCP servers".into(),
        Msg::RunResumedPromptHandedAgentReplayedWhen => "The message left unanswered last time was not sent again. Open the session again to retry.".into(),
        Msg::RunResumedPromptReplayedBecauseConversationMoved => "The unanswered message from last time was not sent again, because the conversation has moved on.".into(),
        Msg::RunRuntimeExited => "the session has ended".into(),
        Msg::RunEndedKernelEventStreamClosed => "ended: kernel event stream closed".into(),
        Msg::RunKernelEventStreamClosedBeforeSnapshot => "kernel event stream closed before snapshot terminal".into(),
        Msg::RunContinuingAfterAutonomousWakeup => "continuing after an autonomous wakeup".into(),
        Msg::RunFollowUpRequiresPersistentSourceSession => "follow-up requires a persistent source session".into(),
        Msg::RunLoopQuotaRecoveryScheduledAccountBinding => "The loop has stopped: the quota is used up. Start it again with /loop once it is back.".into(),
        Msg::RunQuotaAccountUnavailableAutomaticRecoveryPaused => "quota account unavailable; automatic recovery paused; goal retained".into(),
        Msg::RunProviderRecoveryBudgetExhaustedGoalRetained => "provider recovery budget exhausted; goal retained; check provider/network and send a message to continue".into(),
        Msg::RunQuotaResetExceedsRecoveryBudgetGoal => "quota reset exceeds the recovery budget; goal retained".into(),
        Msg::RunWaitingQuotaRecoveryAllowanceCheckedBefore => "waiting for quota recovery; allowance will be checked before continuing".into(),
        Msg::RunRoundLimit => "round limit".into(),
        Msg::RunKernelSnapshotCommandDeliveryFailed => "kernel snapshot command delivery failed".into(),
        Msg::RunEndedKernelSnapshotCommandDeliveryFailed => "ended: kernel snapshot command delivery failed".into(),
        Msg::RunEndedCompactionPersistenceBecameUncertain => "ended: compaction persistence became uncertain".into(),
        Msg::RunClearedUser => "cleared by user".into(),
        Msg::RunSupersededLoop => "superseded by /loop".into(),
        Msg::RunClearPendingFollowUpBeforeStarting => "clear the pending follow-up before starting goal/loop".into(),
        Msg::RunQualityCurrentlySupportsOrdinaryTasksDisable => "Quality currently supports ordinary tasks only; disable it before starting goal/loop.".into(),
        Msg::RunGoalChanged => "The goal has changed".into(),
        Msg::RunSupersededGoal => "superseded by /goal".into(),
        Msg::RunRuntimeReconfigured => "the session settings changed".into(),
        Msg::RunSessionResumePreflightTimedOutAfter => "session resume preflight timed out after 30 seconds".into(),
        Msg::RunInstructionsFilesDiskChangedSkillReload => "The project instruction files (such as AGENTS.md) have changed. Open the session again to use them.".into(),
        Msg::RunProviderDeactivated => "provider deactivated".into(),
        Msg::RunProviderReconfigurationTimedOutWhileStopping => "provider reconfiguration timed out while stopping the active agent; the latest conversation snapshot could not be verified".into(),
        Msg::RunMcpPausedSessionResumeMcpFirst => "MCP is paused for this session; resume MCP first".into(),
        Msg::RunChangeQualityPolicyWhileIdleGoal => "Change quality policy only while idle, with goal/loop stopped.".into(),
        Msg::RunPauseFailedCancelDeliveryFailed => "pause failed: cancel delivery failed".into(),
        Msg::RunPausedUserContinueConversationResume => "paused by user; continue the conversation to resume".into(),
        Msg::RunActiveGoalChanged => "The active goal has changed".into(),
        Msg::RunCancelledUser => "cancelled by user".into(),
        Msg::RunTurnNoLongerCurrent => "turn is no longer current".into(),
        Msg::RunRewindFinalizationLostSessionCheckpoint => "rewind finalization lost its session checkpoint".into(),
        Msg::RunRewindRequiresPersistentSession => "rewind requires a persistent session".into(),
        Msg::RunPatchImportTimedOutWorkspaceFiles => "patch import timed out; no workspace files were written".into(),
        Msg::RunPatchBelongsDifferentSession => "patch belongs to a different session".into(),
        Msg::RunFollowUpRequiresAvailableOrdinaryTask => "follow-up requires an available ordinary task; clear goal/loop first".into(),
        Msg::RunUsageFollowupSetPromptNewJson => "usage: /followup set <prompt> | new <JSON> | show | clear | history [id]".into(),
        Msg::RunNewSessionFollowUpRequiresPersistent => "new-session follow-up requires a persistent source session and host dispatcher".into(),
        Msg::RunFollowUpBelongsDifferentSession => "follow-up belongs to a different session".into(),
        Msg::RunCheckingRefreshedQuotaBeforeContinuing => "checking refreshed quota before continuing".into(),
        Msg::RunStoppedBeforePictureRead => "stopped before the picture was read".into(),
        Msg::RunQuotaWaitSupersededUserInput => "quota wait superseded by user input".into(),
        Msg::RunStopPausedGoalBeforeUsingQuality => "Stop the paused goal before using quality for ordinary tasks.".into(),
        Msg::RunReadingSourceTimedOutFailed => "reading source timed out or failed".into(),
        Msg::RunCommandNotAcceptImages => "This command does not accept images".into(),
        Msg::RunCatalogUnavailable => "catalog unavailable".into(),
        Msg::RunLoopStoppedContinuationDispatchFailed => "The loop has stopped: it could not go on by itself. Start it again with /loop.".into(),
        Msg::RunContinuationDispatchFailed => "it could not go on by itself".into(),
        Msg::RunAutomaticGoalRecoveryProgress => "automatic goal recovery in progress".into(),
        Msg::RunQuotaStillUnavailableUnknownRecoveryBudget => "quota still unavailable or unknown; recovery budget exhausted; goal retained".into(),
        Msg::RunQuotaAccountChangedSignedOutAutomatic => "quota account changed or signed out; automatic recovery paused; goal retained".into(),
        Msg::RunRecoveryTimeBudgetExhaustedGoalRetained => "recovery time budget exhausted; goal retained".into(),
        Msg::RunAutomaticRecoveryBlockedResolveRuntimePending => "could not go on automatically: a safety question is still waiting for your answer".into(),
        Msg::RunLoopQuotaAccountChangedSignedOut => "The loop has stopped: the account changed or was signed out. Start it again with /loop.".into(),
        Msg::RunLoopQuotaUnavailableUnknownRecoveryBudget => "The loop has stopped: the quota did not come back. Start it again with /loop later.".into(),
        Msg::RunLoopQuotaContinuationDispatchFailed => "The loop has stopped: it could not go on after the quota came back. Start it again with /loop.".into(),
        Msg::RunQuotaRestoredContinuingInterruptedIteration => "quota restored; continuing the interrupted iteration".into(),
        Msg::RunLoopQuotaRecoveryBlockedBudgetExhausted => "The loop has stopped: the quota did not come back. Start it again with /loop later.".into(),
        Msg::RunGoalStoppedContinuationDispatchFailed => "The goal has stopped: it could not go on by itself. Set it again with /goal.".into(),
        Msg::RunWaitingTeamMembersStillWorking => "waiting for the team members still working".into(),
        Msg::RunWaitingExplicitlyRequestedBackgroundCompletion => "waiting for explicitly requested background completion".into(),
        Msg::RunRuntimeShutdown => "the session was closed".into(),
        Msg::RunPatchExceedsMibImportLimit => "patch exceeds 8 MiB import limit".into(),
        Msg::RunPluginCommandChangedUnavailable => "Plugin command changed or is unavailable".into(),
        Msg::RunCodingRuntimeAssembleFailed { error } => format!("the session could not start: {error}").into(),
        Msg::RunCodingRuntimeProviderFailed { error } => format!("the model service could not be used: {error}").into(),
        Msg::RunSessionAlreadyUseAnotherRuntime { id } => format!("session {id} is already in use in another window or editor; close it there first").into(),
        Msg::RunCodingRuntimePrepareFailed { error } => format!("the session could not start: {error}").into(),
        Msg::RunBuildAccessAtomgitGatewayUseOfficial => "this build cannot access the AtomGit gateway — use an official build or switch provider".into(),
        Msg::RunProviderAuthenticationRequiredRunLogin => "provider authentication required — run /login".into(),
        Msg::RunSignedOutRunLoginProvider => "signed out — run /login or /provider".into(),
        Msg::RunNoProviderConfiguredRunLoginProvider => "no provider configured — run /login or /provider".into(),
        Msg::RunTheseFilesHoldChangesMadeTurn { files } => format!("these files may hold changes not made in a turn, and going back undoes those too: {files}").into(),
        Msg::RunRewindConfirmationExpiredRequestNewPreview => "rewind confirmation expired; request a new preview".into(),
        Msg::RunCodeRewindUnavailable { reason } => format!("code rewind is unavailable: {reason}").into(),
        Msg::RunRewindPointTurnUnavailable { turn_id } => format!("rewind point for turn {turn_id} is unavailable").into(),
        Msg::RunCannotUndoPromptUserPromptsAvailable { requested, available } => format!("cannot undo prompt {requested}; only {available} user prompts are available").into(),
        Msg::RunRuntimeReconfigurationFailed { message } => format!("the new settings could not be applied: {message}").into(),
        Msg::RunSessionReferenceUnavailable { message } => format!("session reference unavailable: {message}").into(),
        Msg::RunProviderUnavailable { reason } => format!("provider unavailable: {reason}").into(),
        Msg::RunKernelCommandDeliveryFailed => "kernel command delivery failed".into(),
        Msg::RunSecurityPolicyRecoveryActionNotAvailable => "security policy recovery action is not available".into(),
        Msg::RunNoSecurityPolicyInterventionPending => "no security policy intervention is pending".into(),
        Msg::RunRuntimeRequestStale { id } => format!("runtime request {id} is stale").into(),
        Msg::RunCodingRuntimeOperationCancelled => "the operation was cancelled".into(),
        Msg::RunPreviousTurnStillStopping => "the previous turn is still stopping".into(),
        Msg::RunCodingRuntimeBusy => "the session is busy; wait for the current work to finish, then try again".into(),
        Msg::RunEmptyResponse => "empty response".into(),
        Msg::RunNoProgressS => "no progress for 30s".into(),
        Msg::RunRequestFailed => "request failed".into(),
        Msg::WebLoginSessionCancelled => "Login session was cancelled".into(),
        Msg::WebLoginSessionExpiredStartNewLogin => "Login session expired; start a new login".into(),
        Msg::WebLoginTaskFailed => "Login task failed".into(),
        Msg::WebFailedSaveLoginCredentials => "Failed to save login credentials".into(),
        Msg::WebLoginAuthorizationExchangeFailed => "Login authorization exchange failed".into(),
        Msg::WebLoginServiceTemporarilyUnavailable => "Login service is temporarily unavailable".into(),
        Msg::WebLoginSessionLongerExistsStartNew => "Login session no longer exists; start a new login".into(),
        Msg::WebInvalidLoginSessionId => "Invalid login session ID".into(),
        Msg::WebFailedStartLogin => "Failed to start login".into(),
        Msg::WebTooManyLoginSessionsActiveCancel => "Too many login sessions are active; cancel or wait for an existing login".into(),
        Msg::WebLoginSessionExpired => "Login session expired".into(),
        Msg::WebLoginStillPendingPollLoginEndpoint => "Login still pending. Poll the login endpoint until authorized.".into(),
        Msg::WebLoggedCallAuthLoginStartFirst => "Not logged in. Call /auth/login/start first.".into(),
        Msg::WebUnableLoadCodingplanUsage => "Unable to load CodingPlan usage".into(),
        Msg::WebCodingplanAccountNotLogged => "CodingPlan account is not logged in".into(),
        Msg::WebModelConfiguredCompletion => "No model is configured for completion".into(),
        Msg::WebCompletionRequestTooLarge => "Completion request is too large".into(),
        Msg::WebCodingplanProvidersManagedLoginCannotEdited => "CodingPlan providers are managed by /login and cannot be edited".into(),
        Msg::WebThinkingBudget => "thinking_budget must be >= 1024".into(),
        Msg::WebCodingplanProvidersManagedLoginCannotDeleted => "CodingPlan providers are managed by /login and cannot be deleted".into(),
        Msg::WebModelCannotEmpty2 => "Model cannot be empty".into(),
        Msg::WebProviderTypeCannotEmpty => "Provider type cannot be empty".into(),
        Msg::WebCodingplanProvidersManagedLoginCannotReplaced => "CodingPlan providers are managed by /login and cannot be replaced".into(),
        Msg::WebCodingplanProviderAccountsManagedLoginModified => "CodingPlan provider accounts are managed by /login and cannot be modified".into(),
        Msg::WebProviderAccountNotFound3 => "Provider account not found".into(),
        Msg::WebModelListingValidDataArrayEnter => "Model listing has no valid data array; enter the model manually".into(),
        Msg::WebOllamaModelListingValidModelsArray => "Ollama model listing has no valid models array".into(),
        Msg::WebProviderProtocolSupportedModelListingEnter => "This provider protocol has no supported model listing; enter the model manually".into(),
        Msg::WebNotReachModelEndpoint => "Could not reach the model endpoint".into(),
        Msg::WebCheckApiKey => "; check the API key".into(),
        Msg::WebModelListingExceedsMibResponseLimit => "model listing exceeds the 4 MiB response limit".into(),
        Msg::WebModelDiscoveryTimedOut => "Model discovery timed out".into(),
        Msg::WebModelNameContainControlCharactersBackslash => "A model name may not contain control characters or a backslash".into(),
        Msg::WebContextWindowMaxTokensGreaterZero => "context_window and max_tokens must be greater than zero".into(),
        Msg::WebSavedProviderConnectionChangedReloadBefore => "The saved provider connection has changed. Reload it before editing.".into(),
        Msg::WebCustomAccountNeedsId => "A custom account needs an id".into(),
        Msg::WebAccountIdUseLettersDigits => "Account id may only use letters, digits, '-', '_' and '.'".into(),
        Msg::WebProviderNotOfferSelectedProtocol => "This provider does not offer the selected protocol".into(),
        Msg::WebSelectionIdEmptyContainsInvalidCharacter => "A selection id is empty or contains an invalid character".into(),
        Msg::WebSelectBetweenModels2 => "Select between 1 and 100 models".into(),
        Msg::WebLeastOneModelNameRequired => "At least one model with a name is required".into(),
        Msg::WebProtocolDefaultEndpointBaseUrlRequired => "This protocol has no default endpoint; a base URL is required".into(),
        Msg::WebAccountIdNeedsLeastOneLetter => "The account id needs at least one letter or digit".into(),
        Msg::WebAutomationChangeDetectionFailed => "Automation change detection failed".into(),
        Msg::WebAutomationServiceFailed => "Automation service failed".into(),
        Msg::WebTranscriptionEndpointReturnedNoText => "the transcription endpoint returned no text".into(),
        Msg::WebRecordingEmpty => "the recording is empty".into(),
        Msg::WebNotFile { resolved } => format!("not a file: {resolved}").into(),
        Msg::WebTranscriptionEngineInstallLocalTranscriptionPackage => "no transcription engine: install a local transcription package from the plugin page, or configure a model provider that offers /audio/transcriptions".into(),
        Msg::WebRecordingPathAbsolute => "the recording path must be absolute".into(),
        Msg::WebNoRecordingPathGiven => "no recording path given".into(),
        Msg::WebInvalidMcpConfiguration => "Invalid MCP configuration".into(),
        Msg::WebExpectedCanonicalSessionId => "expected a canonical session id".into(),
        Msg::WebWorkingDirRequired => "working_dir required".into(),
        Msg::WebSessionLogChangedWhilePreparingCompaction => "session log changed while preparing compaction".into(),
        Msg::WebSessionSnapshotChangedWhilePreparingUndo => "session snapshot changed while preparing undo".into(),
        Msg::WebGitTargetMissingChangedRefreshCheck => "Git target is missing or has changed. Refresh and check the directory.".into(),
        Msg::WebCloneUrlEmpty => "clone URL is empty".into(),
        Msg::WebCommitMessageEmpty => "commit message is empty".into(),
        Msg::WebGitNotInstalledCannotExecutedBuild => "git is not installed or cannot be executed in this build".into(),
        Msg::WebCurrentDirectoryNotGitRepository => "current directory is not a git repository".into(),
        Msg::WebExternalSnapshotTooManyMessages => "external snapshot has too many messages".into(),
        Msg::WebPatchProjectsHashSessionsIdRename => "  PATCH  /projects/:hash/sessions/:id/rename - Rename a session".into(),
        Msg::WebDeleteProjectsHashSessionsIdDelete => "  DELETE /projects/:hash/sessions/:id    - Delete a session".into(),
        Msg::WebSessionNotFound4 => "session not found".into(),
        Msg::WebRegularFilesOpened => "only regular files can be opened".into(),
        Msg::WebFilePathEmpty => "file path is empty".into(),
        Msg::WebWindowsDirectory => "the Windows directory".into(),
        Msg::WebMatchingPendingApprovalEchoCurrentCall => "no matching pending approval; echo its current call_id and approval_id".into(),
        Msg::WebChatTaskFailed => "chat task failed".into(),
        Msg::WebRequestIdAlreadyActiveChatOperation => "This request id already has an active chat operation".into(),
        Msg::WebSessionAlreadyActiveChatOperation => "This session already has an active chat operation".into(),
        Msg::WebCodingRuntimeEventStreamClosedBefore => "the session stopped before the turn finished".into(),
        Msg::WebRequiresApproval => "Requires approval".into(),
        Msg::WebFailedDeleteSessionCheckAtomcodeLogs => "Failed to delete the session. Check the AtomCode logs for details.".into(),
        Msg::WebFailedReleaseCurrentSessionBeforeDeleting => "Failed to release the current session before deleting it.".into(),
        Msg::WebSessionActiveTurnStopTryAgain => "This session has an active turn. Stop it, then try again.".into(),
        Msg::WebProjectSessionIdentifierInvalid => "The project or session identifier is invalid.".into(),
        Msg::WebFailedInspectRepairSessionCheckAtomcode => "Failed to inspect or repair the session. Check the AtomCode logs for details.".into(),
        Msg::WebSessionMetadataNotFound => "The session metadata was not found.".into(),
        Msg::WebSessionOpenElsewhereAnotherAtomcodeProcess => "This session is open elsewhere: in another atomcode process, or still running a task here. Close it there or let the task finish, then try again.".into(),
        Msg::WebSessionIdentifierInvalid => "The session identifier is invalid.".into(),
        Msg::WebSessionNotFound5 => "The session was not found.".into(),
        Msg::WebSearchKeywordCannotEmpty => "Search keyword cannot be empty".into(),
        Msg::WebNotReadSessionReferences => "Could not read session references".into(),
        Msg::WebInvalidTurnIds => "Invalid turn_ids".into(),
        Msg::WebInvalidHistoryCursor => "Invalid history cursor".into(),
        Msg::WebInvalidProject => "invalid project".into(),
        Msg::WebSourceReaderUnavailable => "source reader unavailable".into(),
        Msg::WebPlanSourceReferencesChangedReloadSource => "the plan or its source references changed; reload the source list".into(),
        Msg::WebCannotReadNativeSessionEvents => "cannot read native session events".into(),
        Msg::WebMemberSessionsNotIndependentlyReadable => "member sessions are not independently readable".into(),
        Msg::WebNativeSessionNotFound => "native session not found".into(),
        Msg::WebInvalidSessionIdentity => "invalid session identity".into(),
        Msg::WebWorkspaceNotFound => "workspace not found".into(),
        Msg::WebInvalidWorkspaceIdentifier => "Invalid workspace identifier".into(),
        Msg::WebDirectoryChange => "Directory change".into(),
        Msg::WebSessionSwitch => "Session switch".into(),
        Msg::WebDirectory { resolved } => format!("Not a directory: {resolved}").into(),
        Msg::WebPreviousDirectoryGoBack => "No previous directory to go back to".into(),
        Msg::WebRuntimeStateChangedWhileRequestFlight => "The session changed while this was being done. Try again.".into(),
        Msg::WebRuntimeBindingStaleSessionReplacedRefresh => "This session has been closed or replaced. Refresh the page and try again.".into(),
        Msg::WebCodingRuntimeUnavailableRestartDaemonOpen => "The session is not responding. Open a new session, or restart AtomCode, then try again.".into(),
        Msg::WebCodingRuntimeAttachedProjectYetStart => "No session is open in this project yet. Start one, then try again.".into(),
        Msg::WebCurrentSessionStillWorkingTurnCompaction => "The current session is still working. Wait for it to finish, or stop it, then try again.".into(),
        Msg::WebCrossOriginRequestRefusedOriginServer => "cross-origin request refused: this origin is not the server's own".into(),
        Msg::WebRequestRefusedServerAnswersLocalhost => "request refused: this server answers on localhost only".into(),
        Msg::WebSessionIdRequired => "session_id required".into(),
        Msg::WebRefreshMcpStatusConfirmProjectBefore => "Refresh MCP status and confirm the project before trusting it.".into(),
        Msg::WebRefreshMcpStatusSendProjectBefore => "Refresh MCP status and send its project before trusting it.".into(),
        Msg::WebLiveRuntimeUnavailable => "The session is not running. Open it again.".into(),
        Msg::WebLiveSessionChanged => "The live session has changed".into(),
        Msg::WebInvalidGoalId => "Invalid goal ID".into(),
        Msg::WebGoalConditionEmpty => "goal condition is empty".into(),
        Msg::WebRunningChatNotSwitched => "The running chat could not be switched".into(),
        Msg::WebTurnRunningStopBeforeSwitchingModel => "a turn is running; stop it before switching the model".into(),
        Msg::WebLiveRuntimeUnavailable2 => "The session is not running. Open it again.".into(),
        Msg::WebLiveSessionBindingChanged => "live session binding changed".into(),
        Msg::WebObject => "an object".into(),
        Msg::WebArray => "an array".into(),
        Msg::WebProviderSetupFailed => "provider setup failed".into(),
        Msg::WebAuthenticationFailed => "authentication failed".into(),
        Msg::WebBuildCannotAuthenticateGateway => "this build cannot authenticate with the gateway".into(),
        Msg::WebConfigSavedActiveTurnKeepsCurrent => "Config saved. The active turn keeps its current provider; the updated configuration will be checked on the next message or explicit model switch.".into(),
        Msg::WebCodingRuntimeStopped => "This session has stopped. Open it again to go on.".into(),
        Msg::WebRequestNoLongerWaiting => "This question is no longer waiting for an answer. It was answered elsewhere or cancelled.".into(),
        Msg::WebNothingRunning => "Nothing is running at the moment.".into(),
        Msg::WebCodingRuntimeStoppedBeforeTurnTerminal => "the session stopped before the turn finished".into(),
        Msg::WebPermissionsDefaultModeNotKnownSetting => "permissions.default_mode is not a known setting".into(),
        Msg::WebRuntimeNoSessionId => "the session has no ID".into(),
        Msg::WebSessionSnapshotPending => "session snapshot pending".into(),
        Msg::WebRuntimeStopped => "The session is not running. Open it again.".into(),
        Msg::WebQualityCommandTargetsDifferentSession => "Quality command targets a different session.".into(),
        Msg::WebLoginCredentialPersistenceStateIncomplete => "Login credential persistence state is incomplete".into(),
        Msg::WebLoginSessionStateIncomplete => "Login session state is incomplete".into(),
        Msg::WebMarketNotPublishHelperApp => "the market does not publish a helper app".into(),
        Msg::WebMarketNotConfigured => "market not configured".into(),
        Msg::WebForkLeaseNotMatchRequestedSession => "fork lease does not match requested session".into(),
        Msg::WebMissingPendingForkLease => "missing pending fork lease".into(),
        Msg::WebFailedStopPreviousLiveRuntime => "the previous session could not be stopped".into(),
        Msg::WebSymlinksUnixFeature => "symlinks are a unix feature".into(),
        Msg::WebPackagesRootNoParent => "packages root has no parent".into(),
        Msg::WebRequiresInstallBeforePackage { name, missing, which } => format!("{name} requires {missing} — install {which} before this package").into(),
        Msg::WebProbeTimedOut => "probe timed out".into(),
        Msg::WebDataPackage => "data-only package".into(),
        Msg::WebBundleNeedsSha256PackageDlopenD => "a bundle needs its sha256: a package is dlopen'd into the host process, so an unverified bundle is unverified code".into(),
        Msg::WebInvalidWorkspaceIdentifier2 => "invalid workspace identifier".into(),
        Msg::WebUnsupportedWorkspacePreferencesVersion => "unsupported workspace preferences version".into(),
        Msg::WebTurnEndedWithoutTerminalEvent => "the turn ended without a terminal event".into(),
        Msg::WebPluginUnavailable => "Plugin unavailable".into(),
        Msg::WebInstallationChanged => "Installation changed".into(),
        Msg::WebInstalled => "Not installed".into(),
        Msg::WebInvalidPluginName => "Invalid plugin name".into(),
        Msg::WebUnknownApiEndpointCheckServerAddress => "Unknown API endpoint. Check the server address and relay routing.".into(),
        Msg::WebCommitRevisionsHexadecimalHash => "Commit revisions must be a hexadecimal hash".into(),
        Msg::WebGitFilenameNotUtf => "A Git filename is not UTF-8".into(),
        Msg::WebUnableReadGitHistory => "Unable to read Git history".into(),
        Msg::WebLocalBranchNotExist => "That local branch does not exist".into(),
        Msg::WebBranchNameNotValid => "That branch name is not valid".into(),
        Msg::WebCommitMessageExceedsLengthLimit => "Commit message exceeds its length limit".into(),
        Msg::WebWriteCommitMessageFirst => "Write a commit message first".into(),
        Msg::WebStagedGitFilenameNotUtf => "A staged Git filename is not UTF-8".into(),
        Msg::WebDiffPathRelativeWorkspace => "Diff path must be relative to the workspace".into(),
        Msg::WebInvalidGitFilterKey => "Invalid Git filter key".into(),
        Msg::WebGitWorkspacePathNotUtf => "Git workspace path is not UTF-8".into(),
        Msg::WebGitActionFailed => "Git action failed".into(),
        Msg::WebInvalidFileParent => "Invalid file parent".into(),
        Msg::WebFileRead => "This file is read-only".into(),
        Msg::WebFileChangedOutsideEditorYourDraft => "File changed outside this editor. Your draft is preserved; reload the file before saving again.".into(),
        Msg::WebFileSaveLockUnavailable => "File save lock unavailable".into(),
        Msg::WebMissingInvalidFileRevision => "Missing or invalid file revision".into(),
        Msg::WebSaveRequiresUtfTextUpMib => "Save requires UTF-8 text up to 2 MiB".into(),
        Msg::WebUtfTextFilesEdited => "Only UTF-8 text files can be edited".into(),
        Msg::WebTerminalInputBusyWaitBeforeSending => "Terminal input is busy; wait before sending more input".into(),
        Msg::WebTerminalInputExceedsKib => "Terminal input exceeds 16 KiB".into(),
        Msg::WebPathOutsideSessionWorkspace => "Path is outside this session workspace".into(),
        Msg::CapPluginHookScriptUnavailable => "plugin hook script is unavailable".into(),
        Msg::CapPluginDirectoryUnavailable => "plugin directory is unavailable".into(),
        Msg::CapPluginInterpreterUnavailable => "plugin interpreter is unavailable".into(),
        Msg::CapNeedsWildcardIgnoreRuleWithoutLater { path } => format!("{path} needs a wildcard ignore rule (*) without later exceptions to protect setup state").into(),
        Msg::CapMachineLocalGitignoreRegularFile => "machine-local .gitignore must be a regular file".into(),
        Msg::CapInvalidHttpHeaderExpectedNameValue => "Invalid HTTP header, expected 'Name: Value'".into(),
        Msg::CapAuthorizationCompleteYouCloseTab => "Authorization complete. You can close this tab.".into(),
        Msg::CapRegisterOauthAppProviderFirstCallback => "Register an OAuth app with the provider first, with the callback URL http://127.0.0.1/callback (any port is used on the loopback address).".into(),
        Msg::CapInvalidMcpServerUrl { mcp_url } => format!("Invalid MCP server URL: {mcp_url}").into(),
        Msg::CapGitInstalledPathPluginMarketplaceAuto => "⚠ git is not installed or not on PATH. Plugin marketplace auto-install and auto-update are disabled. Install git (e.g. `xcode-select --install` on macOS, `sudo apt install git` on Ubuntu) and restart AtomCode.".into(),
        Msg::CapPluginHookConfigurationIncompatibleUpdateRepair { plugin_id } => format!("plugin {plugin_id} hook configuration is incompatible; update or repair its script entry points. Run atomcode hooks list for details; reauthorization cannot fix this.").into(),
        Msg::CapPluginBundleEntryNotRegularFile { relative } => format!("plugin bundle entry is not a regular file: {relative}").into(),
        Msg::CapPluginBundleLinkEscapesDirectory { relative } => format!("plugin bundle link escapes its directory: {relative}").into(),
        Msg::CapPluginAlreadyInstalledPsReinstallFirst { id } => format!("plugin `{id}` is already installed.\nPS: To reinstall, first run `/plugin uninstall {id}` then `/plugin install {id}`").into(),
        Msg::CapSessionCommitFailedRollbackIncomplete { id, commit_error, rollback_errors } => format!("session {id} commit failed ({commit_error}) and rollback was incomplete: {rollback_errors}").into(),
        Msg::CapUnsafeSessionFile { path, reason } => format!("unsafe session file {path}: {reason}").into(),
        Msg::CapCorrupt { kind, message } => format!("corrupt {kind}: {message}").into(),
        Msg::CapSchemaVSupportedV { kind, found, supported } => format!("{kind} schema v{found} > supported v{supported}").into(),
        Msg::CapSizeExceedsAddressableRangeGot { kind, actual } => format!("{kind} size exceeds the addressable range: got {actual}").into(),
        Msg::CapOverBudgetLimitGotOver { kind, limit, actual, over } => format!("{kind} over budget: limit {limit}, got {actual} (over by {over})").into(),
        Msg::CapSessionOwnedNotAllowed { id, owner, operation } => format!("session {id} is owned by {owner}; {operation} is not allowed").into(),
        Msg::CapSessionLeaseBelongsExpected { id, actual, expected } => format!("session lease for {id} belongs to {actual}, expected {expected}").into(),
        Msg::CapSessionQueryAmbiguousAcrossLocations { query, matches } => format!("session query {query} is ambiguous across {matches} locations").into(),
        Msg::CapSessionFileNotFound { path } => format!("session file not found: {path}").into(),
        Msg::CapInvalidSessionId { id, reason } => format!("invalid session id {id}: {reason}").into(),
        Msg::CapCodeRewindRequiresGitWorktree => "code rewind requires a Git worktree".into(),
        Msg::CapInsufficientFreeDiskSafeRewindNeed => "insufficient free disk for a safe rewind (need ≥2 GiB)".into(),
        Msg::CapProjectMbFilesGitOverMb { mib, limit } => format!("this project has {mib} MB of files Git does not have, over the {limit} MB a code snapshot may take, so `/rewind` restores only the conversation; list generated files and data in `.gitignore` to get code snapshots back").into(),
        Msg::CapCodeSnapshotsSessionReachedTheirMb { limit } => format!("code snapshots for this session reached their {limit} MB limit; from here on `/rewind` restores only the conversation, not the code").into(),
        Msg::CapWorkspaceChangedAfterCheckpoint { paths } => format!("workspace changed after checkpoint: {paths}").into(),
        Msg::CapRewindCompensationFailed { operation, compensation } => format!("{operation}; rewind compensation failed: {compensation}").into(),
        Msg::CapRewindLedgerPersistenceFailed { message } => format!("rewind ledger persistence failed: {message}").into(),
        Msg::CapUnsafeWorkspaceCheckpointPath { path } => format!("unsafe workspace checkpoint path: {path}").into(),
        Msg::CapFailed { operation, stderr } => format!("{operation} failed: {stderr}").into(),
        Msg::CapWorkspaceCheckpointTimedOut => "workspace checkpoint timed out".into(),
        Msg::CapWorkspaceCheckpointCancelled => "workspace checkpoint cancelled".into(),
        Msg::CapCodeRewindLostWorkspaceCheckpoint => "code rewind lost its workspace checkpoint".into(),
        Msg::CapRewindCompensationLostWorkspaceCheckpoint => "rewind compensation lost its workspace checkpoint".into(),
        Msg::CapCodeRewindCompensationLostCheckpoint => "code rewind compensation lost its checkpoint".into(),
        Msg::CapRewindPointNoCodeSnapshot => "rewind point has no code snapshot".into(),
        Msg::CapCodeRewindUnavailable => "code rewind is unavailable".into(),
        Msg::CapCodeRewindUnavailableSetupFailed { error } => format!("Code Rewind unavailable (setup failed): {error}").into(),
        Msg::CapCodeRewindWorkspaceFileRestoreTurned => "Code Rewind (workspace file restore) is turned off by ATOMCODE_CODE_REWIND; unset it to turn it back on. Conversation Rewind remains available.".into(),
        Msg::RunNoQualityEvidenceYet => "No quality evidence yet.".into(),
        Msg::RunQualitySummary { status, reason, evidence } => format!("Quality {status}: {reason}\n{evidence}").into(),
        Msg::RunQualityUnverified => "Unverified".into(),
        Msg::RunQualityVerifying => "Verifying".into(),
        Msg::RunQualityPassed => "Passed".into(),
        Msg::RunQualityFailed => "Failed".into(),
        Msg::RunQualityCancelled => "Cancelled".into(),
        Msg::RunQualityStale => "Stale".into(),
        Msg::RunQualityWaived => "Waived".into(),
        Msg::RunQualityNotRequired => "NotRequired".into(),
        Msg::AuthNoRefreshTokenLoginAgain => "No refresh_token available — please /login again".into(),
        Msg::AuthInvalidAuthTomlLoginFirst => "Invalid auth.toml — please use /login first".into(),
        Msg::AuthTokenRefreshFailedStatus { status, body } => format!("Token refresh failed ({status}): {body}").into(),
        Msg::AuthUnexpectedBrokerResponse => "Unexpected broker response — please /login again".into(),
        Msg::AuthSignerUnavailable => "signer unavailable in this build".into(),
        Msg::AuthSigningKeyDerivationFailed { error } => format!("signing-key derivation failed: {error}").into(),
        Msg::CapSetupAlreadyRunning { pid, host, start_time } => format!("Setup is already running (PID {pid} @ {host}, started {start_time}). Use --force to override.").into(),
        Msg::CapSetupLockIo { error } => format!("Setup lock io error: {error}").into(),
        Msg::CapSetupUnexpectedIo { error } => format!("Unexpected io error: {error}").into(),
        Msg::CapSetupUnexpected { error } => format!("Unexpected error: {error}").into(),
        Msg::CapSetupLockAcquireIo { error } => format!("Lock acquisition io error: {error}").into(),
        Msg::ConfigAccountHasNoApiKeyValue { id } => format!("account `{id}` has no value for its configured API key").into(),
        Msg::WebPreviewInvalidLocation => "invalid session preview location".into(),
        Msg::WebPreviewCorrupt => "session preview data is corrupt".into(),
        Msg::WebPreviewTooLarge => "session preview data is too large".into(),
        Msg::WebPreviewUnavailable => "session preview is unavailable".into(),
        Msg::CapMcpServerSatisfyRequiredExperimentalCapability { name, expected } => format!("MCP server does not satisfy required experimental capability {name} version {expected}").into(),
        Msg::CapInvalidRequiredMcpExperimentalCapabilityUse { name } => format!("invalid required MCP experimental capability {name}: use a bounded nonempty name and positive integer version").into(),
        Msg::CapTooManyRequiredMcpExperimentalCapabilities => "too many required MCP experimental capabilities (maximum 64)".into(),
        Msg::CapDshFailed { operation, status, stderr } => format!("DSH {operation} failed ({status}): {stderr}").into(),
        Msg::CapStartDshPackageManagerNodeNewer => "start DSH package manager with Node 24.9 or newer".into(),
        Msg::CapDshPackageManagerMissing { manager } => format!("DSH package manager is missing from {manager}").into(),
        Msg::CapTrustInstalledDshPackageBeforeAllowing => "Trust the installed DSH package before allowing model access".into(),
        Msg::CapInstalledPackageChangedRefreshPluginList => "The installed package changed. Refresh the plugin list.".into(),
        Msg::CapUnsupportedDshPolicyRole => "unsupported DSH policy role".into(),
        Msg::CapInvalidDshProfileBundleList => "invalid DSH profile bundle list".into(),
        Msg::CapWebClientNoCurrentContentApproval => "web client has no current content approval".into(),
        Msg::CapClientExportEscapesBundle => "client export escapes bundle".into(),
        Msg::CapInvalidClientExportPath => "invalid client export path".into(),
        Msg::CapExpectedPackageLocalClientExport => "expected package-local client export".into(),
        Msg::CapMissingClientExport => "missing client export".into(),
        Msg::CapBundleNoWebClient => "bundle has no web client".into(),
        Msg::CapBundleEscapesProfile => "bundle escapes profile".into(),
        Msg::CapBundleNotSelected => "bundle is not selected".into(),
        Msg::CapInstalledPackageNotRequestedDshBundle => "installed package is not the requested DSH bundle".into(),
        Msg::CapDshBundleNotInstalled => "DSH bundle is not installed".into(),
        Msg::CapDshProfileNoInstalledPackages => "DSH profile has no installed packages".into(),
        Msg::CapInvalidNpmDependencies => "invalid npm dependencies".into(),
        Msg::CapInvalidDshProfileRevision => "invalid DSH profile revision".into(),
        Msg::CapDshSidecarStillHoldsOldProfile => "DSH sidecar still holds the old profile".into(),
        Msg::CapDshProfileRevisionExhausted => "DSH profile revision exhausted".into(),
        Msg::CapDshProfileBeingLoadedChanged => "DSH profile is being loaded or changed".into(),
        Msg::CapDshProfileBeingChanged => "DSH profile is being changed".into(),
        Msg::CapIncompleteDshRuntime { dirs } => format!("Incomplete DSH runtime at {dirs}").into(),
        Msg::CapInvalidNpmPackageName => "invalid npm package name".into(),
        Msg::CapPublishVerifiedDshRuntime => "publish verified DSH runtime".into(),
        Msg::CapMissingDshInstallationRoot => "missing DSH installation root".into(),
        Msg::CapDshRuntimeFailedPinnedShaCheck => "DSH runtime failed its pinned SHA-256 check".into(),
        Msg::CapDshRuntimeInstallationFailed { stderr, url } => format!("DSH runtime installation failed: {stderr} ({url})").into(),
        Msg::CapIncompleteDshRuntime2 { target } => format!("Incomplete DSH runtime at {target}").into(),
        Msg::CapMissingDshRuntimeDirectory => "missing DSH runtime directory".into(),
        Msg::CapLockDshRuntimeInstallation => "lock DSH runtime installation".into(),
        Msg::RunConfigureDshNodePermissions { error } => format!("Configure DSH Node permissions: {error}").into(),
        Msg::RunNodePermissionPathsCannotContainWildcard => "Node permission paths cannot contain a wildcard".into(),
        Msg::RunExpectedDirectory { cache } => format!("Expected a directory at {cache}").into(),
        Msg::RunAtomcodeDshNodePermission => "ATOMCODE_DSH_NODE_PERMISSION must be 0 or 1".into(),
        Msg::ConfigUnknownModeSetting { id } => format!("Unknown mode setting: {id}").into(),
        Msg::ConfigModelNotSupportReasoningEffort { selection_id, effort } => format!("Model {selection_id} does not support reasoning effort {effort}").into(),
        Msg::ConfigUnknownReasoningEffort { effort } => format!("Unknown reasoning effort: {effort}").into(),
        Msg::ConfigEmptyShortcutName => "empty shortcut name".into(),
        Msg::WebExpectedHttpsDshIndex => "Expected an HTTPS DSH index".into(),
        Msg::WebMissingTrustedPackageDigest => "Missing trusted package digest".into(),
        Msg::WebLegacyToolPairingDanglingCallsEnd => "legacy tool pairing has dangling calls at end of history".into(),
        Msg::WebLegacyToolPairingDuplicateCallId { id } => format!("legacy tool pairing has a duplicate call id: {id}").into(),
        Msg::WebLegacyToolPairingDanglingCallsBefore => "legacy tool pairing has dangling calls before the next message".into(),
        Msg::WebLegacyToolPairingOrphanDuplicateResult { call_id } => format!("legacy tool pairing has an orphan or duplicate result: {call_id}").into(),
        Msg::WebLegacyToolPairingResultWithoutId => "legacy tool pairing has a result without id".into(),
        Msg::WebLegacyExceedsU32 { field } => format!("legacy {field} exceeds u32").into(),
        Msg::WebLegacyOverflowsEpochMilliseconds { field } => format!("legacy {field} overflows epoch milliseconds").into(),
        Msg::WebLegacyFilenameIdMatchStoredId { id, id2 } => format!("legacy filename id {id} does not match stored id {id2}").into(),
        Msg::WebInvalidLegacySession { id, error } => format!("invalid legacy session {id}: {error}").into(),
        Msg::WebSnapshotTurnCounterOverflow => "snapshot turn counter overflow".into(),
        Msg::WebPresentationTurnIdOverflow => "presentation turn id overflow".into(),
        Msg::WebImportedTurnIdOverflow => "imported turn id overflow".into(),
        Msg::WebNativeSessionNoMetadata { id } => format!("native session {id} has no metadata").into(),
        Msg::WebSessionQueryMatchesMultipleDamagedCatalog { query } => format!("session query {query} matches multiple damaged catalog entries").into(),
        Msg::WebInvalidProjectBucket { project_bucket } => format!("invalid project bucket {project_bucket}").into(),
        Msg::WebSessionNotFound6 { project_bucket, id } => format!("session {project_bucket}/{id} not found").into(),
        Msg::WebNativeSessionIncompatibleOwner { id, owner } => format!("native-only session {id} has incompatible owner {owner}").into(),
        Msg::WebSessionChangedRepeatedlyDuringFullLegacy { id } => format!("session {id} changed repeatedly during full legacy import; retry").into(),
        Msg::WebNativeSnapshotMessageCountExceedsU32 => "native snapshot message count exceeds u32".into(),
        Msg::WebSessionNativeSnapshotWithoutOwnershipMetadata { id } => format!("session {id} has a native snapshot without ownership metadata").into(),
        Msg::WebSessionIncompleteNativeStorageLegacySource { id } => format!("session {id} has incomplete native storage and no legacy source").into(),
        Msg::WebSessionNotFound7 { id } => format!("session {id} was not found").into(),
        Msg::WebSessionAmbiguousNativeSnapshotWithoutStorage { id } => format!("session {id} has an ambiguous native snapshot without storage ownership metadata; refusing automatic legacy cutover").into(),
        Msg::WebSessionChangedRepeatedlyDuringEmptyImport { id } => format!("session {id} changed repeatedly during empty import recovery; retry").into(),
        Msg::WebSessionChangedRepeatedlyDuringMetadataImport { id } => format!("session {id} changed repeatedly during metadata-only import; retry").into(),
        Msg::WebNativeTurnStatCountExceedsU32 => "native turn stat count exceeds u32".into(),
        Msg::WebSessionLostSnapshotDuringMetadataImport { id } => format!("session {id} lost its snapshot during metadata-only import").into(),
        Msg::WebSessionChangedOwnerDuringMetadataImport { id, owner } => format!("session {id} changed owner to {owner} during metadata-only import").into(),
        Msg::WebSessionChangedRepeatedlyDuringNativeAdoption { id } => format!("session {id} changed repeatedly during native adoption; retry").into(),
        Msg::WebSessionLostSnapshotDuringNativeAdoption { id } => format!("session {id} lost its snapshot during native adoption").into(),
        Msg::WebSessionChangedOwnerDuringNativeAdoption { id, owner } => format!("session {id} changed owner to {owner} during native adoption").into(),
        Msg::WebOwnerNativeSessionMissingPresentation { id } => format!("owner=native session {id} is missing presentation").into(),
        Msg::WebOwnerNativeSessionMissingSnapshot { id } => format!("owner=native session {id} is missing its snapshot").into(),
        Msg::WebLegacyPresentationContentNotPlainText => "legacy presentation content is not plain text".into(),
        Msg::WebLegacyPresentationRoleSupportedSchemaV1 { role } => format!("legacy presentation role {role} is not supported by schema v1").into(),
        Msg::WebLegacyPresentationPositionOutsideMessageHistory => "legacy presentation position is outside the message history".into(),
        Msg::WebLegacyWorkingDirectoryNotValidUtf => "legacy working directory is not valid UTF-8".into(),
        Msg::WebLegacyTurnIdOverflow => "legacy turn id overflow".into(),
        Msg::WebInvalidMcpConnection => "Invalid MCP connection".into(),
        Msg::WebUnsupportedMcpField => "Unsupported MCP field".into(),
        Msg::WebTransportMismatch => "Transport mismatch".into(),
        Msg::WebInvalidCommand => "Invalid command".into(),
        Msg::WebInvalidHeaderName => "Invalid header name".into(),
        Msg::WebRewriteCommentedJson => "Cannot rewrite commented JSON".into(),
        Msg::WebExpectedJsonObject => "Expected a JSON object".into(),
        Msg::WebUnexpectedTopLevelFields => "Unexpected top-level fields".into(),
        Msg::WebExpectedServerMap => "Expected a server map".into(),
        Msg::WebServers => "No servers".into(),
        Msg::WebUserServer => "Not a user server".into(),
        Msg::WebInvalidServerName => "Invalid server name".into(),
        Msg::WebServerAlreadyExists => "Server already exists".into(),
        Msg::WebInvalidSkillName => "Invalid skill name".into(),
        Msg::WebSkillAlreadyExists => "Skill already exists".into(),
        Msg::WebInvalidSkill => "Invalid skill".into(),
        Msg::WebLinkedSkillsDirectory => "Linked skills directory".into(),
        Msg::WebUserSkill => "Not a user skill".into(),
        Msg::WebLinkedMcpConfiguration => "Linked MCP configuration".into(),
        Msg::WebNotUpdateMcp => "Could not update MCP".into(),
        Msg::WebServerMissing => "Server missing".into(),
        Msg::WebInvalidMcpEntry => "Invalid MCP entry".into(),
        Msg::WebConfigurationChanged => "Configuration changed".into(),
        Msg::WebAuthenticatedDaemonRequired => "Authenticated daemon required".into(),
        Msg::WebTaskRunningTryAgainWhenFinished => "A task is running. Try again when it has finished.".into(),
        Msg::WebMcpPausedSessionResumeFirst => "MCP is paused in this session. Resume it first.".into(),
        Msg::WebSessionChangedRefreshCheckActiveSession => "The session has changed. Refresh and check the active session.".into(),
        Msg::WebServerStartChangedStatusListSays => "The server did not start or could not be changed. Its status in the list says why.".into(),
        Msg::WebSkillhubDisabled => "SkillHub disabled".into(),
        Msg::WebMarketplaceSourceMismatch => "Marketplace source mismatch".into(),
        Msg::WebSkillhubUnavailable => "SkillHub unavailable".into(),
        Msg::WebCheckOfficialMarketplaceRegistration => "Check official marketplace registration".into(),
        Msg::WebAuthenticationRequired => "Authentication required".into(),
        Msg::WebUpdateFailedCheckCatalogNetworkConnection => "Update failed. Check the catalog and network connection.".into(),
        Msg::WebSyncSkillhubCheckGitNetworkAccess => "Could not sync SkillHub. Check Git and network access.".into(),
        Msg::WebUninstallFailedRefreshList => "Uninstall failed. Refresh the list.".into(),
        Msg::WebInstallFailedSyncCatalogCheckGit => "Install failed. Sync the catalog and check Git access.".into(),
        Msg::ReviewCodeintelIndexedSourceFileSCode { indexed, max_graph_files } => format!("[codeintel] {indexed} indexed source file(s) > {max_graph_files} — code-graph tools disabled (grep only)").into(),
        Msg::ReviewBudgetRoundInjectedSoftLandingReminder { round, max } => format!("[budget] round {round}/{max}: injected soft landing reminder").into(),
        Msg::ReviewBudgetRoundInjectedFinalLandingReminder { round, max } => format!("[budget] round {round}/{max}: injected FINAL landing reminder").into(),
        Msg::CapHookTestTimedOutAfterSeconds => "Hook test timed out after 30 seconds".into(),
        Msg::CapHookTimedOutFailedStart => "Hook timed out or failed to start".into(),
        Msg::ReviewNoFindingsDiffClean => "No findings — the diff looks clean.\n".into(),
        Msg::ReviewProviderInitFailed { error } => format!("provider init failed: {error}").into(),
        Msg::ReviewRunGitFailed { error } => format!("failed to run git: {error}").into(),
        Msg::ReviewGitStepFailed { step, error } => format!("{step} failed: {error}").into(),
        Msg::ReviewShallowHistoriesDoNotMeet => "this clone is shallow and does not reach back to where the two histories meet; run `git fetch --unshallow` first".into(),
        Msg::ReviewShallowParentMissing { rev } => format!("the parent of commit {rev} is not in this clone, which is shallow; run `git fetch --unshallow` first").into(),
        Msg::ReviewGitRefEmpty => "git ref cannot be empty".into(),
        Msg::ReviewGitRefInvalid { rev, error } => format!("invalid git ref `{rev}`: {error}").into(),
        Msg::ReviewRevListCountInvalid { error } => format!("invalid git rev-list count: {error}").into(),
        Msg::TelemetryNotice => "ℹ AtomCode collects anonymous usage telemetry to improve the product.\n  Opt out: `atomcode telemetry disable`  |  Details: https://atomgit.com/atomgit_atomcode/atomcode/blob/main/docs/telemetry.md\n".into(),
        Msg::ReviewTelemetryNotice => "atomcodex is sending anonymous usage telemetry (token counts, tool/latency stats — no source code or prompt text). Opt out with DO_NOT_TRACK=1, ATOMCODE_TELEMETRY=0, --no-telemetry, or `[telemetry] enabled = false` in config.toml.".into(),
        Msg::WebKindBoolean => "a boolean".into(),
        Msg::WebKindNumber => "a number".into(),
        Msg::WebKindString => "a string".into(),
        Msg::WebNavigationNotApplied => "not applied".into(),
        Msg::WebNavigationRejected => "rejected".into(),
        Msg::WebNavigationRefused { action, verdict, reason } => format!("{action} {verdict}: {reason}").into(),
        Msg::WebGitUnresolvedConflicts => "repository has unresolved conflicts".into(),
        Msg::WebGitDiffKindChanged => "the path no longer has the requested kind of diff".into(),
        Msg::WebGitOutputTooLarge => "Git output exceeded its size limit; narrow the changes".into(),
        Msg::WebGitCommitTooLarge => "This commit is too large to show in the panel".into(),
        Msg::WebGitQueryTimedOut => "Git query failed or timed out".into(),
        Msg::WebGitActionTimedOut => "Git action failed or timed out; a leftover .git/index.lock may need removing".into(),
        Msg::WebInstallCancelled => "install cancelled".into(),
        Msg::WebAssetsNotEmbedded => "webui assets are not embedded in this binary.\nBuild the frontend first, then rebuild:\n\n    cd webui && npm install && npm run build\n    cargo build -p atomcode\n".into(),
        Msg::CapGitNotFound => "git is not installed or not on PATH. AtomCode requires git to manage plugin marketplaces. Please install git (e.g. `xcode-select --install` on macOS, `sudo apt install git` on Ubuntu) and restart AtomCode.".into(),
        Msg::ScheduleAutoDowngraded => "permission mode `auto` was downgraded to `accept_edits` for this unattended run (set allow_unattended_auto to keep `auto`)".into(),
        Msg::CapSkillPathMissing => "path does not exist".into(),
        Msg::CapSkillFrontmatterUnclosed => "frontmatter starts with `---` but has no closing `---`".into(),
        Msg::CapSkillLoaderRefused => "the loader refused it".into(),
        Msg::CapSkillLinkBroken => "its symlink target is gone".into(),
        Msg::CapSkillNotRegularFile => "it is not a regular file".into(),
        Msg::CapSkillDirMissing => "configured skill directory does not exist".into(),
        Msg::CapSkillExpectedFileOrDir => "expected a skill file or directory".into(),
        Msg::CapSkillSymlinkCycle => "skill directory symlink cycle detected".into(),
        Msg::CapSkillToolsNested => "nested allowed-tools lists are not tool names".into(),
        Msg::CapSkillToolsEntryOne => "allowed-tools list entries must each name one tool or pattern".into(),
        Msg::CapSkillToolsEntryInvalid => "invalid allowed-tools list entry".into(),
        Msg::CapSkillToolsDuplicate => "duplicate allowed-tools declaration (including allowed_tools alias)".into(),
        Msg::CapSkillAutoLoadDuplicate => "duplicate auto-load declaration; automatic loading disabled".into(),
        Msg::CapSkillAutoLoadInvalid => "invalid auto-load value (expected debugging, browser-use, implementation or off); automatic loading disabled".into(),
        Msg::CapSkillNotUtf8 => "the file is not saved as UTF-8 (it may be GBK or UTF-16); re-save it as UTF-8".into(),
        Msg::CapSkillFileNameInvalid => "invalid file name".into(),
        Msg::CapSkillDirNameInvalid => "invalid directory name".into(),
        Msg::CapSkillDisplayNameInvalid => "invalid display-name: expected at most 128 visible characters; using skill name".into(),
        Msg::SessionStoreWords { words } => words.to_string().into(),
        Msg::AcpAboutModel => "Switch provider / model".into(),
        Msg::AcpAboutStatus => "Show session status".into(),
        Msg::AcpAboutConfig => "Show config path".into(),
        Msg::AcpAboutDiff => "Show git diff".into(),
        Msg::AcpAboutUsage => "Show CodingPlan usage (tabs: current / overview / models)".into(),
        Msg::AcpAboutCost => "Show this session's token usage (any model)".into(),
        Msg::AcpAboutContext => "Show context budget breakdown".into(),
        Msg::AcpAboutCompact => "Compact conversation history".into(),
        Msg::AcpAboutUndo => "Undo a turn (memory rollback): /undo or /undo N".into(),
        Msg::AcpAboutPlan => "Switch to Plan mode (read-only exploration)".into(),
        Msg::AcpAboutBuild => "Switch to Build mode (full execution)".into(),
        Msg::AcpAboutAuto => "Switch to Auto mode (auto-approve all tools)".into(),
        Msg::AcpAboutEffort => "Model reasoning effort control (off / low / medium / high / xhigh / max)".into(),
        Msg::AcpAboutHelp => "Show this help".into(),
        Msg::AcpAboutTodo => "Show the todo list; /todo add <task> appends one, /todo clear wipes it".into(),
        Msg::AcpHintUndo => "N (optional; default 1)".into(),
        Msg::AcpHintModel => "<model id>".into(),
        Msg::AcpSessionGone => "acp: session is no longer available".into(),
        Msg::AcpContext { used, window, percent, model } => format!("context: {used}/{window} tokens ({percent}%)\nmodel: {model}").into(),
        Msg::AcpOffDefault => "off (API default)".into(),
        Msg::AcpDefault => "(default)".into(),
        Msg::AcpContextNote { used, window, percent } => format!("\ncontext: {used}/{window} tokens ({percent}%)").into(),
        Msg::AcpStatus { mode, model, cwd, effort, prompt, completion, context } => format!("mode: {mode}\nmodel: {model}\ncwd: {cwd}\nreasoning effort: {effort}\nusage: {prompt} prompt + {completion} completion tokens{context}").into(),
        Msg::AcpUsage { prompt, completion, total } => format!("prompt tokens: {prompt}\ncompletion tokens: {completion}\ntotal: {total}\n(cost requires a pricing table; see /usage)").into(),
        Msg::AcpNoPlan => "no plan yet — ask the agent to outline steps with the todo tool.".into(),
        Msg::AcpUndoNumber => "undo: N must be a number, 1 or more".into(),
        Msg::AcpUndoOnly { turns } => format!("undo: only {turns} turn(s) to go back to").into(),
        Msg::AcpUndoBefore { prompt } => format!("undo: back to before `{prompt}`").into(),
        Msg::AcpUndoOne => "undo: back one turn".into(),
        Msg::AcpUndoUnknownAnswer => "the undo gave a result this version does not know".into(),
        Msg::AcpUndoFailed { why } => format!("undo failed: {why}").into(),
        Msg::AcpCompactRequested { cwd } => format!("compact requested for {cwd}; the next request continues on the compacted context").into(),
        Msg::AcpCompactFailed { error } => format!("compact failed: {error}").into(),
        Msg::AcpNoChanges => "git diff: no changes".into(),
        Msg::AcpApplied { command, value } => format!("/{command}: {value} applied").into(),
        Msg::AcpAvailableCommands => "available commands:\n".into(),
        Msg::AcpConfigPath { path, variable } => format!("config path: {path} (set {variable} to override)").into(),
        Msg::AcpSignInAbout => "Sign in to CodingPlan in your browser.".into(),
        Msg::AcpSignInUnknownMethod => "Unknown authentication method".into(),
        Msg::AcpSignInRunning => "An authentication operation is already running".into(),
        Msg::AcpSignInStartFailed => "Could not start CodingPlan sign-in".into(),
        Msg::AcpSignInWaitFailed => "Could not wait for CodingPlan sign-in".into(),
        Msg::AcpSignInIncomplete => "CodingPlan sign-in did not complete. Check the browser or run atomcode login.".into(),
        Msg::AcpSignOutClearFailed => "Could not clear the stored login".into(),
        Msg::AcpSignOutFailed => "Could not complete sign-out".into(),
        Msg::AcpSignInReadFailed => "Could not read the stored CodingPlan login".into(),
        Msg::AcpEffortOff => "Off (API default)".into(),
        Msg::AcpEffortLow => "Low".into(),
        Msg::AcpEffortMedium => "Medium".into(),
        Msg::AcpEffortHigh => "High".into(),
        Msg::AcpEffortXhigh => "Extra high".into(),
        Msg::AcpEffortMax => "Max".into(),
        Msg::AcpUnknownMode { mode } => format!("unknown session mode `{mode}`").into(),
        Msg::AcpUnknownSession => "unknown session".into(),
        Msg::AcpSetModeFailed { error } => format!("set mode failed: {error}").into(),
        Msg::AcpUnknownEffort { effort, choices } => format!("unknown reasoning effort `{effort}`; choose one of: {choices}").into(),
        Msg::AcpEffortFailed { error } => format!("reasoning effort reload failed: {error}").into(),
        Msg::AcpModelFailed { error } => format!("model reload failed: {error}").into(),
        Msg::AcpAllowOnce => "Allow once".into(),
        Msg::AcpRejectOnce => "Reject once".into(),
        Msg::AcpAnswerQuestions => "Please answer the following questions.".into(),
        Msg::AcpToolRead => "Read".into(),
        Msg::AcpToolOpen => "Open".into(),
        Msg::AcpToolList => "List".into(),
        Msg::AcpToolImportPatch => "Import patch".into(),
        Msg::AcpToolEdit => "Edit".into(),
        Msg::AcpToolWrite => "Write".into(),
        Msg::AcpToolReplace => "Replace".into(),
        Msg::AcpToolApplyPatch => "Apply patch".into(),
        Msg::AcpToolEditFilesInParallel => "Edit files in parallel".into(),
        Msg::AcpToolDelete => "Delete".into(),
        Msg::AcpToolMove => "Move".into(),
        Msg::AcpToolSearchFor => "Search for".into(),
        Msg::AcpToolSearchTheWebFor => "Search the web for".into(),
        Msg::AcpToolFetch => "Fetch".into(),
        Msg::AcpToolRun => "Run".into(),
        Msg::AcpToolCheckCommand => "Check command".into(),
        Msg::AcpToolStopCommand => "Stop command".into(),
        Msg::AcpToolUpdatePlan => "Update plan".into(),
        Msg::AcpToolReport => "Report".into(),
        Msg::AcpProposedReplacement { before, after } => format!("Proposed replacement fragment\n\nBefore:\n{before}\n\nAfter:\n{after}").into(),
        Msg::AcpProposedFile { content } => format!("Proposed full file contents\n\n{content}").into(),
        Msg::AcpProposedSearch { search, replacement } => format!("Proposed search and replacement\n\nSearch:\n{search}\n\nReplacement:\n{replacement}").into(),
        Msg::AcpPreviewCut { text } => format!("{text}\n[Preview truncated]").into(),
        Msg::AcpCredentialBlocked => "Credential protection blocked an unsafe shell operation. Complete the authenticated step in a separate terminal and then ask AtomCode to continue, skip the blocked step, or end the task. Do not paste credentials into chat.".into(),
        Msg::AcpCompactingRequested => "Compacting conversation context (requested).".into(),
        Msg::AcpCompacting => "Compacting conversation context.".into(),
        Msg::AcpCompactNoChange => "Compaction ended without changing the conversation.".into(),
        Msg::AcpCompactionStopped => "Compaction stopped; the conversation is unchanged.".into(),
        Msg::AcpCompactionFailed => "Conversation compaction failed.".into(),
        Msg::AcpCompacted { removed, before, after } => format!("Conversation context compacted: {removed} messages removed, {before} → {after} bytes.").into(),
        Msg::AcpToolCall => "Tool call".into(),
        Msg::AcpStopProvider => "provider error".into(),
        Msg::AcpStopInternal => "internal agent error".into(),
        Msg::AcpStopTimeout => "turn timed out".into(),
        Msg::AcpStopOther => "turn ended abnormally".into(),
        Msg::AcpRetrying { seconds, attempt, of } => format!("Retrying the provider in {seconds}s (attempt {attempt} of {of}).").into(),
        Msg::AcpRateLimitedFor { seconds } => format!("Rate limited. Retrying in {seconds}s.").into(),
        Msg::AcpRateLimited => "Rate limited. Waiting to retry.".into(),
        Msg::AcpCommandOutput => "Command output\n\n".into(),
        Msg::AcpInUseResume => "session is active in another atomcode process; close it before resuming".into(),
        Msg::AcpInUseDelete => "session is active in another atomcode process; close it before deleting".into(),
        Msg::AcpResumeFailed { error } => format!("resume failed: {error}").into(),
        Msg::AcpDeleteFailed { error } => format!("delete failed: {error}").into(),
        Msg::AcpAgentStopped => "acp: kernel agent is no longer running".into(),
        Msg::AcpModelMissing { model } => format!("model `{model}` is not available").into(),
        Msg::CliStarting => "\n  Starting AtomCode...\n".into(),
        Msg::CliUserName { name } => format!("  Name: {name}").into(),
        Msg::CliUserEmail { email } => format!("  Email: {email}").into(),
        Msg::CliLoadedHooks => "\nLoaded Hooks:".into(),
        Msg::CliHookConfigFiles => "\nHook Config Files:".into(),
        Msg::CliDocumentation => "\nDocumentation:".into(),
        Msg::CliHookEvent => "Event".into(),
        Msg::CliHookCount => "Count".into(),
        Msg::CliHookTotal => "Total".into(),
        Msg::CliHookCommand { command } => format!("  Command:   {command}").into(),
        Msg::CliHookTimeout { ms } => format!("  Timeout:   {ms} ms").into(),
        Msg::CliHookMatcher { matcher } => format!("  Matcher:   {matcher}").into(),
        Msg::CliHookResult => "📋 Result:".into(),
        Msg::CliHookDuration { time } => format!("  Duration:  {time}").into(),
        Msg::CliHookStatus { status, detail } => format!("  Status:    {status} ({detail})").into(),
        Msg::CliHookSuccess => "✅ SUCCESS".into(),
        Msg::CliHookBlock => "⛔ BLOCK".into(),
        Msg::CliHookFailure => "❌ FAILURE".into(),
        Msg::CliHooksCount { hooks } => format!("{hooks} hooks").into(),
        Msg::CliHooksOne => "1 hook".into(),
        Msg::CliHooksDisabled { counts, disabled } => format!("{counts}, {disabled} disabled").into(),
        Msg::CliHooksFileLoaded { label, path, counts } => format!("  ✓ {label} {path}  ({counts})").into(),
        Msg::CliHooksGlobal => "Global:  ".into(),
        Msg::CliHooksProject => "Project: ".into(),
        Msg::CliMarketplaceLine { name, source, commit, plugins } => format!("  {name}  {source}  {commit}  ({plugins} plugins)").into(),
        Msg::CliLatestVersion { version } => format!("==> Latest: {version}").into(),
        Msg::CliVerifying => "\n==> Verifying SHA256".into(),
        Msg::AcpEffort => "Reasoning effort".into(),
        Msg::ScheduleStatusWord { code } => code.to_string().into(),
        Msg::CliScheduleLine { id, title, next, last, state, registration } => format!("  {id} | {title} | next:{next} | last:{last} | {state} | {registration}").into(),
        Msg::CliScheduleOn => "on".into(),
        Msg::CliScheduleOff => "off".into(),
        Msg::CliScheduleEnabled { id } => format!("  Enabled task {id}").into(),
        Msg::CliScheduleDisabled { id } => format!("  Disabled task {id}").into(),
        Msg::CliScheduleStarted { at, run } => format!("{at} · Started · {run}").into(),
        Msg::PlanStatusWord { code } => code.to_string().into(),
        Msg::CliPlanLine { plan, expires } => format!("CodingPlan {plan} (expires {expires})").into(),
        Msg::CliPlanStatus { status } => format!("CodingPlan: {status}").into(),
        Msg::CliPlanWindow { hours, metric, percent, resets } => format!("{hours}h {metric}  {percent}% used  resets {resets}").into(),
        Msg::CliPlanWindowUsedUp { hours, metric, percent, resets } => format!("{hours}h {metric}  {percent}% used (exhausted)  resets {resets}").into(),
        Msg::CliFindingCounts { findings, p0, p1, p2, p3 } => format!("{findings} finding(s): {p0} P0, {p1} P1, {p2} P2, {p3} P3\n\n").into(),
        Msg::ReviewActivity => "review".into(),
        Msg::ReviewActivityFindings { findings } => format!("{findings} findings").into(),
        Msg::ReviewActivityFindingOne => "1 finding".into(),
        Msg::ReviewActivityReporting => "reporting finding".into(),
        Msg::ReviewActivityPreparing => "preparing diff".into(),
        Msg::ReviewActivityAnalyzing { files } => format!("analyzing {files} file(s)").into(),
        Msg::ReviewActivityFinished { seconds } => format!("finished in {seconds}s").into(),
        Msg::ReviewActivityIncomplete { seconds } => format!("incomplete in {seconds}s").into(),
        Msg::ReviewActivityVerifying { findings } => format!("verifying {findings} finding(s)").into(),
        Msg::ReviewActivityBatch { at, of } => format!("batch {at}/{of}").into(),
        Msg::ReviewActivityRetryPart { batch, at, of } => format!("{batch}, retry part {at}/{of}").into(),
        Msg::TuiSpecLine { seq, bytes, note } => format!("#{seq} · {bytes} bytes · {note}").into(),
        Msg::TuiSpecBudget { title, used, budget } => format!("{title} · {used} / {budget} bytes").into(),
}
}

#[cfg(test)]
mod codingplan_crypto_tests {
    use super::*;
    use crate::product::Msg;

    #[test]
    fn en_official_build_required_mentions_releases() {
        let s = en(Msg::CpOfficialBuildRequired);
        assert!(s.contains("official"));
        assert!(s.contains("releases"));
    }

    #[test]
    fn en_stale_clock_mentions_system_time() {
        let s = en(Msg::CpSignStaleClockSkew);
        assert!(s.to_lowercase().contains("clock") || s.to_lowercase().contains("time"));
    }

    #[test]
    fn en_replay_persisted_is_non_empty() {
        let s = en(Msg::CpSignReplayPersisted);
        assert!(!s.is_empty());
    }

    #[test]
    fn en_version_too_old_mentions_upgrade() {
        let s = en(Msg::CpSignVersionTooOld);
        assert!(s.to_lowercase().contains("upgrade") || s.to_lowercase().contains("update"));
    }

    #[test]
    fn en_upgrade_required_is_non_empty() {
        let s = en(Msg::CpUpgradeRequired);
        assert!(!s.is_empty());
    }

    #[test]
    fn en_conhost_scroll_hint_recommends_windows_terminal() {
        let s = en(Msg::ConhostScrollHint);
        assert!(s.contains("Windows Terminal"));
        assert!(s.to_lowercase().contains("scroll"));
    }
}

/// Render the outcome the caller already measured: `reload_plugins` runs
/// immediately before this toast, so the skills ARE loaded by the time it
/// prints. The previous text ("Run /reload-plugins to apply") was wrong twice
/// over — it named a slash command that does not exist, to ask for work that
/// had already happened — and it threw away all three counts it was handed.
fn plugin_reload_summary(loaded: usize, skipped: usize, show_details_hint: bool) -> String {
    let mut out = format!("{loaded} skill(s) loaded");
    if skipped > 0 {
        out.push_str(&format!(", {skipped} skipped"));
    }
    if show_details_hint {
        out.push_str(" (Ctrl+O for details)");
    }
    out
}
