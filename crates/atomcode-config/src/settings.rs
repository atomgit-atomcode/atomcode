//! UI-neutral catalog for safely editable settings.
//!
//! The catalog deliberately contains no model, provider, account, endpoint, or
//! credential fields. The one address in it, the model proxy's, may carry an
//! account; [`SettingSpec::value`] hides it. Drivers can render it without learning the full `Config`
//! schema, while writes remain document-level patches through `ConfigStore`.
//! The one current-model setting exposed by `/config` uses the explicit helper
//! below instead of entering the static catalog, because its TOML path depends
//! on whether the active selection uses the legacy or account/model schema.

use crate::i18n::{t, Msg};
use anyhow::{bail, Result};
use toml_edit::{value, DocumentMut, Item, Table, TableLike};

use crate::Config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    Boolean,
    OptionalBoolean,
    Integer { min: i64, max: i64 },
    Choice(&'static [&'static str]),
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyPolicy {
    ImmediateUi,
    NextTurn,
    AgentReassemble,
    CapabilityReprepare,
    NextStartup,
    NextWebuiStart,
}

#[derive(Clone, Copy, Debug)]
pub struct SettingSpec {
    pub id: &'static str,
    pub path: &'static [&'static str],
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub aliases: &'static [&'static str],
    pub kind: SettingKind,
    pub apply: ApplyPolicy,
}

impl SettingSpec {
    /// The label, in the language in force.
    ///
    /// Both labels were here from the start and every caller reached for
    /// `label_zh`, so an English session read a settings panel in Chinese. One
    /// accessor rather than three `if` at three call sites: the front ends and
    /// the host contract all ask the same question.
    pub fn label(&self) -> &'static str {
        match crate::i18n::current_locale() {
            crate::locale::Locale::ZhCn => self.label_zh,
            crate::locale::Locale::En => self.label_en,
        }
    }
}

/// The catalog as an agent reads it: which file, what each setting accepts, and
/// when a change takes effect.
///
/// Rendered from [`SETTINGS`] itself, next to it, so a setting that is added,
/// renamed or retired changes this answer without anyone remembering to.
pub fn describe_catalog(config_file: &std::path::Path) -> String {
    let mut out = format!(
        "User settings live in `{}`. {} of them are safely editable; each line is \
         `id — label (aliases) : accepted values → when it takes effect`.\n\n\
         Note what is deliberately absent: model, provider, account, endpoint and \
         credentials are NOT in this catalog — see the `operations` aspect for how \
         the model is chosen.\n",
        config_file.display(),
        SETTINGS.len(),
    );
    for spec in SETTINGS {
        let values = match spec.kind {
            SettingKind::Boolean => "true | false".to_string(),
            SettingKind::OptionalBoolean => "true | false | unset".to_string(),
            SettingKind::Integer { min, max } => format!("{min}..={max}"),
            SettingKind::Choice(options) => options.join(" | "),
            SettingKind::Text => "text".to_string(),
        };
        out.push_str(&format!(
            "\n  {} — {} / {}{} : {} → {:?}",
            spec.id,
            spec.label_en,
            spec.label_zh,
            if spec.aliases.is_empty() {
                String::new()
            } else {
                format!(" ({})", spec.aliases.join(", "))
            },
            values,
            spec.apply,
        ));
    }
    out
}

const TODO_EAGERNESS: &[&str] = &["auto", "preferred", "always"];
const THEMES: &[&str] = &["auto", "dark", "light"];
const LANGUAGES: &[&str] = &["auto", "en", "zh_CN"];
const SHELL_GUARD_POLICIES: &[&str] = &["prompt", "strict", "off"];
const BASH_TIMEOUT_ACTIONS: &[&str] = &["background", "kill"];
const SUBAGENT_LEVELS: &[&str] = &["off", "read-only", "accept-edits", "auto"];
const MODE_SWITCH_KEYS: &[&str] = &["shift_tab", "tab"];
const PROXY_MODES: &[&str] = &["follow_system", "no_proxy", "default_proxy"];
const MODEL_PROXY_MODES: &[&str] = &["inherit", "follow_system", "no_proxy", "default_proxy"];
const SCROLLBARS: &[&str] = &["auto", "always", "hidden"];

