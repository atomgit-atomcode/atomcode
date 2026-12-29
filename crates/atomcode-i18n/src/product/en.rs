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
            format!(
                "This model cannot be used right now (HTTP {code}): the server has no endpoint for it — most likely taken down, renamed or no longer free, or unable to serve what this request needs (such as tool calls). Switch with /model.{said}"
            )
            .into()
        }
        Msg::ChatUpstreamErrorBody { url, detail } => format!(
            "The upstream answered with an error instead of a stream: {detail} (POST {url}). Most likely a temporary outage or rate limit; try again shortly."
        )
        .into(),
        Msg::ProviderContentBlocked { output, detail } => {
            let (what, reword) = match output {
                Some(true) => (
                    "this reply (it judged the model's output may contain inappropriate content)",
                    "rephrase, or ask it not to paste whole files, configs or logs",
                ),
                Some(false) => (
                    "this request (it judged what was sent may contain inappropriate content)",
                    "remove or reword what may have been misjudged (long logs, sensitive terms) and send again",
                ),
                None => (
                    "this exchange",
                    "rephrase, or remove what may have been misjudged and send again",
                ),
            };
            format!(
                "The model provider's content moderation blocked {what} — the provider's call, not an atomcode error. \
                 You can: 1) simply send it again (the model words it differently each time, and it often passes); \
                 2) {reword}; 3) use /model to switch to a model from another provider. Original error: {detail}"
            )
            .into()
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
            format!(
                "The upstream did not answer with a stream: POST {url} returned no streamed data (content-type: {content_type}); it began with: {head}. A base_url missing its version path (such as /v1 or /v4) lands the request on a gateway's web page or another endpoint{try_it}; check this provider's base_url."
            )
            .into()
        }
        Msg::ChatAuthExpired =>
            "Authentication expired — please run /login to sign in again".into(),
        Msg::ChatFreshAuthRejected { detail } =>
            format!("The server refused a login credential that was just refreshed (HTTP 401), so the problem may be on its side. Try again shortly; if it keeps happening, run /login. The server said: {detail}").into(),
        Msg::NetworkConnectHint => "Connection failed. Check your network, firewall and proxy settings (/proxy or HTTPS_PROXY), then retry /login.".into(),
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
        Msg::MemoryKnowledgeReview { path, state } => format!("\n### Knowledge index\n\n{path}\n\n{state}; linked file contents are not injected.\n").into(),
        Msg::MemoryIndexIncluded => "Routing index included".into(),
        Msg::MemoryIndexNotIncluded => "Not injected (missing, empty, unreadable, or over budget)".into(),
        Msg::MemoryIndexLimited => "\nIndex shortened or omitted; read the complete index on demand.\n".into(),
        Msg::MemorySessionLogged { present, matches } => format!("## Session-logged memory\n\nPresent in projected context: {present}. Matches latest disk preview: {matches}.\n\n").into(),
        Msg::MemoryInjectionDisabled => "Memory injection is disabled for this runtime.\n\n".into(),
        Msg::MemoryNotLoggedYet => "No memory injection has been logged yet. Prepared first-turn payload (frozen at runtime mount):\n\n".into(),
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
        Msg::HelpAvailableCommands =>
            "  Available commands:\n".into(),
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
        Msg::DirectoryReviewRequired => "Restricted project. This step needs its own approval. To lift the restriction, enter /trust allow in the AtomCode terminal.".into(),
        Msg::ProjectCodeWarning { hooks, skills, rules } => format!("[trust] Inactive project permissions · hooks {hooks} · skills with shell commands {skills} · allow rules {rules}. Deny rules still apply. Review with `atomcode trust`, then start a new session.").into(),
        Msg::TrustRuns => "runs:".into(),
        Msg::TrustPreauthorizes => "preauthorizes tools:".into(),
        Msg::TrustAllows => "allows without asking:".into(),
        Msg::TrustRemoved => "Authorization removed for".into(),
        Msg::TrustNothing => "Nothing was authorized for".into(),
        Msg::TrustNone => "No project hooks, skills or permission rules here ask to run commands.".into(),
        Msg::TrustFiles => "Commands and permissions brought by".into(),
        Msg::TrustAuthorized => "authorized".into(),
        Msg::TrustNotAuthorized => "NOT authorized".into(),
        Msg::TrustAll => "Everything here is already authorized.".into(),
        Msg::TrustExplain => "These commands will run as you without further prompts and the allow rules will take effect. Authorization applies to the exact files above. Changes to scripts they call are not checked.".into(),
        Msg::TrustNeedsTerminal => "not authorized: run this in a terminal, or pass --yes".into(),
        Msg::TrustConfirm => "Authorize? [y/N]".into(),
        Msg::TrustCancelled => "not authorized".into(),
        Msg::TrustGranted => "Authorized. Start a new session for it to take effect.".into(),
        Msg::AnsiTerminalRequired =>
            "This terminal cannot display the TUI. Use an ANSI-capable terminal such as Windows Terminal, or run with -p for headless mode.".into(),
        Msg::ClassicScreenRetired =>
            "The classic screen has been retired. Using the current TUI; change [ui] screen to rows.".into(),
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
        Msg::McpStatusBlockedUntrusted => "held back: this project is not trusted".into(),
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
                "  {count} server(s) blocked because this project is untrusted.\n  Run /mcp trust to load this project's MCP servers.\n"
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
        Msg::PluginHooksUntrusted { count, names: _ } => format!(
            "Hooks from {count} plugin(s) need authorization and will not run. Enter /plugin to review and trust."
        ).into(),
        Msg::PluginHooksIncompatible { count } => format!(
            "Hooks from {count} plugin(s) are incompatible and will not run. Run atomcode hooks list for details; trusting again will not fix them."
        ).into(),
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
        Msg::OverflowSummaryDone => "summary completed".into(),
        Msg::CompactSummaryFailed => "AI summary failed or returned an invalid/incomplete answer".into(),
        Msg::CompactSummaryTimedOut => "AI summary first-response or idle timeout".into(),
        Msg::CompactSummaryContextExceeded => "AI summary input cannot fit the model window".into(),
        Msg::CompactSummaryIncomplete => "AI summary was empty, truncated, or incomplete".into(),
        Msg::CompactSummaryAuthenticationFailed => "AI summary authentication or access denied; check credentials and model access".into(),
        Msg::CompactSummaryRequestRejected => "AI summary request rejected; check model, parameters, quota or service restrictions".into(),
        Msg::CompactSummaryRateLimited => "AI summary rate limited; wait before retrying".into(),
        Msg::CompactSummaryRequestFailed => "AI summary request failed after bounded retries".into(),
        Msg::CompactNotSmaller => "The proposed compaction did not reduce context".into(),
        Msg::CompactNotSmallerRetained => "Nothing to compact yet (a summary would not be smaller than the history it replaces); history unchanged.".into(),
        Msg::CompactDiagnosticRetained { reason, before, after } => format!("{reason}; history retained unchanged ({before} → {after} text bytes). Address the cause above before retrying /compact; check logs for diagnostics.").into(),
        Msg::CompactSummaryModelReplaced { model, reason } => format!("Summary model {model} did not write this summary; the conversation model does instead: {reason}").into(),
        Msg::CompactDiagnosticReduced { reason, before, after } => format!("{reason}; only tool output was folded ({before} → {after} text bytes). Conversation history retained.").into(),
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
        Msg::CmdSkillReload { name, turn } => format!("{name} was used in turn {turn}; this invocation will inject it again.").into(),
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
        Msg::BypassWarningBanner =>
            "\u{26a0} --dangerously-skip-permissions is active. Tool calls are auto-approved unless explicit confirmation is required.\n".into(),
        Msg::BypassWarningHeadless =>
            "[headless] --dangerously-skip-permissions is active. Calls requiring explicit confirmation will be denied.".into(),

        Msg::AdminWarningBanner =>
            "\x1b[33m\u{26a0} Warning: Running with Administrator privileges.\n   The model may have access to system files.\n   Consider running without elevation, inside a scoped working directory.\x1b[39m\n".into(),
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
        Msg::PreviewSaid => "you:".into(),
        Msg::PreviewAnswered => "it:".into(),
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
        Msg::BgNoRuntimeClient => "background slot has no runtime client".into(),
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
        Msg::StreamRecoveryRunning { attempt, max_attempts } => format!(
            "stream interrupted; safely continuing from saved progress ({attempt}/{max_attempts})…"
        )
        .into(),
        Msg::StreamRecoveryPreserved { max_recoveries } => format!("Model response interrupted. Received content was preserved; attempting to continue (up to {max_recoveries} automatic recoveries per turn).").into(),
        Msg::StreamRecoveryRetry { attempt, max_recoveries, delay_secs } => format!("Connection interrupted; progress preserved. Continuing in {delay_secs}s ({attempt}/{max_recoveries}); press Esc to cancel.").into(),
        Msg::StreamRecoveryExhausted { max_recoveries: 0 } => "Automatic recovery is disabled. Safely preservable content was kept. Check the connection or model service, then send 'continue'.".into(),
        Msg::StreamRecoveryExhausted { max_recoveries } => format!("Automatic recovery reached this turn's limit ({max_recoveries}). Safely preservable content was kept. Check the connection or model service, then send 'continue'. If the conversation is long, running /compact first shrinks the request body, which helps on a weak network.").into(),
        Msg::StreamRecoveryUnsafeTools => "Response interrupted with incomplete or unconfirmed tool output; automatic recovery stopped to avoid duplicate execution. Safely preservable content was kept. Check tool results before continuing.".into(),
        Msg::StreamRecoveryNoProgress => "Response interrupted without enough safe progress to continue; no automatic continuation was attempted. Check the connection or model service and retry.".into(),
        Msg::StreamRecoverySucceeded => "✓ recovered from the interrupted stream".into(),
        Msg::ContextFromPeer => "said to the agent by".into(),
        Msg::ContextFromMemory => "from memory".into(),
        Msg::ContextFromReminder => "runtime note".into(),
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
        Msg::ApiErrorRetrying { reason, seconds, attempt, max } => format!("API error {reason}; retrying in {seconds}s ({attempt}/{max})...").into(),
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
        Msg::GitAuthRegistered { registered, pending_cleanup } => format!("Registered keys: {registered}; disabled registrations awaiting cleanup: {pending_cleanup}").into(),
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
        Msg::ReasoningLoopStopped => "The model's reasoning repeated itself again, so generation stopped. Change the prompt or the model and try again.".into(),
        Msg::ReasoningLoopBudgetSpent => "The model's reasoning is repeating itself; stopped, because this turn's automatic recovery is used up.".into(),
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
        Msg::GoalRoundsSpentOf { max } => format!("round budget used up ({max} rounds) · send a message to go on").into(),
        Msg::GoalRoundsSpent => "round budget used up · send a message to go on".into(),
        Msg::GoalTimeSpent => "time limit reached · send a message to go on".into(),
        Msg::GoalStoppedFor { why } => format!("stopped ({why}) · send a message to go on").into(),
        Msg::GoalRecheckNotMet { verdict } => format!("Evaluated again: the goal is not met yet. {verdict}. Check it, then send a message to go on with the main task.").into(),
        Msg::GoalNoReport => "This session has no goal report.".into(),
        Msg::GoalNothingToRecheck => "There is no finished work to evaluate again; check it and go on with the main task first.".into(),
        Msg::GoalAwaitingAnswers => "Waiting for your answers. This round had no other work, so the goal has stopped going on by itself. See /goal questions.".into(),
        Msg::GoalQuestionsFull => "Too many questions are waiting, so this one was not kept, and nothing was chosen for you. Answer the ones in /goal questions.".into(),
        Msg::GoalQuestionKept { id } => format!("The question went unanswered for too long; the goal may go on with other work. /goal questions lists what is waiting, and /goal answer {id} <answer> answers this one. No answer does not count as consent.").into(),
        Msg::GoalKeptOnExit => "The runtime ended and the goal is kept. After resuming the session, check where the work stands before going on.".into(),
        Msg::GoalCheckpointUnavailable { error } => format!("The goal's checkpoint is unavailable, so it has stopped going on by itself: {error}").into(),
        Msg::GoalRestoreUnavailable { error } => format!("The goal's saved state is unavailable: {error}").into(),
        Msg::GoalCheckpointNotSaved { error } => format!("The goal's checkpoint could not be saved: {error}").into(),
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
        Msg::FollowUpCleared => "Follow-up cleared: your new message takes priority.".into(),
        Msg::FollowUpSkipped => "Follow-up skipped: the task did not finish normally, or still has work pending.".into(),
        Msg::FollowUpUnconfirmed { id, error } => format!("The start of the follow-up was not confirmed; see history {id}: {error}").into(),
        Msg::RecoveryTasksUnavailable => "The task list is unavailable; check it before going on.".into(),
        Msg::RecoveryTasks { completed, active, pending } => format!("Task list (last recorded): {completed} completed, {active} in progress, {pending} pending.").into(),
        Msg::RecoveryTaskActive { task } => format!("- in progress: {task}").into(),
        Msg::RecoveryTaskPending { task } => format!("- pending: {task}").into(),
        Msg::RecoveryTasksMore { n } => format!("{n} more unfinished not shown.").into(),
        Msg::ModelWindowExceeded { percent } => format!("The context takes about {percent}% of the new model's window; automatic compaction will be tried before the next request.").into(),
        Msg::ModelWindowPastThreshold { percent } => format!("The context is past the compaction threshold (about {percent}% of the new model's window); automatic compaction will be tried before the next request.").into(),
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
        Msg::ProviderToolArgsTooLarge => "The tool call arguments passed the safety limit; the response was stopped and the incomplete call was not run.".into(),
        Msg::ProviderToolDeltasTooMany => "The tool call came in more pieces than the safety limit; the response was stopped and the incomplete call was not run.".into(),
        Msg::ProviderOutputFiltered => "The model's output was cut off by content filtering; the incomplete response was not taken as finished.".into(),
        Msg::ProviderFinishUnknown => "The model ended with a reason that does not confirm success; the incomplete response was not taken as finished.".into(),
        Msg::ProviderStreamEndedEarly { missing } => format!("The model's response stream ended before it was finished (no {missing}); what had arrived was kept.").into(),
        Msg::ProviderNeedsResponses { model } => format!("{model} needs OpenAI Responses to call tools; change the connection protocol to openai-responses.").into(),
        Msg::ProviderEffortUnsupported => "This model does not take a reasoning effort; it is now off for this session. Please send again.".into(),
        Msg::ProviderBodyTooLarge { actual, limit } => format!("The request body is over the gateway's 20MB limit: {actual} bytes, limit {limit}. It was stopped before sending. Compact the history with /compact, attach less, or have tools read output in parts; sending it again as it is will not help.").into(),
        Msg::ProviderConnectionDropped => "Connection lost: the remote end closed or reset it. ".into(),
        Msg::ProviderConnectionDroppedAfter { attempts } => format!("Connection lost: the remote end closed or reset it, and {attempts} automatic reconnects failed. You can try again. ").into(),
        Msg::ProviderReplyInterrupted => "Response interrupted: it was not replayed, so that no output or tool call happens twice; the part that could be kept safely was kept. No new session is needed: reply, for example “continue”, and the model goes on from there. ".into(),
        Msg::ProviderTlsNotClosed => "The TLS connection was not closed properly; check the network, the proxy or the server's connection. ".into(),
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
        Msg::SessionRecovered { replies, results, unknown } => format!("The last turn did not end normally; its saved output and records were restored. Tools with no recorded result are in an unknown state: check before going on, so that nothing runs twice.\nRestored: {replies} saved replies, {results} tool results, {unknown} with an unknown result.").into(),
        Msg::SessionRecoveredLastTool { name } => format!("Last confirmed tool: {name}.").into(),
        Msg::SessionRecoveredUnknown { names, more } => {
            let more = if more { " and more" } else { "" };
            format!("Calls with an unknown result: {names}{more}.").into()
        },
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
        Msg::WebuiRelayNotHere => "The relay cannot be started from the web page on this host".into(),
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
        Msg::ModelTemporaryUntilModeChange => "Temporary model/effort selection; entering a configured mode reapplies its binding.".into(),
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