pub static SETTINGS: &[SettingSpec] = &[
    SettingSpec {
        id: "webui.port",
        path: &["webui", "port"],
        label_en: "WebUI port (0 = automatic)",
        label_zh: "WebUI 端口（0 = 自动分配）",
        aliases: &["port", "listen", "端口"],
        kind: SettingKind::Integer { min: 0, max: 65535 },
        apply: ApplyPolicy::NextWebuiStart,
    },
    SettingSpec {
        id: "webui.host",
        path: &["webui", "host"],
        label_en: "WebUI bind address",
        label_zh: "WebUI 绑定地址",
        aliases: &["host", "bind", "监听", "绑定地址"],
        kind: SettingKind::Text,
        apply: ApplyPolicy::NextWebuiStart,
    },
    SettingSpec {
        id: "permissions.default_mode",
        path: &["permissions", "default_mode"],
        label_en: "Default execution mode (new runtime)",
        label_zh: "默认执行模式（下次启动生效）",
        aliases: &["mode", "permissions", "模式", "权限"],
        kind: SettingKind::Choice(&["build", "plan", "accept-edits", "auto"]),
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "permissions.automation_approval",
        path: &["permissions", "automation_approval"],
        label_en: "Schedule change approval (inherit: no prompt only in Auto)",
        label_zh: "定时任务变更审批（inherit 仅在 auto 下免确认）",
        aliases: &["schedule", "automation", "定时任务", "自动化"],
        kind: SettingKind::Choice(&["always", "inherit"]),
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "compaction.token_limit",
        path: &["compaction", "token_limit"],
        label_en: "Automatic compaction token budget",
        label_zh: "自动压缩 token 预算",
        aliases: &["context", "compact", "上下文"],
        kind: SettingKind::Integer {
            min: 1,
            max: 4_294_967_295,
        },
        apply: ApplyPolicy::AgentReassemble,
    },
    SettingSpec {
        id: "compaction.stub_recent_budget",
        path: &["compaction", "stub_recent_budget"],
        label_en: "Recent tool-output budget (tokens)",
        label_zh: "近期工具输出保留预算（token）",
        aliases: &["stub", "compact", "打桩", "上下文"],
        kind: SettingKind::Integer {
            min: 1,
            max: 4_294_967_295,
        },
        apply: ApplyPolicy::AgentReassemble,
    },
    bool_setting(
        "auto_update",
        &["auto_update"],
        "Auto update",
        "自动更新",
        &["upgrade"],
        ApplyPolicy::NextStartup,
    ),
    bool_setting(
        "keep_interrupted_context",
        &["keep_interrupted_context"],
        "Keep interrupted context",
        "保留中断上下文",
        &["cancel", "undo"],
        ApplyPolicy::AgentReassemble,
    ),
    bool_setting(
        "tools.search.respect_gitignore",
        &["tools", "search", "respect_gitignore"],
        "Respect search ignore rules",
        "搜索遵守忽略规则",
        &["search", "glob", "grep"],
        ApplyPolicy::CapabilityReprepare,
    ),
    bool_setting(
        "tools.search.include_hidden",
        &["tools", "search", "include_hidden"],
        "Search hidden files",
        "搜索隐藏文件",
        &["search", "glob", "grep"],
        ApplyPolicy::CapabilityReprepare,
    ),
    bool_setting(
        "tools.search.follow_symlinks",
        &["tools", "search", "follow_symlinks"],
        "Follow directory links in search",
        "搜索跟随目录链接",
        &["search", "glob", "grep"],
        ApplyPolicy::CapabilityReprepare,
    ),
    SettingSpec {
        id: "tools.search.timeout_secs",
        path: &["tools", "search", "timeout_secs"],
        label_en: "Search time limit (seconds)",
        label_zh: "搜索超时（秒）",
        aliases: &["search", "glob", "grep"],
        kind: SettingKind::Integer { min: 1, max: 300 },
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "tools.search.max_entries",
        path: &["tools", "search", "max_entries"],
        label_en: "Search entry limit",
        label_zh: "搜索扫描数量上限",
        aliases: &["search", "glob", "grep"],
        kind: SettingKind::Integer {
            min: 1,
            max: 1000000,
        },
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "tools.search.threads",
        path: &["tools", "search", "threads"],
        label_en: "Grep threads",
        label_zh: "Grep 线程数",
        aliases: &["search", "grep", "parallel"],
        kind: SettingKind::Integer { min: 1, max: 8 },
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "tools.mcp.tool_search",
        path: &["tools", "mcp", "tool_search"],
        label_en: "MCP tool schema search",
        label_zh: "MCP 工具 schema 按需加载",
        aliases: &["lazy", "defer", "schema"],
        kind: SettingKind::Choice(&["auto", "on", "off"]),
        apply: ApplyPolicy::CapabilityReprepare,
    },
    bool_setting(
        "tools.todo.enabled",
        &["tools", "todo", "enabled"],
        "Todo tool",
        "Todo 工具",
        &["task list"],
        ApplyPolicy::CapabilityReprepare,
    ),
    bool_setting(
        "tools.atomgit.tool_search",
        &["tools", "atomgit", "tool_search"],
        "On-demand built-in tool schemas",
        "内置低频工具按需加载",
        &["lazy", "schema", "builtin_search", "atomgit"],
        ApplyPolicy::CapabilityReprepare,
    ),
    bool_setting(
        "tools.atomgit.enabled",
        &["tools", "atomgit", "enabled"],
        "AtomGit tools",
        "AtomGit 工具",
        &["atomgit", "REST"],
        ApplyPolicy::CapabilityReprepare,
    ),
    SettingSpec {
        id: "tools.todo.eager",
        path: &["tools", "todo", "eager"],
        label_en: "Todo eagerness",
        label_zh: "Todo 积极度",
        aliases: &["plan", "always"],
        kind: SettingKind::Choice(TODO_EAGERNESS),
        apply: ApplyPolicy::AgentReassemble,
    },
    bool_setting(
        "coding.architecture_topology",
        &["coding", "architecture_topology"],
        "ATI read-only architecture analysis",
        "ATI 只读架构分析",
        &["ATI", "architecture", "topology", "架构", "文件放置"],
        ApplyPolicy::CapabilityReprepare,
    ),
    SettingSpec {
        id: "coding.auto_review",
        path: &["coding", "auto_review"],
        label_en: "Automatic pre-handoff review",
        label_zh: "任务完成前自动评审",
        aliases: &["review", "评审", "自动评审"],
        kind: SettingKind::Boolean,
        apply: ApplyPolicy::AgentReassemble,
    },
    SettingSpec {
        id: "coding.max_rounds",
        path: &["coding", "max_rounds"],
        label_en: "Turn max rounds",
        label_zh: "单回合最大轮数",
        aliases: &["rounds"],
        kind: SettingKind::Integer { min: 0, max: 10000 },
        apply: ApplyPolicy::AgentReassemble,
    },
    SettingSpec {
        id: "coding.max_reasoning_continuations",
        path: &["coding", "max_reasoning_continuations"],
        label_en: "Reasoning-only stop retries (0 = off)",
        label_zh: "纯思考结束后的恢复次数（0 = 关闭）",
        aliases: &["reasoning", "recovery", "retry", "思考", "恢复", "重试"],
        kind: SettingKind::Integer {
            min: 0,
            max: crate::config::MAX_REASONING_STOP_RETRIES as i64,
        },
        apply: ApplyPolicy::AgentReassemble,
    },
    SettingSpec {
        id: "coding.shell_guard_policy",
        path: &["coding", "shell_guard_policy"],
        label_en: "Shell safety policy",
        label_zh: "Shell 安全策略",
        aliases: &["安全", "凭据", "credential", "shell"],
        kind: SettingKind::Choice(SHELL_GUARD_POLICIES),
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "coding.bash_timeout_action",
        path: &["coding", "bash_timeout_action"],
        label_en: "When a command times out (keep in background / kill)",
        label_zh: "命令超时后（background 转后台 / kill 停止）",
        aliases: &["timeout", "background", "bash", "超时", "后台"],
        kind: SettingKind::Choice(BASH_TIMEOUT_ACTIONS),
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "subagent.codex",
        path: &["subagent", "codex"],
        label_en: "Codex subagent",
        label_zh: "Codex 子代理",
        aliases: &["codex", "外部", "external"],
        kind: SettingKind::Choice(SUBAGENT_LEVELS),
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "subagent.claude",
        path: &["subagent", "claude"],
        label_en: "Claude Code subagent",
        label_zh: "Claude Code 子代理",
        aliases: &["claude", "cc", "外部", "external"],
        kind: SettingKind::Choice(SUBAGENT_LEVELS),
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "loop_config.max_rounds",
        path: &["loop_config", "max_rounds"],
        label_en: "Loop max rounds",
        label_zh: "循环最大轮数",
        aliases: &["loop"],
        kind: SettingKind::Integer { min: 0, max: 10000 },
        apply: ApplyPolicy::NextTurn,
    },
    SettingSpec {
        id: "network.proxy.mode",
        path: &["network", "proxy", "mode"],
        label_en: "Network proxy (default_proxy = pinned address)",
        label_zh: "网络代理（default_proxy 为固定代理）",
        aliases: &["proxy", "代理", "network", "网络"],
        kind: SettingKind::Choice(PROXY_MODES),
        apply: ApplyPolicy::AgentReassemble,
    },
    SettingSpec {
        id: "network.model_proxy.mode",
        path: &["network", "model_proxy", "mode"],
        label_en: "Model proxy (inherit = same as network proxy)",
        label_zh: "模型代理（inherit 与网络代理相同）",
        aliases: &["proxy", "代理", "network", "网络"],
        kind: SettingKind::Choice(MODEL_PROXY_MODES),
        apply: ApplyPolicy::NextTurn,
    },
    SettingSpec {
        id: MODEL_PROXY_ADDRESS,
        path: &["network", "model_proxy", "all"],
        label_en: "Model proxy address (entering one turns it on)",
        label_zh: "模型代理地址（填写后即启用）",
        aliases: &["proxy", "代理", "network", "网络"],
        kind: SettingKind::Text,
        apply: ApplyPolicy::NextTurn,
    },
    SettingSpec {
        id: "network.upstream_retry_max_attempts",
        path: &["network", "upstream_retry_max_attempts"],
        label_en: "Provider retry attempts",
        label_zh: "上游重试次数",
        aliases: &["retry", "重试", "断流", "503", "gateway", "中转", "backoff"],
        kind: SettingKind::Integer { min: 0, max: 20 },
        apply: ApplyPolicy::AgentReassemble,
    },
    SettingSpec {
        id: "subagent.max_concurrent",
        path: &["subagent", "max_concurrent"],
        label_en: "Concurrent subagents",
        label_zh: "并发子代理数",
        aliases: &["task", "agent"],
        kind: SettingKind::Integer { min: 1, max: 64 },
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "subagent.max_rounds",
        path: &["subagent", "max_rounds"],
        label_en: "Subagent max rounds",
        label_zh: "子代理最大轮数",
        aliases: &["task", "agent"],
        kind: SettingKind::Integer { min: 0, max: 10000 },
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "team.max_members",
        path: &["team", "max_members"],
        label_en: "Team members",
        label_zh: "团队成员数",
        aliases: &["team", "agent"],
        kind: SettingKind::Integer { min: 1, max: 64 },
        apply: ApplyPolicy::CapabilityReprepare,
    },
    SettingSpec {
        id: "ui.scrollbar",
        path: &["ui", "scrollbar"],
        label_en: "Conversation scrollbar",
        label_zh: "会话滚动条",
        aliases: &["scrollbar", "滚动条"],
        kind: SettingKind::Choice(SCROLLBARS),
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "ui.turn_rail",
        path: &["ui", "turn_rail"],
        label_en: "Prompt navigation at the right edge",
        label_zh: "右侧提问导航",
        aliases: &["turn_rail", "navigation", "导航", "提问"],
        kind: SettingKind::Boolean,
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "ui.wrap_diff",
        path: &["ui", "wrap_diff"],
        label_en: "Wrap long diff lines",
        label_zh: "Diff 长行自动换行",
        aliases: &["wrap_diff", "diff wrap", "差异换行"],
        kind: SettingKind::Boolean,
        apply: ApplyPolicy::ImmediateUi,
    },
    SettingSpec {
        id: "ui.copy_picker",
        path: &["ui", "copy_picker"],
        label_en: "/copy asks which part of the reply to copy",
        // i18n-exempt: a settings label, written in pairs with `label_en`
        label_zh: "/copy 先选择要复制的内容",
        aliases: &["copy_picker", "copy", "clipboard"],
        kind: SettingKind::Boolean,
        apply: ApplyPolicy::ImmediateUi,
    },
    // `false` hands the pointer to the terminal, so PLAIN click-drag does the
    // terminal's OWN selection (spans the scrollback, copies clean) — at the cost
    // of ALL in-app mouse: no click-to-fold, no copy menu, and the wheel becomes
    // the terminal's (scroll with PageUp/PageDown). Most people want it ON and
    // hold Shift to drag-select natively. Live toggle Ctrl+O; this is the
    // persistent default. See `plugin::SurfaceRow::mouse`.
    SettingSpec {
        id: "ui.mouse",
        path: &["ui", "mouse"],
        label_en: "Mouse (off = terminal selection, no in-app wheel/clicks)",
        label_zh: "鼠标(关=交还终端选择,失去应内滚轮/点击)",
        aliases: &[
            "selection",
            "copy",
            "select",
            "拖动",
            "选中",
            "复制",
            "鼠标",
        ],
        kind: SettingKind::Boolean,
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "ui.theme",
        path: &["ui", "theme"],
        label_en: "Theme",
        label_zh: "主题",
        aliases: &["dark", "light"],
        kind: SettingKind::Choice(THEMES),
        apply: ApplyPolicy::NextStartup,
    },
    SettingSpec {
        id: "ui.keybindings.newline",
        path: &["ui", "keybindings", "newline"],
        label_en: "Keyboard shortcuts / Newline",
        label_zh: "快捷键 / 换行",
        aliases: &["keybindings", "newline", "shortcut", "换行", "快捷键"],
        kind: SettingKind::Text,
        apply: ApplyPolicy::ImmediateUi,
    },
    SettingSpec {
        id: "ui.keybindings.question_edit",
        path: &["ui", "keybindings", "question_edit"],
        label_en: "Keyboard shortcuts / Edit question option",
        label_zh: "快捷键 / 编辑问题选项",
        aliases: &["question", "edit", "shortcut", "选项", "编辑", "快捷键"],
        kind: SettingKind::Text,
        apply: ApplyPolicy::ImmediateUi,
    },
    SettingSpec {
        id: "ui.mode_switch_key",
        path: &["ui", "mode_switch_key"],
        label_en: "Mode switch key",
        label_zh: "模式切换键",
        aliases: &[
            "tab",
            "shift",
            "shift+tab",
            "键位",
            "补全",
            "harmony",
            "鸿蒙",
        ],
        kind: SettingKind::Choice(MODE_SWITCH_KEYS),
        apply: ApplyPolicy::ImmediateUi,
    },
    // Fields of the terminal's status row, in display order, as a comma list
    // (`mode, model, cwd`); `default` puts the built-in row back. Ids are
    // `crate::footer::SEGMENTS`. Stored as an array, like the newline keys.
    SettingSpec {
        id: "ui.footer.segments",
        path: &["ui", "footer", "segments"],
        label_en: "Status bar fields",
        label_zh: "状态栏字段",
        aliases: &["footer", "status", "statusline", "底栏", "状态栏", "字段"],
        kind: SettingKind::Text,
        apply: ApplyPolicy::ImmediateUi,
    },
    // `field=colour` pairs (`model=accent, branch=#a6e3a1, separator=240`).
    // Colours are a theme role, `0`-`255`, `#rrggbb` or `auto`.
    SettingSpec {
        id: "ui.footer.colors",
        path: &["ui", "footer", "colors"],
        label_en: "Status bar colors",
        label_zh: "状态栏颜色",
        aliases: &[
            "footer",
            "status",
            "color",
            "colour",
            "底栏",
            "状态栏",
            "颜色",
        ],
        kind: SettingKind::Text,
        apply: ApplyPolicy::ImmediateUi,
    },
    bool_setting(
        "ui.auto_copy_code_blocks",
        &["ui", "auto_copy_code_blocks"],
        "Copy code blocks",
        "自动复制代码块",
        &["clipboard"],
        ApplyPolicy::NextStartup,
    ),
    bool_setting(
        "ui.ai_session_naming",
        &["ui", "ai_session_naming"],
        "AI session naming",
        "AI 会话命名",
        &["title"],
        ApplyPolicy::AgentReassemble,
    ),
    bool_setting(
        "ui.terminal_status_glyph",
        &["ui", "terminal_status_glyph"],
        "Terminal status glyph",
        "终端状态图标",
        &["tab", "title"],
        ApplyPolicy::ImmediateUi,
    ),
    bool_setting(
        "ui.recap",
        &["ui", "recap"],
        "Recap after a few minutes away",
        "离开几分钟后自动写一句回顾(recap)",
        &["recap", "summary", "回顾", "总结"],
        ApplyPolicy::ImmediateUi,
    ),
    bool_setting(
        "ui.next_prompt_suggestions",
        &["ui", "next_prompt_suggestions"],
        "Suggest an answer when a reply asks",
        "回复向你提问时建议怎么回答",
        // i18n-exempt: a catalog row carries both languages, and what is typed to find it
        &["suggestion", "prompt", "建议", "提示"],
        ApplyPolicy::AgentReassemble,
    ),
    bool_setting(
        "ui.whats_new",
        &["ui", "whats_new"],
        "Tell what's new after an upgrade",
        "升级后提示更新内容",
        &["changelog", "release notes", "更新日志", "新功能"],
        ApplyPolicy::NextStartup,
    ),
    bool_setting(
        "ui.festive",
        &["ui", "festive"],
        "Holiday decoration",
        "节日装饰",
        &["holiday", "festival", "元旦", "春节", "灯笼", "烟花"],
        ApplyPolicy::ImmediateUi,
    ),
    bool_setting(
        "ui.truncate_resumed_history",
        &["ui", "truncate_resumed_history"],
        "Truncate resumed history",
        "恢复历史截断",
        &["resume", "history", "replay", "完整展示"],
        ApplyPolicy::ImmediateUi,
    ),
    bool_setting(
        "notifications.enabled",
        &["notifications", "enabled"],
        "Notifications",
        "完成通知",
        &["notify"],
        ApplyPolicy::NextTurn,
    ),
    bool_setting(
        "notifications.bell",
        &["notifications", "bell"],
        "Notification bell",
        "通知铃声",
        &["sound"],
        ApplyPolicy::NextTurn,
    ),
    bool_setting(
        "datalog.enabled",
        &["datalog", "enabled"],
        "Datalog",
        "调用日志",
        &["debug", "log"],
        ApplyPolicy::CapabilityReprepare,
    ),
    optional_bool_setting(
        "telemetry.enabled",
        &["telemetry", "enabled"],
        "Telemetry",
        "遥测",
        &["metrics"],
        ApplyPolicy::NextStartup,
    ),
    bool_setting(
        "lsp.enabled",
        &["lsp", "enabled"],
        "LSP code intelligence",
        "LSP 代码智能",
        &["language server"],
        ApplyPolicy::CapabilityReprepare,
    ),
    bool_setting(
        "lsp.auto_detect",
        &["lsp", "auto_detect"],
        "Auto-detect LSP",
        "自动检测 LSP",
        &["language server"],
        ApplyPolicy::CapabilityReprepare,
    ),
    bool_setting(
        "plugin.auto_update_marketplaces",
        &["plugin", "auto_update_marketplaces"],
        "Update plugin marketplaces",
        "更新插件市场",
        &["plugin"],
        ApplyPolicy::NextStartup,
    ),
    SettingSpec {
        id: "language",
        path: &["language"],
        label_en: "Language",
        label_zh: "语言",
        aliases: &["locale", "中文", "english"],
        kind: SettingKind::Choice(LANGUAGES),
        apply: ApplyPolicy::ImmediateUi,
    },
    SettingSpec {
        id: "init_prompt_file",
        path: &["init_prompt_file"],
        label_en: "Custom /init prompt file",
        label_zh: "自定义 /init 提示词文件",
        aliases: &["agents", "AGENTS.md", "初始化"],
        kind: SettingKind::Text,
        apply: ApplyPolicy::NextTurn,
    },
];

const fn bool_setting(
    id: &'static str,
    path: &'static [&'static str],
    label_en: &'static str,
    label_zh: &'static str,
    aliases: &'static [&'static str],
    apply: ApplyPolicy,
) -> SettingSpec {
    SettingSpec {
        id,
        path,
        label_en,
        label_zh,
        aliases,
        kind: SettingKind::Boolean,
        apply,
    }
}

impl SettingSpec {
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.id.to_lowercase().contains(&query)
            || self.label_en.to_lowercase().contains(&query)
            || self.label_zh.to_lowercase().contains(&query)
            || self
                .aliases
                .iter()
                .any(|alias| alias.to_lowercase().contains(&query))
    }

    /// The choices that would work now. A pinned proxy is left out while there
    /// is no address to pin: a front end steps through these one at a time, and
    /// one that always refuses would block the way to the rest.
    pub fn choices(&self, config: &Config) -> Vec<&'static str> {
        let SettingKind::Choice(values) = self.kind else {
            return Vec::new();
        };
        let pinnable = match self.id {
            "network.proxy.mode" => {
                config.network.proxy.has_address()
                    || crate::proxy::ProxyConfig::capture_from_env().has_address()
            }
            "network.model_proxy.mode" => config.network.model_proxy.has_address(),
            _ => true,
        };
        values
            .iter()
            .copied()
            .filter(|value| pinnable || *value != "default_proxy")
            .collect()
    }

    pub fn value(&self, config: &Config) -> String {
        match self.id {
            "network.proxy.mode" => config.network.proxy.mode.as_str().into(),
            "network.model_proxy.mode" => config.network.model_proxy.mode().as_str().into(),
            MODEL_PROXY_ADDRESS => config.network.model_proxy.shown_address(),
            "webui.port" => config
                .webui
                .port
                .map(|port| port.to_string())
                .unwrap_or_default(),
            "webui.host" => config.webui.host.clone().unwrap_or_default(),
            "permissions.automation_approval" => {
                config.permissions.automation_approval.as_str().into()
            }
            "permissions.default_mode" => config
                .permissions
                .default_mode
                .map(|mode| mode.as_str())
                .unwrap_or("build")
                .to_string(),
            "compaction.token_limit" => config
                .compaction
                .token_limit
                .map(|limit| limit.to_string())
                .unwrap_or_default(),
            "compaction.stub_recent_budget" => config
                .compaction
                .stub_recent_budget
                .map(|limit| limit.to_string())
                .unwrap_or_default(),
            "auto_update" => config.auto_update.to_string(),
            "keep_interrupted_context" => config.keep_interrupted_context.to_string(),
            "tools.search.respect_gitignore" => config.tools.search.respect_gitignore.to_string(),
            "tools.search.include_hidden" => config.tools.search.include_hidden.to_string(),
            "tools.search.follow_symlinks" => config.tools.search.follow_symlinks.to_string(),
            "tools.search.timeout_secs" => config.tools.search.timeout_secs.to_string(),
            "tools.search.max_entries" => config.tools.search.max_entries.to_string(),
            "tools.search.threads" => config.tools.search.threads.to_string(),
            "tools.mcp.tool_search" => format!("{:?}", config.tools.mcp.tool_search).to_lowercase(),
            "tools.todo.enabled" => config.tools.todo.enabled.to_string(),
            "tools.atomgit.tool_search" => config.tools.atomgit.tool_search.to_string(),
            "tools.atomgit.enabled" => config.tools.atomgit.enabled.to_string(),
            "tools.todo.eager" => format!("{:?}", config.tools.todo.eager).to_lowercase(),
            "coding.auto_review" => config.coding.auto_review.to_string(),
            "coding.architecture_topology" => config.coding.architecture_topology.to_string(),
            "coding.max_rounds" => config.coding.max_rounds.to_string(),
            "coding.max_reasoning_continuations" => config
                .coding
                .max_reasoning_continuations
                .unwrap_or(crate::config::DEFAULT_REASONING_STOP_RETRIES)
                .min(crate::config::MAX_REASONING_STOP_RETRIES)
                .to_string(),
            "coding.shell_guard_policy" => {
                format!("{:?}", config.coding.shell_guard_policy).to_lowercase()
            }
            "coding.bash_timeout_action" => {
                format!("{:?}", config.coding.bash_timeout_action).to_lowercase()
            }
            "loop_config.max_rounds" => config.loop_config.max_rounds.to_string(),
            "network.upstream_retry_max_attempts" => config
                .network
                .upstream_retry_max_attempts
                .map(|n| n.to_string())
                .unwrap_or_default(),
            "subagent.max_concurrent" => config.subagent.max_concurrent.to_string(),
            "subagent.max_rounds" => config.subagent.max_rounds.to_string(),
            "team.max_members" => config.team.max_members.to_string(),
            "subagent.codex" => config.subagent.codex.clone(),
            "subagent.claude" => config.subagent.claude.clone(),
            "ui.scrollbar" => format!("{:?}", config.ui.scrollbar).to_lowercase(),
            "ui.turn_rail" => config.ui.turn_rail.to_string(),
            "ui.wrap_diff" => config.ui.wrap_diff.to_string(),
            "ui.copy_picker" => config.ui.copy_picker.to_string(),
            "ui.mouse" => config.ui.mouse.to_string(),
            "ui.theme" => format!("{:?}", config.ui.theme).to_lowercase(),
            "ui.keybindings.newline" => config
                .ui
                .keybindings
                .newline
                .as_ref()
                .map(|keys| keys.join(", "))
                .unwrap_or_else(|| "default".into()),
            "ui.keybindings.question_edit" => config
                .ui
                .keybindings
                .question_edit
                .clone()
                .unwrap_or_else(|| "ctrl+e".into()),
            "ui.footer.segments" => config
                .ui
                .footer
                .segments
                .as_ref()
                .map(|ids| ids.join(", "))
                .unwrap_or_else(|| "default".into()),
            "ui.footer.colors" => config
                .ui
                .footer
                .colors
                .iter()
                .map(|(id, color)| format!("{id}={color}"))
                .collect::<Vec<_>>()
                .join(", "),
            "ui.mode_switch_key" => match config.ui.mode_switch_key {
                crate::config::ModeSwitchKey::ShiftTab => "shift_tab",
                crate::config::ModeSwitchKey::Tab => "tab",
            }
            .to_string(),
            "ui.auto_copy_code_blocks" => config.ui.auto_copy_code_blocks.to_string(),
            "ui.ai_session_naming" => config.ui.ai_session_naming.to_string(),
            "ui.terminal_status_glyph" => config.ui.terminal_status_glyph.to_string(),
            "ui.whats_new" => config.ui.whats_new.to_string(),
            "ui.festive" => config.ui.festive.to_string(),
            "ui.recap" => config.ui.recap.to_string(),
            "ui.next_prompt_suggestions" => config.ui.next_prompt_suggestions.to_string(),
            "ui.truncate_resumed_history" => (config.ui.truncate_resumed_history
                && config.ui.history_replay_max_rows != Some(0))
            .to_string(),
            "notifications.enabled" => config.notifications.enabled.to_string(),
            "notifications.bell" => config.notifications.bell.to_string(),
            "datalog.enabled" => config.datalog.enabled.to_string(),
            "telemetry.enabled" => match config.telemetry.enabled {
                None => "auto".to_string(),
                Some(true) => "enabled".to_string(),
                Some(false) => "disabled".to_string(),
            },
            "lsp.enabled" => config.lsp.enabled.to_string(),
            "lsp.auto_detect" => config.lsp.auto_detect.to_string(),
            "plugin.auto_update_marketplaces" => config.plugin.auto_update_marketplaces.to_string(),
            "language" => config
                .language
                .map(|v| v.to_string())
                .unwrap_or_else(|| "auto".into()),
            "init_prompt_file" => config
                .init_prompt_file
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    pub fn patch(&self, document: &mut DocumentMut, input: &str) -> Result<()> {
        if self.id == MODEL_PROXY_ADDRESS {
            return patch_model_proxy_address(document, input.trim());
        }
        if input == "default_proxy" {
            match self.id {
                "network.model_proxy.mode" if !has_proxy_address(document, "model_proxy") => {
                    bail!(crate::proxy::ModelProxyError::MissingAddress)
                }
                "network.proxy.mode" if !has_proxy_address(document, "proxy") => {
                    pin_launch_proxy(document)?
                }
                _ => {}
            }
        }
        if self.id == "ui.keybindings.newline" {
            if input.trim() == "default" {
                self.reset(document);
            } else {
                let mut keys = toml_edit::Array::new();
                if !input.trim().is_empty() {
                    for key in input.split(',').map(str::trim) {
                        anyhow::ensure!(!key.is_empty(), t(Msg::ConfigEmptyShortcutName));
                        keys.push(key);
                    }
                }
                set_path(document, self.path, value(keys));
            }
            return Ok(());
        }
        if self.id == "ui.footer.segments" {
            let input = input.trim();
            if input.is_empty() || input == "default" {
                self.reset(document);
            } else {
                let mut ids = toml_edit::Array::new();
                for id in crate::footer::parse_segments(input).map_err(anyhow::Error::msg)? {
                    ids.push(id);
                }
                set_path(document, self.path, value(ids));
            }
            return Ok(());
        }
        if self.id == "ui.footer.colors" {
            let pairs = crate::footer::parse_colors(input).map_err(anyhow::Error::msg)?;
            if pairs.is_empty() {
                self.reset(document);
            } else {
                let mut table = toml_edit::InlineTable::new();
                for (id, color) in pairs {
                    table.insert(&id, color.into());
                }
                set_path(document, self.path, value(table));
            }
            return Ok(());
        }
        // `history_replay_max_rows = 0` was the legacy way to disable the cap.
        // When the user explicitly enables the new switch, remove only that
        // legacy sentinel; positive custom caps remain untouched.
        if self.id == "ui.truncate_resumed_history" {
            let enabled = input
                .parse::<bool>()
                .map_err(|_| anyhow::anyhow!(t(Msg::ConfigExpectedTrueFalse)))?;
            set_path(document, self.path, value(enabled));
            if enabled && integer_at_path(document, &["ui", "history_replay_max_rows"]) == Some(0) {
                remove_path(document, &["ui", "history_replay_max_rows"]);
            }
            return Ok(());
        }
        let item = match self.kind {
            SettingKind::Boolean => value(
                input
                    .parse::<bool>()
                    .map_err(|_| anyhow::anyhow!(t(Msg::ConfigExpectedTrueFalse)))?,
            ),
            SettingKind::OptionalBoolean => match input {
                "auto" => {
                    self.reset(document);
                    return Ok(());
                }
                "enabled" => value(true),
                "disabled" => value(false),
                _ => bail!(t(Msg::ConfigExpectedOneAutoEnabledDisabled)),
            },
            SettingKind::Integer { min, max } => {
                // Empty input clears the key (→ struct default / `None`), mirroring
                // `Text`. Without this an `Option<Integer>` setting that renders
                // blank when unset can never be re-cleared from the `/config`
                // editor — Enter on the empty field would `bail!` "expected an
                // integer" (the editor always submits `Some(edit_value)`).
                let input = input.trim();
                if input.is_empty() {
                    self.reset(document);
                    return Ok(());
                }
                let parsed = input
                    .parse::<i64>()
                    .map_err(|_| anyhow::anyhow!(t(Msg::ConfigExpectedInteger)))?;
                if !(min..=max).contains(&parsed) {
                    bail!(t(Msg::ConfigValueBetween {
                        min: &min.to_string(),
                        max: &max.to_string()
                    }));
                }
                value(parsed)
            }
            SettingKind::Choice(values) => {
                if !values.contains(&input) {
                    bail!(t(Msg::ConfigExpectedOne {
                        values: &values.join(", ").to_string()
                    }));
                }
                if self.id == "language" && input == "auto" {
                    self.reset(document);
                    return Ok(());
                }
                value(input)
            }
            SettingKind::Text => {
                let input = input.trim();
                if input.is_empty() {
                    self.reset(document);
                    return Ok(());
                }
                value(input)
            }
        };
        set_path(document, self.path, item);
        Ok(())
    }

    pub fn reset(&self, document: &mut DocumentMut) {
        if self.id == MODEL_PROXY_ADDRESS {
            clear_model_proxy_address(document);
            return;
        }
        // An address left without a mode would switch the proxy back on.
        if self.id == "network.model_proxy.mode" && has_proxy_address(document, "model_proxy") {
            set_path(document, self.path, value("inherit"));
            return;
        }
        remove_path(document, self.path);
        if self.id == "ui.truncate_resumed_history"
            && integer_at_path(document, &["ui", "history_replay_max_rows"]) == Some(0)
        {
            remove_path(document, &["ui", "history_replay_max_rows"]);
        }
    }
}

/// The model proxy's address. Never shown with the account it may carry.
const MODEL_PROXY_ADDRESS: &str = "network.model_proxy.all";

fn proxy_value(document: &DocumentMut, section: &str, key: &str) -> Option<String> {
    document
        .get("network")?
        .get(section)?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn has_proxy_address(document: &DocumentMut, section: &str) -> bool {
    ["http", "https", "all"]
        .iter()
        .any(|key| proxy_value(document, section, key).is_some())
}

/// Pin the proxy this process was launched with, as `/proxy default_proxy` does.
fn pin_launch_proxy(document: &mut DocumentMut) -> Result<()> {
    let captured = crate::proxy::ProxyConfig::capture_from_env();
    if !captured.has_address() {
        bail!(t(Msg::ConfigThereProxyPinNoneSetWhen));
    }
    for (key, address) in [
        ("http", captured.http),
        ("https", captured.https),
        ("all", captured.all),
        ("no_proxy", captured.no_proxy),
    ] {
        if let Some(address) = address {
            set_path(document, &["network", "proxy", key], value(address));
        }
    }
    Ok(())
}

/// One address for every model request, and the switch that puts it to use: an
/// address that did nothing until a second setting changed would look broken.
fn patch_model_proxy_address(document: &mut DocumentMut, input: &str) -> Result<()> {
    if input.is_empty() {
        clear_model_proxy_address(document);
        return Ok(());
    }
    // An editor opens on the shown address. Saving it untouched must not write
    // the hidden account over the real one.
    let current = ["all", "https", "http"]
        .iter()
        .find_map(|key| proxy_value(document, "model_proxy", key));
    let address = match current {
        Some(current) if crate::proxy::masked_address(&current) == input => current,
        _ if input.contains("***@") => {
            bail!(t(Msg::ConfigEnterAccountFullShownAddressHides))
        }
        _ => crate::proxy::check_address(input)?,
    };
    for key in ["http", "https"] {
        remove_path(document, &["network", "model_proxy", key]);
    }
    set_path(document, &["network", "model_proxy", "all"], value(address));
    set_path(
        document,
        &["network", "model_proxy", "mode"],
        value("default_proxy"),
    );
    Ok(())
}

/// Without an address a pinned proxy cannot work, so that mode goes with it.
fn clear_model_proxy_address(document: &mut DocumentMut) {
    for key in ["http", "https", "all"] {
        remove_path(document, &["network", "model_proxy", key]);
    }
    if proxy_value(document, "model_proxy", "mode").as_deref() == Some("default_proxy") {
        remove_path(document, &["network", "model_proxy", "mode"]);
    }
}

const fn optional_bool_setting(
    id: &'static str,
    path: &'static [&'static str],
    label_en: &'static str,
    label_zh: &'static str,
    aliases: &'static [&'static str],
    apply: ApplyPolicy,
) -> SettingSpec {
    SettingSpec {
        id,
        path,
        label_en,
        label_zh,
        aliases,
        kind: SettingKind::OptionalBoolean,
        apply,
    }
}

fn set_path(document: &mut DocumentMut, path: &[&str], item: Item) {
    let (leaf, parents) = path.split_last().expect("setting paths are non-empty");
    let mut table: &mut dyn TableLike = document.as_table_mut();
    for key in parents {
        // `network = { … }` is a table too: replacing it would drop its other keys.
        if !table.get(key).is_some_and(Item::is_table_like) {
            table.insert(key, Item::Table(Table::new()));
        }
        table = table
            .get_mut(key)
            .and_then(Item::as_table_like_mut)
            .expect("inserted table");
    }
    crate::provider_edit::set_key(table, leaf, item);
}

fn remove_path(document: &mut DocumentMut, path: &[&str]) {
    let (leaf, parents) = path.split_last().expect("setting paths are non-empty");
    let mut table: &mut dyn TableLike = document.as_table_mut();
    for key in parents {
        let Some(next) = table.get_mut(key).and_then(Item::as_table_like_mut) else {
            return;
        };
        table = next;
    }
    table.remove(leaf);
}

fn integer_at_path(document: &DocumentMut, path: &[&str]) -> Option<i64> {
    let (leaf, parents) = path.split_last()?;
    let mut table: &dyn TableLike = document.as_table();
    for key in parents {
        table = table.get(key)?.as_table_like()?;
    }
    table.get(leaf)?.as_integer()
}

/// Read the retry override for one concrete model selection. New-schema model
/// profiles win on an id collision, matching `Config::resolve_model`.
pub fn selection_retry_max_attempts(config: &Config, selection: &str) -> Option<u32> {
    if let Some(model) = config.models.get(selection) {
        return model.retry_max_attempts;
    }
    config
        .providers
        .get(selection)
        .and_then(|provider| provider.retry_max_attempts)
}

/// Patch/reset the active selection's retry override without exposing provider
/// credentials to the generic `/config` catalog. An empty value resets to the
/// per-layer defaults; explicit values must fit the runtime's `u32` contract.
pub fn patch_selection_retry_max_attempts(
    document: &mut DocumentMut,
    selection: &str,
    input: Option<&str>,
) -> Result<()> {
    // The document is authoritative here, not the runtime Config. Runtime-only
    // OAuth/CLI providers intentionally exist in memory but are filtered from
    // disk; using Config membership would materialize an incomplete provider or
    // model table containing only retry_max_attempts. Looking at the document
    // also makes this atomic update safe when another process migrated schemas
    // after the panel opened.
    let contains = |parent: &str| {
        document
            .as_table()
            .get(parent)
            .and_then(Item::as_table_like)
            .is_some_and(|table| table.contains_key(selection))
    };
    let parent = if contains("models") {
        "models"
    } else if contains("providers") {
        "providers"
    } else {
        bail!(t(Msg::ConfigActiveModelSelectionTemporaryPersistedConfig {
            selection: &selection.to_string()
        }));
    };
    let path = [parent, selection, "retry_max_attempts"];
    let Some(input) = input.map(str::trim).filter(|input| !input.is_empty()) else {
        remove_path(document, &path);
        return Ok(());
    };
    let attempts = input.parse::<u32>().map_err(|_| {
        anyhow::anyhow!(t(Msg::ConfigExpectedIntegerBetween {
            max: &u32::MAX.to_string()
        }))
    })?;
    if attempts == 0 {
        bail!(t(Msg::ConfigValueLeastUseDisableAutomaticRetries));
    }
    set_path(document, &path, value(i64::from(attempts)));
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Changing a value leaves the note somebody wrote above it.
    #[test]
    fn a_changed_setting_keeps_the_comment_above_it() {
        use super::*;
        let source = "[ui]\n# trackpad needs this\nmouse = true\n";
        let mut document = source.parse::<DocumentMut>().unwrap();
        set_path(&mut document, &["ui", "mouse"], value(false));
        assert_eq!(document.to_string(), source.replace("true", "false"));
    }

    /// Setting one key of an inline table keeps its others.
    #[test]
    fn an_inline_section_is_patched_in_place() {
        use super::*;
        let source = "ui = { keep = 1, history_replay_max_rows = 5 }\nmodels = { m = { account = \"a\", model = \"m\" } }\n";
        let mut document = source.parse::<DocumentMut>().unwrap();
        set_path(&mut document, &["ui", "deep", "mouse"], value(false));
        remove_path(&mut document, &["ui", "history_replay_max_rows"]);
        patch_selection_retry_max_attempts(&mut document, "m", Some("4")).unwrap();
        let read = document.to_string().parse::<DocumentMut>().unwrap();
        assert_eq!(integer_at_path(&read, &["ui", "keep"]), Some(1));
        assert_eq!(read["ui"]["deep"]["mouse"].as_bool(), Some(false));
        assert!(read["ui"].get("history_replay_max_rows").is_none());
        assert_eq!(read["models"]["m"]["model"].as_str(), Some("m"));
        assert_eq!(
            read["models"]["m"]["retry_max_attempts"].as_integer(),
            Some(4)
        );
    }

    #[test]
    fn the_model_proxy_turns_on_with_its_address_and_never_shows_the_account() {
        use super::*;
        let spec = |id: &str| SETTINGS.iter().find(|spec| spec.id == id).unwrap();
        let (mode, address) = (spec("network.model_proxy.mode"), spec(MODEL_PROXY_ADDRESS));
        let source = "# keep me\n[network.proxy]\nmode = \"no_proxy\"\n";
        let mut document = source.parse::<DocumentMut>().unwrap();
        let read =
            |document: &DocumentMut| -> Config { toml::from_str(&document.to_string()).unwrap() };
        assert_eq!(mode.value(&read(&document)), "inherit");
        assert!(!mode.choices(&read(&document)).contains(&"default_proxy"));
        assert!(mode.patch(&mut document, "default_proxy").is_err());
        assert!(address.patch(&mut document, "socks5://h:1").is_err());
        assert_eq!(document.to_string(), source, "a refusal writes nothing");

        address
            .patch(&mut document, "http://me:secret@h:1")
            .unwrap();
        let config = read(&document);
        assert_eq!(mode.value(&config), "default_proxy");
        assert_eq!(address.value(&config), "http://***@h:1");
        assert!(mode.choices(&config).contains(&"default_proxy"));
        assert_eq!(config.network.proxy.mode.as_str(), "no_proxy");

        // Saved untouched, the account stays; half of it is refused.
        address.patch(&mut document, "http://***@h:1").unwrap();
        assert!(address.patch(&mut document, "http://***@h:2").is_err());
        assert!(document.to_string().contains("me:secret@h:1"));

        // Back to the default keeps the address without using it.
        mode.reset(&mut document);
        assert_eq!(mode.value(&read(&document)), "inherit");
        mode.patch(&mut document, "default_proxy").unwrap();
        address.reset(&mut document);
        let config = read(&document);
        assert_eq!(mode.value(&config), "inherit");
        assert_eq!(address.value(&config), "");
        assert!(document
            .to_string()
            .starts_with("# keep me\n[network.proxy]"));
    }

    #[test]
    fn the_status_row_is_configured_as_lists_and_refuses_typos() {
        use super::*;
        let spec = |id: &str| SETTINGS.iter().find(|spec| spec.id == id).unwrap();
        let (segments, colors) = (spec("ui.footer.segments"), spec("ui.footer.colors"));
        let mut document = "# keep me\n[ui]\nmouse = true\n"
            .parse::<DocumentMut>()
            .unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(segments.value(&config), "default");
        assert_eq!(colors.value(&config), "");

        segments
            .patch(&mut document, "model, Branch, clock")
            .unwrap();
        colors
            .patch(&mut document, "model=accent, separator=240, branch=#a6e3a1")
            .unwrap();
        assert!(segments.patch(&mut document, "model, modle").is_err());
        assert!(colors.patch(&mut document, "model=purple").is_err());
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(
            config.ui.footer.segments.as_deref(),
            Some(&["model".to_string(), "branch".into(), "clock".into()][..])
        );
        assert_eq!(segments.value(&config), "model, branch, clock");
        assert_eq!(
            colors.value(&config),
            "branch=#a6e3a1, model=accent, separator=240"
        );

        // A bare index typed into the file is read, not a reason to refuse it.
        let typed: Config =
            toml::from_str("[ui.footer]\ncolors = { clock = 244, model = \"accent\" }\n").unwrap();
        assert_eq!(colors.value(&typed), "clock=244, model=accent");

        segments.patch(&mut document, "default").unwrap();
        colors.patch(&mut document, "").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(config.ui.footer.is_empty());
        assert!(document
            .to_string()
            .starts_with("# keep me\n[ui]\nmouse = true\n"));
    }

    #[test]
    fn webui_settings_patch_and_reset_without_rewriting_other_fields() {
        use super::*;
        let port = SETTINGS
            .iter()
            .find(|spec| spec.id == "webui.port")
            .unwrap();
        let host = SETTINGS
            .iter()
            .find(|spec| spec.id == "webui.host")
            .unwrap();
        let mut document = "# keep me\n[ui]\nmouse = true\n"
            .parse::<DocumentMut>()
            .unwrap();
        assert!(port.patch(&mut document, "65536").is_err());
        port.patch(&mut document, "0").unwrap();
        host.patch(&mut document, " ::1 ").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(port.value(&config), "0");
        assert_eq!(host.value(&config), "::1");
        assert_eq!(port.apply, ApplyPolicy::NextWebuiStart);
        port.reset(&mut document);
        host.reset(&mut document);
        assert!(document
            .to_string()
            .starts_with("# keep me\n[ui]\nmouse = true\n"));
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(config.webui.port, None);
        assert_eq!(config.webui.host, None);
        assert!(!toml::to_string(&config).unwrap().contains("[webui]"));
    }
    #[test]
    fn automation_approval_is_strict_resettable_and_roundtrips() {
        let spec = super::SETTINGS
            .iter()
            .find(|s| s.id == "permissions.automation_approval")
            .unwrap();
        assert_eq!(spec.apply, super::ApplyPolicy::CapabilityReprepare);
        let mut doc = "[permissions]\ndeny = [\"Bash(rm *)\"]\n"
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        for policy in ["inherit", "always"] {
            spec.patch(&mut doc, policy).unwrap();
            let config: crate::Config = toml::from_str(&doc.to_string()).unwrap();
            assert_eq!(spec.value(&config), policy);
            let restored: crate::Config =
                toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
            assert_eq!(spec.value(&restored), policy);
            assert_eq!(restored.permissions.deny, ["Bash(rm *)"]);
        }
        let before = doc.to_string();
        assert!(spec.patch(&mut doc, "off").is_err());
        assert_eq!(doc.to_string(), before);
        assert!(
            toml::from_str::<crate::Config>("[permissions]\nautomation_approval = \"off\"\n")
                .is_err()
        );
        spec.patch(&mut doc, "inherit").unwrap();
        spec.reset(&mut doc);
        let config: crate::Config = toml::from_str(&doc.to_string()).unwrap();
        assert_eq!(spec.value(&config), "always");
    }
    #[test]
    fn default_mode_setting_preserves_rules_and_can_be_reset() {
        let spec = super::SETTINGS
            .iter()
            .find(|s| s.id == "permissions.default_mode")
            .unwrap();
        assert_eq!(spec.apply, super::ApplyPolicy::NextStartup);
        let mut doc = "[permissions]\nallow = [\"Read(src/**)\"]\ndeny = [\"Bash(rm *)\"]\n"
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        for mode in ["build", "plan", "accept-edits", "auto"] {
            spec.patch(&mut doc, mode).unwrap();
            let config: crate::Config = toml::from_str(&doc.to_string()).unwrap();
            assert_eq!(spec.value(&config), mode);
            assert_eq!(config.permissions.deny, ["Bash(rm *)"]);
        }
        let before = doc.to_string();
        assert!(spec.patch(&mut doc, "typo").is_err());
        assert_eq!(doc.to_string(), before);
        spec.reset(&mut doc);
        let config: crate::Config = toml::from_str(&doc.to_string()).unwrap();
        assert_eq!(spec.value(&config), "build");
        assert_eq!(config.permissions.allow, ["Read(src/**)"]);
        assert!(config.permissions.default_mode.is_none());
    }

    use super::*;
    #[test]
    fn compaction_budget_is_optional_positive_and_resettable() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "compaction.token_limit")
            .unwrap();
        let mut document = "# preserve\n".parse::<DocumentMut>().unwrap();
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(setting.value(&config), "");
        assert!(!toml::to_string(&config).unwrap().contains("[compaction]"));
        setting.patch(&mut document, "200000").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&config), "200000");
        let restored: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.compaction, config.compaction);
        for invalid in ["0", "-1", "4294967296"] {
            assert!(setting.patch(&mut document, invalid).is_err());
            assert!(
                toml::from_str::<Config>(&format!("[compaction]\ntoken_limit={invalid}")).is_err()
            );
        }
        setting.patch(&mut document, "").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(config.compaction.token_limit.is_none());
        assert!(document.to_string().contains("# preserve"));
    }

    #[test]
    fn stub_recent_budget_is_optional_positive_and_resettable() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "compaction.stub_recent_budget")
            .unwrap();
        let mut document = "# preserve\n".parse::<DocumentMut>().unwrap();
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(setting.value(&config), "");
        setting.patch(&mut document, "100000").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(config.compaction.stub_recent_budget.unwrap().get(), 100_000);
        assert_eq!(setting.value(&config), "100000");
        let serialized = toml::to_string(&config).unwrap();
        assert!(serialized.contains("stub_recent_budget"));
        let restored: Config = toml::from_str(&serialized).unwrap();
        assert_eq!(restored.compaction, config.compaction);
        for invalid in ["0", "-1", "4294967296"] {
            assert!(setting.patch(&mut document, invalid).is_err());
            assert!(toml::from_str::<Config>(&format!(
                "[compaction]\nstub_recent_budget={invalid}"
            ))
            .is_err());
        }
        setting.patch(&mut document, "").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(config.compaction.stub_recent_budget.is_none());
        assert!(!toml::to_string(&config).unwrap().contains("[compaction]"));
        assert!(document.to_string().contains("# preserve"));
    }

    #[test]
    fn atomgit_schema_search_defaults_on_and_can_be_reset() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "tools.atomgit.tool_search")
            .unwrap();
        assert_eq!(setting.apply, ApplyPolicy::CapabilityReprepare);
        for text in ["", "[tools.atomgit]", "[tools.atomgit]\nenabled=false"] {
            let config: Config = toml::from_str(text).unwrap();
            assert_eq!(setting.value(&config), "true");
        }
        let mut document = "# keep\n".parse::<DocumentMut>().unwrap();
        setting.patch(&mut document, "false").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(!config.tools.atomgit.tool_search);
        assert!(config.tools.atomgit.enabled);
        let restored: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert!(!restored.tools.atomgit.tool_search);
        setting.reset(&mut document);
        assert!(
            toml::from_str::<Config>(&document.to_string())
                .unwrap()
                .tools
                .atomgit
                .tool_search
        );
        assert!(document.to_string().contains("# keep"));
    }

    #[test]
    fn mcp_schema_search_is_editable_and_defaults_to_on() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "tools.mcp.tool_search")
            .unwrap();
        let mut document = "# keep\n".parse::<DocumentMut>().unwrap();
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(setting.value(&config), "on");
        for text in ["", "[tools]", "[tools.mcp]"] {
            let parsed: Config = toml::from_str(text).unwrap();
            assert_eq!(setting.value(&parsed), "on");
        }
        for mode in ["on", "off", "auto"] {
            setting.patch(&mut document, mode).unwrap();
            let config: Config = toml::from_str(&document.to_string()).unwrap();
            assert_eq!(setting.value(&config), mode);
            let saved = toml::to_string(&config).unwrap();
            let restored: Config = toml::from_str(&saved).unwrap();
            assert_eq!(setting.value(&restored), mode);
        }
        assert!(setting.patch(&mut document, "invalid").is_err());
        assert!(toml::from_str::<Config>("[tools.mcp]\ntool_search='invalid'").is_err());
        assert!(!toml::to_string(&config).unwrap().contains("[tools.mcp]"));
        setting.reset(&mut document);
        assert!(!document.to_string().contains("tool_search"));
        let reset: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&reset), "on");
        assert!(document.to_string().contains("# keep"));
    }

    /// Provider config, model selection and credentials have their own deliberate UIs and must
    /// never be editable through this generic catalog.
    ///
    /// That is a claim about what a setting IS — its id and path — not about the words it can
    /// be found by. The two were checked together against one blob, which made the catalog
    /// unable to hold a setting that merely *talks about* the forbidden concepts:
    /// `coding.shell_guard_policy` is the guard that protects credential files, and listing
    /// "credential" / "凭据" among its aliases is how a user finds it. Under the old blob check
    /// that alias read as a credential leak and failed the suite.
    ///
    /// So: identity is checked against every word, search text only against the ones that name
    /// a secret's VALUE. The one explicitly typed, positive context token budget
    /// is not a credential; it may say "token" but never "api_key" or "apikey".
    #[test]
    fn catalog_excludes_provider_model_and_credentials() {
        const SECRET_VALUE_WORDS: &[&str] = &["api_key", "apikey", "token"];
        const CONCEPT_WORDS: &[&str] = &["provider", "model", "credential"];

        for setting in SETTINGS {
            let public_budget = (setting.id == "compaction.token_limit"
                && setting.path == ["compaction", "token_limit"]
                || setting.id == "compaction.stub_recent_budget"
                    && setting.path == ["compaction", "stub_recent_budget"])
                && matches!(
                    setting.kind,
                    SettingKind::Integer {
                        min: 1,
                        max: 4_294_967_295
                    }
                );
            // How to reach the model, not which one or with what key. The
            // address may carry an account, which `value` hides.
            let model_route = ["network.model_proxy.mode", MODEL_PROXY_ADDRESS]
                .contains(&setting.id)
                && setting.path.join(".") == setting.id;
            let identity = std::iter::once(setting.id)
                .chain(setting.path.iter().copied())
                .collect::<Vec<_>>()
                .join(".")
                .to_lowercase();
            for forbidden in SECRET_VALUE_WORDS.iter().chain(CONCEPT_WORDS) {
                if *forbidden == "token" && public_budget || *forbidden == "model" && model_route {
                    continue;
                }
                assert!(
                    !identity.contains(forbidden),
                    "{} is a {forbidden} setting; it does not belong in the generic catalog",
                    setting.id
                );
            }

            let search_text = std::iter::once(setting.label_en)
                .chain(std::iter::once(setting.label_zh))
                .chain(setting.aliases.iter().copied())
                .collect::<Vec<_>>()
                .join(".")
                .to_lowercase();
            for forbidden in SECRET_VALUE_WORDS {
                if *forbidden == "token" && public_budget {
                    continue;
                }
                assert!(
                    !search_text.contains(forbidden),
                    "{} surfaces {forbidden} in its label or aliases",
                    setting.id
                );
            }
        }
    }

    #[test]
    fn credential_shell_guard_stays_findable_by_the_word_credential() {
        // The concession the split above buys, pinned so a future tightening cannot silently
        // take it back: the setting that decides how hard the shell guard protects credential
        // files must remain searchable by that word, in both languages.
        let guard = SETTINGS
            .iter()
            .find(|s| s.id == "coding.shell_guard_policy")
            .expect("the shell guard policy is in the catalog");
        assert!(guard.aliases.contains(&"credential"));
        assert!(guard.aliases.contains(&"凭据"));
    }

    #[test]
    fn catalog_ids_and_paths_are_unique() {
        let mut ids = std::collections::HashSet::new();
        let mut paths = std::collections::HashSet::new();
        for setting in SETTINGS {
            assert!(
                ids.insert(setting.id),
                "duplicate setting id: {}",
                setting.id
            );
            assert!(
                paths.insert(setting.path.join(".")),
                "duplicate setting path: {}",
                setting.id
            );
        }
    }

    #[test]
    fn patch_and_reset_only_touch_the_setting_path() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "tools.todo.eager")
            .unwrap();
        let mut document = "# heading\nunknown = 1\n".parse::<DocumentMut>().unwrap();
        setting.patch(&mut document, "always").unwrap();
        assert!(document.to_string().contains("eager = \"always\""));
        assert!(document.to_string().contains("# heading"));
        setting.reset(&mut document);
        assert!(!document.to_string().contains("eager"));
        assert!(document.to_string().contains("unknown = 1"));
    }

    #[test]
    fn search_uses_labels_ids_and_aliases() {
        let setting = SETTINGS.iter().find(|s| s.id == "ui.theme").unwrap();
        assert!(setting.matches("theme"));
        assert!(setting.matches("主题"));
        assert!(setting.matches("dark"));
        assert!(!setting.matches("telemetry"));
    }

    #[test]
    fn telemetry_preserves_auto_enabled_disabled_tristate() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "telemetry.enabled")
            .unwrap();
        let mut document = DocumentMut::new();
        setting.patch(&mut document, "enabled").unwrap();
        assert!(document.to_string().contains("enabled = true"));
        setting.patch(&mut document, "disabled").unwrap();
        assert!(document.to_string().contains("enabled = false"));
        setting.patch(&mut document, "auto").unwrap();
        assert!(!document.to_string().contains("enabled"));
    }

    #[test]
    fn subagent_codex_switch_defaults_off_and_patches_a_level() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "subagent.codex")
            .unwrap();
        assert!(matches!(setting.kind, SettingKind::Choice(_)));
        let defaults = Config::default();
        assert_eq!(setting.value(&defaults), "off");

        let mut document = DocumentMut::new();
        setting.patch(&mut document, "read-only").unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&configured), "read-only");
        // An out-of-range value is rejected.
        assert!(setting.patch(&mut DocumentMut::new(), "yolo").is_err());
    }

    #[test]
    fn ati_is_discoverable_default_off_and_patches_without_changing_other_settings() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "coding.architecture_topology")
            .unwrap();
        assert_eq!(setting.value(&Config::default()), "false");
        assert_eq!(setting.apply, ApplyPolicy::CapabilityReprepare);
        for query in ["ATI", "architecture", "topology", "架构", "文件放置"] {
            assert!(setting.matches(query), "{query}");
        }
        let mut document: DocumentMut =
            "# preserve\n[coding]\nauto_review = false\nmax_rounds = 42\n"
                .parse()
                .unwrap();
        for enabled in [true, false] {
            setting.patch(&mut document, &enabled.to_string()).unwrap();
            let config: Config = toml::from_str(&document.to_string()).unwrap();
            assert_eq!(config.coding.architecture_topology, enabled);
            assert_eq!(setting.value(&config), enabled.to_string());
            assert!(!config.coding.auto_review);
            assert_eq!(config.coding.max_rounds, 42);
            assert!(document.to_string().contains("# preserve"));
        }
        let before = document.to_string();
        assert!(setting.patch(&mut document, "maybe").is_err());
        assert_eq!(document.to_string(), before);
        setting.reset(&mut document);
        let reset: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(!reset.coding.architecture_topology);
        assert!(!document.to_string().contains("architecture_topology"));
    }

    #[test]
    fn auto_review_is_a_separate_default_on_config_switch() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "coding.auto_review")
            .unwrap();
        assert_eq!(setting.value(&Config::default()), "true");
        let mut document = DocumentMut::new();
        setting.patch(&mut document, "false").unwrap();
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(!config.coding.auto_review);
        assert_eq!(setting.value(&config), "false");
        assert!(matches!(setting.apply, ApplyPolicy::AgentReassemble));
    }

    #[test]
    fn shell_guard_policy_defaults_to_prompt_and_patches_strict() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "coding.shell_guard_policy")
            .unwrap();
        let mut document = DocumentMut::new();
        let defaults = Config::default();
        assert_eq!(setting.value(&defaults), "prompt");
        assert_eq!(setting.apply, ApplyPolicy::CapabilityReprepare);

        setting.patch(&mut document, "strict").unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&configured), "strict");
        assert!(document
            .to_string()
            .contains("shell_guard_policy = \"strict\""));
    }

    #[test]
    fn shell_guard_policy_reads_legacy_recover_as_prompt() {
        // The retired `recover` value must keep parsing (as `prompt`) so an existing
        // TOML does not break on upgrade.
        let configured: Config =
            toml::from_str("[coding]\nshell_guard_policy = \"recover\"\n").unwrap();
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "coding.shell_guard_policy")
            .unwrap();
        assert_eq!(setting.value(&configured), "prompt");
    }

    #[test]
    fn upstream_retry_max_attempts_round_trips_and_defaults_none() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.id == "network.upstream_retry_max_attempts")
            .expect("upstream_retry_max_attempts is in the catalog");
        assert!(matches!(
            setting.kind,
            SettingKind::Integer { min: 0, max: 20 }
        ));

        // Absent from config → None → empty rendered value (not "0").
        let empty: Config = toml::from_str("").unwrap();
        assert_eq!(empty.network.upstream_retry_max_attempts, None);
        assert_eq!(setting.value(&empty), "");

        // patch writes it under [network]; value() renders it back.
        let mut document = DocumentMut::new();
        setting.patch(&mut document, "6").unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(configured.network.upstream_retry_max_attempts, Some(6));
        assert_eq!(setting.value(&configured), "6");

        // Empty input clears it back to None (the /config editor submits the
        // blank field as `Some("")`, so Integer must treat empty as a reset —
        // otherwise this Option<Integer> could never be un-set from the UI).
        setting.patch(&mut document, "").unwrap();
        let cleared: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(cleared.network.upstream_retry_max_attempts, None);
        assert!(!document.to_string().contains("upstream_retry_max_attempts"));
    }

    #[test]
    fn mode_switch_key_round_trips_shift_tab_and_tab() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "ui.mode_switch_key")
            .expect("mode_switch_key is in the catalog");
        assert!(matches!(setting.kind, SettingKind::Choice(_)));

        let mut document = DocumentMut::new();
        setting.patch(&mut document, "tab").unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(
            configured.ui.mode_switch_key,
            crate::config::ModeSwitchKey::Tab
        );
        assert_eq!(setting.value(&configured), "tab");

        setting.patch(&mut document, "shift_tab").unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(
            configured.ui.mode_switch_key,
            crate::config::ModeSwitchKey::ShiftTab
        );
        assert_eq!(setting.value(&configured), "shift_tab");
    }

    #[test]
    fn mode_switch_key_defaults_and_value_reflects_platform_default() {
        // A config with no `[ui]` section adopts the platform default, and the
        // catalog's `value()` renders the same snake_case token round-trips use.
        let configured: Config = toml::from_str("").unwrap();
        let expected = if cfg!(target_env = "ohos") {
            crate::config::ModeSwitchKey::Tab
        } else {
            crate::config::ModeSwitchKey::ShiftTab
        };
        assert_eq!(configured.ui.mode_switch_key, expected);

        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "ui.mode_switch_key")
            .unwrap();
        let expected_token = if cfg!(target_env = "ohos") {
            "tab"
        } else {
            "shift_tab"
        };
        assert_eq!(setting.value(&configured), expected_token);
    }

    #[test]
    fn ui_mouse_defaults_on_and_the_catalog_reflects_the_config() {
        // The whole point of the setting: `[ui] mouse` is read back into the
        // config AND the catalog renders the value on disk — the two ways the
        // dead-key version silently failed.
        let on: Config = toml::from_str("").unwrap();
        // On except where the terminal reports no mouse (HarmonyOS): the
        // default is what is in effect there, and `/config` shows it.
        assert_eq!(on.ui.mouse, !cfg!(target_env = "ohos"), "mouse default");
        assert_eq!(
            Config::default().ui.mouse,
            on.ui.mouse,
            "the empty file and the built-in default agree"
        );
        let setting = SETTINGS.iter().find(|s| s.id == "ui.mouse").unwrap();
        assert_eq!(setting.value(&on), on.ui.mouse.to_string());

        let off: Config = toml::from_str("[ui]\nmouse = false\n").unwrap();
        assert!(!off.ui.mouse, "`mouse = false` is honoured, not discarded");
        assert_eq!(setting.value(&off), "false");
    }

    #[test]
    fn diff_wrap_defaults_on_and_is_editable_through_config() {
        let config = Config::default();
        assert!(config.ui.wrap_diff);
        let empty: Config = toml::from_str("").unwrap();
        assert!(empty.ui.wrap_diff);
        let setting = SETTINGS.iter().find(|s| s.id == "ui.wrap_diff").unwrap();
        assert_eq!(setting.value(&config), "true");
        assert_eq!(setting.apply, ApplyPolicy::ImmediateUi);
        let mut document = "# keep\n".parse::<toml_edit::DocumentMut>().unwrap();
        setting.patch(&mut document, "false").unwrap();
        let saved: Config = toml::from_str(&document.to_string()).unwrap();
        assert!(!saved.ui.wrap_diff);
        assert_eq!(setting.value(&saved), "false");
        assert!(document.to_string().contains("# keep"));
    }

    #[test]
    fn the_copy_picker_is_on_until_it_is_turned_off() {
        let empty: Config = toml::from_str("").unwrap();
        assert!(empty.ui.copy_picker && Config::default().ui.copy_picker);
        let setting = SETTINGS.iter().find(|s| s.id == "ui.copy_picker").unwrap();
        assert_eq!(setting.value(&empty), "true");
        let mut document = DocumentMut::new();
        setting.patch(&mut document, "false").unwrap();
        let saved: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&saved), "false");
    }

    #[test]
    fn init_prompt_file_is_editable_and_empty_input_resets_it() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "init_prompt_file")
            .unwrap();
        let mut document = DocumentMut::new();
        setting.patch(&mut document, "prompts/init-zh.md").unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&configured), "prompts/init-zh.md");

        setting.patch(&mut document, "  ").unwrap();
        assert!(!document.to_string().contains("init_prompt_file"));
    }

    #[test]
    fn retry_attempts_patch_the_selected_legacy_provider_and_reset_cleanly() {
        let source = r#"
default_provider = "legacy"
[providers.legacy]
type = "openai"
model = "model-a"
base_url = "https://example.invalid/v1"
"#;
        let mut document = source.parse::<DocumentMut>().unwrap();

        patch_selection_retry_max_attempts(&mut document, "legacy", Some("5")).unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(selection_retry_max_attempts(&configured, "legacy"), Some(5));

        patch_selection_retry_max_attempts(&mut document, "legacy", None).unwrap();
        let reset: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(selection_retry_max_attempts(&reset, "legacy"), None);
    }

    #[test]
    fn retry_attempts_patch_quoted_new_schema_model_and_reject_zero() {
        let source = r#"
default_model = "account/model"
[provider_accounts.account]
provider = "openai"
[models."account/model"]
account = "account"
model = "model-a"
"#;
        let mut document = source.parse::<DocumentMut>().unwrap();

        patch_selection_retry_max_attempts(&mut document, "account/model", Some("9")).unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(
            selection_retry_max_attempts(&configured, "account/model"),
            Some(9)
        );
        assert!(
            patch_selection_retry_max_attempts(&mut document, "account/model", Some("0")).is_err()
        );
    }

    #[test]
    fn retry_attempts_never_materialize_runtime_only_selections() {
        let mut document = "default_provider = \"persisted\"\n"
            .parse::<DocumentMut>()
            .unwrap();

        let error =
            patch_selection_retry_max_attempts(&mut document, "oauth-runtime-only", Some("5"))
                .unwrap_err()
                .to_string();

        assert!(error.contains("temporary or not persisted"), "{error}");
        assert!(!document.to_string().contains("oauth-runtime-only"));
        assert!(!document.to_string().contains("retry_max_attempts"));
    }

    #[test]
    fn resumed_history_toggle_preserves_custom_row_cap() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "ui.truncate_resumed_history")
            .unwrap();

        let mut document = "[ui]\nhistory_replay_max_rows = 777\n"
            .parse::<DocumentMut>()
            .unwrap();
        let configured: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&configured), "true");

        setting.patch(&mut document, "false").unwrap();
        assert!(document
            .to_string()
            .contains("history_replay_max_rows = 777"));
        assert!(document
            .to_string()
            .contains("truncate_resumed_history = false"));
        let unlimited: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&unlimited), "false");

        setting.patch(&mut document, "true").unwrap();
        assert!(document
            .to_string()
            .contains("history_replay_max_rows = 777"));
        let restored: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&restored), "true");
    }

    #[test]
    fn enabling_resumed_history_truncation_migrates_legacy_zero_cap() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "ui.truncate_resumed_history")
            .unwrap();
        let mut document = "[ui]\nhistory_replay_max_rows = 0\n"
            .parse::<DocumentMut>()
            .unwrap();
        let legacy: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&legacy), "false");

        setting.patch(&mut document, "true").unwrap();
        assert!(!document.to_string().contains("history_replay_max_rows"));
        assert!(document
            .to_string()
            .contains("truncate_resumed_history = true"));

        setting.reset(&mut document);
        assert!(!document.to_string().contains("truncate_resumed_history"));
        let reset: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&reset), "true");
    }

    #[test]
    fn reasoning_stop_retries_are_editable_and_reset_to_two() {
        let setting = SETTINGS
            .iter()
            .find(|setting| setting.id == "coding.max_reasoning_continuations")
            .unwrap();
        let mut document = DocumentMut::new();
        assert_eq!(setting.value(&Config::default()), "2");
        for value in ["0", "3"] {
            setting.patch(&mut document, value).unwrap();
            let config: Config = toml::from_str(&document.to_string()).unwrap();
            assert_eq!(setting.value(&config), value);
        }
        assert!(setting.patch(&mut document, "4").is_err());
        assert!(setting.patch(&mut document, "-1").is_err());
        setting.reset(&mut document);
        let config: Config = toml::from_str(&document.to_string()).unwrap();
        assert_eq!(setting.value(&config), "2");
    }

    #[test]
    fn runtime_owned_settings_require_reprepare() {
        for id in [
            "keep_interrupted_context",
            "tools.todo.enabled",
            "tools.atomgit.enabled",
            "tools.todo.eager",
            "coding.max_rounds",
            "coding.max_reasoning_continuations",
            "coding.architecture_topology",
            "coding.shell_guard_policy",
            "coding.bash_timeout_action",
            "subagent.max_concurrent",
            "subagent.max_rounds",
            "team.max_members",
            "ui.ai_session_naming",
            "ui.next_prompt_suggestions",
            "datalog.enabled",
            "lsp.enabled",
            "lsp.auto_detect",
        ] {
            let setting = SETTINGS.iter().find(|setting| setting.id == id).unwrap();
            let expected = match id {
                "tools.todo.enabled"
                | "coding.architecture_topology"
                | "tools.atomgit.enabled"
                | "subagent.max_concurrent"
                | "subagent.max_rounds"
                | "team.max_members"
                | "datalog.enabled"
                | "lsp.enabled"
                | "lsp.auto_detect"
                | "coding.bash_timeout_action"
                | "coding.shell_guard_policy" => ApplyPolicy::CapabilityReprepare,
                _ => ApplyPolicy::AgentReassemble,
            };
            assert_eq!(setting.apply, expected, "{id}");
        }
    }
}

#[cfg(test)]
mod scrollbar_setting_tests {
    #[test]
    fn scrollbar_modes_round_trip_and_invalid_values_are_rejected() {
        let spec = super::SETTINGS
            .iter()
            .find(|s| s.id == "ui.scrollbar")
            .unwrap();
        let mut doc = toml_edit::DocumentMut::new();
        for mode in ["auto", "always", "hidden"] {
            spec.patch(&mut doc, mode).unwrap();
            let config: crate::config::Config = toml::from_str(&doc.to_string()).unwrap();
            assert_eq!(spec.value(&config), mode);
        }
        assert!(spec.patch(&mut doc, "sometimes").is_err());
        assert_eq!(spec.value(&crate::config::Config::default()), "hidden");
    }
}
