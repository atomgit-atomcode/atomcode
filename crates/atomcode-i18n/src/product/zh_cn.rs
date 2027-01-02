use super::messages::Msg;
use std::borrow::Cow;

pub(super) fn zh_cn(msg: Msg<'_>) -> Cow<'static, str> {
    match msg {
        Msg::RecapTaskCounts { completed, active, pending } => format!("任务清单记录：已完成 {completed}，进行中 {active}，待办 {pending}。请与实际工作及测试结果核对。").into(),
        Msg::RecapTasksUnavailable => "任务清单状态暂不可用，请核对后再判断完成情况。".into(),
        Msg::WelcomeBannerLine1 =>
            "欢迎使用 {brand}，请选择一项开始：".into(),
        Msg::WelcomeBannerLine2 =>
            "（↑↓ 切换，Enter 确认，Esc 跳过）".into(),
        Msg::WelcomeOptionCodingPlan => "配置 CodingPlan".into(),
        Msg::WelcomeOptionCodingPlanHint => "免费额度 · 推荐".into(),
        Msg::WelcomeOptionConfigureManually => "手动配置".into(),
        Msg::WelcomeOptionConfigureManuallyHint => "使用 API key".into(),
        Msg::WelcomeOptionSkip => "暂时跳过".into(),
        Msg::WelcomeOptionSkipHint => "稍后再说".into(),

        // ── /login（完整配置流程） ──
        Msg::CodingPlanSetupFailed { error } =>
            format!("CodingPlan 设置失败：{error}").into(),
        Msg::CpReauthAfter401 =>
            "  ⚠ 登录凭据已失效 — 正在重新登录...\n".into(),
        Msg::ChatAuthExpired =>
            "认证已过期，请执行 /login 重新登录".into(),
        Msg::ChatFreshAuthRejected { detail } =>
            format!("刚刷新的登录凭据仍被服务端拒绝（HTTP 401），可能是服务端问题。请稍后重试；若持续出现，再执行 /login 重新登录。服务端返回：{detail}").into(),
        Msg::ChatEndpointNotFound { code, url, suggestion, detail } => {
            let try_it = suggestion.map(|s| format!("，可以试试 {s}")).unwrap_or_default();
            let said = if detail.trim().is_empty() {
                String::new()
            } else {
                format!("服务端返回：{}", detail.trim())
            };
            format!(
                "请求地址不存在（HTTP {code}）：POST {url}。多半是 base_url 不对，常见是少了版本路径（如 /v1、/v4）{try_it}；请检查这个 provider 的 base_url。{said}"
            )
            .into()
        }
        Msg::ChatModelUnavailable { code, detail } => {
            let said = if detail.trim().is_empty() {
                String::new()
            } else {
                format!("服务端返回：{}", detail.trim())
            };
            format!("这个模型现在用不了（HTTP {code}），可能已下架、改名，或不支持调用工具。请用 /model 换一个。{said}").into()
        }
        Msg::ChatUpstreamErrorBody { url, detail } => format!("模型服务没有回复，返回了错误：{detail}（POST {url}）。请稍后再试。").into(),
        Msg::ProviderContentBlocked { output, detail } => {
            let (what, reword) = match output {
                Some(true) => ("这次回复", "换个说法"),
                Some(false) => ("这次请求", "改写大段日志或敏感字词"),
                None => ("这次对话", "换个说法"),
            };
            format!("模型服务商的内容审核拦截了{what}。可以直接重发（常能通过）、{reword}，或用 /model 换一个服务商。详情：{detail}").into()
        }
        Msg::ProbeReachable { url } => format!("✓ 连通检测：{url} 能按 OpenAI 兼容接口正常应答。").into(),
        Msg::ProbeKeyRejected { url, status } => format!(
            "⚠ 连通检测：地址 {url} 是对的，但 API key 被拒绝（HTTP {status}）——请检查 key。"
        )
        .into(),
        Msg::ProbeModelMissing { url, model } => format!(
            "⚠ 连通检测：地址 {url} 和 key 都没问题，但服务端说模型「{model}」不存在——请检查模型名。"
        )
        .into(),
        Msg::ProbeWrongPath { url, found, fix } => match fix {
            Some(fix) => format!(
                "✗ 连通检测：{url} 不是 OpenAI 兼容接口（返回了 {found}）。把 base_url 改成 {fix} 就能连通（已实测）。"
            )
            .into(),
            None => format!(
                "✗ 连通检测：{url} 不是 OpenAI 兼容接口（返回了 {found}）。base_url 可能少了或写错了版本路径（如 /v1、/v4），请对照服务商文档检查。"
            )
            .into(),
        },
        Msg::ProbeUnreachable { url, reason } => format!(
            "✗ 连通检测：连不上 {url}（{reason}）——请检查地址、网络或代理（/proxy）。"
        )
        .into(),
        Msg::ProbeUnexpected { url, status, detail } => format!(
            "⚠ 连通检测：{url} 返回 HTTP {status}：{detail}。暂时无法判断配置是否正确，可以直接试着发一条消息。"
        )
        .into(),
        Msg::ChatNotAnEventStream { url, content_type, head, suggestion } => {
            let try_it = suggestion.map(|s| format!("，可以试试 {s}")).unwrap_or_default();
            format!("这个地址返回的不是模型的回复，多半是 base_url 少了版本路径（如 /v1）{try_it}。请求：POST {url}；content-type：{content_type}；返回开头：{head}").into()
        }
        Msg::NetworkConnectHint => "网络连接失败。请检查网络、防火墙和代理设置（/proxy 或 HTTPS_PROXY），然后重试 /login。".into(),
        Msg::LoginProxyRefused => "代理服务器拒绝连接。请检查代理程序和端口。如果网络允许直连，可执行 /proxy no_proxy 后重试 /login。".into(),
        Msg::LoginCertificateNotTrusted => "服务器证书不受信任。如果公司网络使用自己的证书，请把它加入系统证书库后重试，或用环境变量 ATOMCODE_CA_BUNDLE 指定它的 PEM 文件并重启。".into(),
        Msg::NetworkConnectHintNoResolver =>
            "网络连接失败，且本机 /etc/resolv.conf 不可读。Termux 环境会尝试使用 $PREFIX/etc/resolv.conf，请检查该文件中是否有可用的 nameserver，并检查网络与代理。也可临时挂载有效配置：proot -b $PREFIX/etc/resolv.conf:/etc/resolv.conf atomcode。".into(),
        Msg::CpSetupHeader =>
            "  {brand} CodingPlan 配置：\n\n".into(),
        Msg::CpLoggedIn { who, username, email } =>
            format!("  ✓ 已登录：{} ({}，{})\n", who, username, email).into(),
        Msg::CpStepSkipped { reason } =>
            format!("  ✓ {}\n", reason).into(),
        Msg::CpLoginFailed { error } =>
            format!("  × 登录失败 — {}\n", error).into(),
        Msg::CpClaimed { message, plan_type } =>
            format!("  ✓ CodingPlan 已领取 — {}（CodingPlan {}）\n", message, plan_type).into(),
        Msg::CpClaimSuccessFallback => "成功".into(),
        Msg::CpAlreadyClaimed { reason } =>
            format!("  ✓ CodingPlan 已领取 — {}\n", reason).into(),
        Msg::CpClaimFailed { error } =>
            format!("  × CodingPlan 套餐配置失败 — {}\n", error).into(),
        Msg::CpClaimFailedBare =>
            "  × CodingPlan 套餐配置失败\n".into(),
        Msg::CpClaimTierSucceeded { plan } =>
            format!("  ✓ {} 生效\n", plan).into(),
        Msg::CpClaimTierAlreadyHeld { plan } =>
            format!("  ✓ {} 生效\n", plan).into(),
        Msg::CpClaimTierFailed { tier, reason } =>
            format!("  × CodingPlan {} 套餐配置失败 — {}\n", tier, reason).into(),
        Msg::CpAddedProviders { accounts, models } =>
            format!("  ✓ 已添加 {} 个账号 · {} 个模型：\n", accounts, models).into(),
        Msg::CpLocked { name } =>
            // SGR 31 / 39 = 标准红前景 + 默认色重置。用标准色（不
            // 是亮色）让终端按当前主题映射 —— Solarized / Dracula /
            // 浅色模式都会落到各自的「红」上，不会被一个写死的 RGB
            // 锁住。retained 渲染器走严格 sanitizer 会把 SGR 剥光，
            // 但 `× … （需要升级成 Pro 以上套餐）` 文本本身仍能传达含义。
            format!("      \x1b[31m× {}  （需要升级成 Pro 以上套餐）\x1b[39m\n", name).into(),
        Msg::CpProviderRow { provider, model, default_suffix } =>
            format!("      • {}  ·  {}{}\n", provider, model, default_suffix).into(),
        Msg::CpDefaultSuffix => "  （默认）".into(),
        Msg::CpVisionAuto { kind } =>
            format!("  ✓ 视觉预处理器 → {}  （自动检测）\n", kind).into(),
        Msg::CpVisionUserSupplied { kind } =>
            format!("  ✓ 视觉预处理器 → {}  （保留用户设置）\n", kind).into(),
        Msg::CpVisionCleared =>
            "  ⚠ 视觉预处理器已清除 — 当前模型列表中没有可用的 VL/OCR 模型\n".into(),
        Msg::CpModelsSkipped { reason } =>
            format!("  ✓ 模型步骤已跳过 — {}\n", reason).into(),
        Msg::CpModelsFailed { error } =>
            format!("  × 模型步骤失败 — {}\n", error).into(),
        Msg::CpPlanStatusAuthExpired =>
            "登录已过期，请重新登录以确认 CodingPlan 套餐档位。".into(),
        Msg::CpPlanStatusUnavailable =>
            "暂时无法查询 CodingPlan 套餐状态，请稍后再试。".into(),
        Msg::CpPlanNotActive =>
            "账号当前没有生效的 CodingPlan 套餐。如果仍在审核中，请在审核通过后再次同步。".into(),
        Msg::CpPlanUnknownTier =>
            "无法识别服务端返回的 CodingPlan 套餐档位。".into(),
        Msg::CpStatusHeader =>
            "  ✓ CodingPlan 状态：\n".into(),
        Msg::CpPlanPending { plan } =>
            format!("      套餐：{}  ·  正在激活\n", plan).into(),
        Msg::CpPlanActive { plan, expires_at, remaining_days, total_days } =>
            format!(
                "      套餐：{}  ·  到期时间 {}（剩余 {}d / 共 {}d）\n",
                plan, expires_at, remaining_days, total_days,
            ).into(),
        Msg::CpUsageLine { usage, reset_at, duration } =>
            format!("      用量：{}  ·  重置于 {}（{} 后）\n", usage, reset_at, duration).into(),
        Msg::CpWindowQuotaExhausted =>
            "      ⚠ 当前窗口配额已耗尽\n".into(),
        Msg::CpWindowQuotaHint { hint } =>
            format!("      ⚠ {}\n", hint).into(),
        Msg::CpStatusFetchSkipped { reason } =>
            format!("  ⚠ 状态获取已跳过 — {}\n", reason).into(),
        Msg::CpStatusFetchFailed { error } =>
            format!("  ⚠ 状态获取失败（非致命） — {}\n", error).into(),
        Msg::CpOfficialBuildRequired => Cow::Borrowed(
            "此功能需要官方 {brand} 构建，请前往 \
             https://atomgit.com/atomgit_atomcode/atomcode/releases 下载安装。",
        ),
        Msg::CpAuthRequired => Cow::Borrowed(
            "未登录 {brand} CodingPlan。请运行 /login 完成登录后再发送请求。",
        ),
        Msg::CpSignStaleClockSkew => Cow::Borrowed(
            "请求被服务端拒绝：签名时间戳已过期。请校准本地系统时间（NTP 同步）后重试。",
        ),
        Msg::CpSignReplayPersisted => Cow::Borrowed(
            "请求多次被识别为重放，请重新运行命令。",
        ),
        Msg::CpSignVersionTooOld => Cow::Borrowed(
            "当前 {brand} 版本过旧，已不兼容 CodingPlan。请升级 {brand} 后继续使用。",
        ),
        Msg::CpUpgradeRequired => Cow::Borrowed(
            "需要升级才能继续使用 CodingPlan，请前往官方发布页安装最新版 {brand}。",
        ),

        Msg::ErrUnsupportedLocale { input } =>
            format!("不支持的语言：{input}").into(),

        // ── 状态栏 ──
        Msg::StatusNoProvider =>
            "未配置 Provider · 使用 /provider 配置".into(),
        Msg::StatusRuntimeUnavailable =>
            "Runtime 不可用 · 请重启或查看上方错误".into(),
        Msg::StatusOfficialBuildRequired =>
            "CodingPlan 需要官方构建".into(),
        Msg::StatusUpgradeHint { version } =>
            format!("↑ {version} 可用 · 使用 /upgrade 升级").into(),
        Msg::StatusModelNotConfigured =>
            "（未配置）".into(),
        Msg::StatusWebuiHint =>
            "提示：使用 /webui 在浏览器中打开 {brand}".into(),

        // ── /status 命令主体 ──
        Msg::StatusBody { model, dir, config } =>
            format!(
                "  模型：    {}\n  目录：    {}\n  配置文件：{}\n",
                model, dir, config,
            ).into(),
        Msg::StatusLoginLoggedIn { user } =>
            format!("  登录：  {}\n", user).into(),
        Msg::StatusLoginNotSignedIn =>
            "  登录：  未登录（运行 /login）\n".into(),
        Msg::StatusCpNotSignedIn =>
            "  CodingPlan：（未登录 — 运行 /login 进行配置）\n".into(),
        Msg::StatusCpFetchFailed { error } =>
            format!("  CodingPlan：（状态获取失败 — {}）\n", error).into(),
        Msg::StatusCpAuthExpired =>
            "  CodingPlan：（登录已过期 — 运行 /login 重新登录）\n".into(),
        Msg::StatusCpNoActive =>
            "  CodingPlan：（无激活套餐 — 运行 /login）\n".into(),
        Msg::StatusCpLine { plan, expires_at, remaining_days, total_days } =>
            format!(
                "  CodingPlan：{}  ·  到期 {}（{}d / 共 {}d）\n",
                plan, expires_at, remaining_days, total_days,
            ).into(),
        Msg::StatusCpUsage { usage, reset_at, duration } =>
            format!("  用量：{}  ·  重置于 {}（{} 后）\n", usage, reset_at, duration).into(),
        Msg::StatusCpWindowExhausted =>
            "  ⚠ 当前窗口配额已耗尽\n".into(),
        Msg::StatusCpWindowHint { hint } =>
            format!("  ⚠ {}\n", hint).into(),
        Msg::StatusInstructionFilesHeader =>
            "  指令文件：\n".into(),
        Msg::StatusInstructionScopeGlobal => "用户全局".into(),
        Msg::StatusInstructionScopeProject => "项目共享".into(),
        Msg::StatusInstructionScopeUser => "用户项目覆盖".into(),
        Msg::StatusInstructionPresent { path, label, scope } =>
            format!("    ✓ {scope}（{label}）：{path}\n").into(),
        Msg::StatusInstructionMissing { path, label, scope } =>
            format!("    × {scope}（{label}）：{path} — 未找到\n").into(),
        Msg::StatusMemoryFilesHeader => "  记忆文件：\n".into(),
        Msg::StatusMemoryScopeGlobal => "用户全局".into(),
        Msg::StatusMemoryScopeProject => "项目记忆".into(),
        Msg::StatusMemoryScopeLocal => "本机记忆".into(),
        Msg::StatusMemoryInjection => "注入状态".into(),
        Msg::MemoryEntryCatalog => "条目元数据".into(),
        Msg::MemoryOriginalSource => "原始源文本".into(),
        Msg::MemoryReviewTitle => "# 记忆注入状态\n\n".into(),
        Msg::MemoryDiskPreview { budget, chars } => format!("## 磁盘最新预览\n\n三层记忆和知识索引共用 {budget} 字符预算，本次预览为 {chars} 字符。这是磁盘内容的预算选择结果，不代表当前会话已加载。\n").into(),
        Msg::MemoryScopeSelection { scope, path, loaded, selected, omitted, shortened } => format!("\n### {scope} — {path}\n\n读入 {loaded} 条，选中 {selected} 条，省略 {omitted} 条，缩短 {shortened} 条。\n").into(),
        Msg::MemoryPartialRead => "\n普通条目保留最近 64 KiB，置顶候选另行扫描并最多保留 64 KiB；其余条目未纳入本次计数。\n".into(),
        Msg::MemoryReadFailed { error } => format!("\n读取失败：{error}\n").into(),
        Msg::MemoryLinesSkipped { lines } => format!("\n第 {lines} 行无法识别，没有生效。\n").into(),
        Msg::MemoryUnreadable { path, error } => format!("{path} 读取失败，里面的记忆没有生效：{error}").into(),
        Msg::MemoryLinesUnreadable { path, lines } => format!("{path} 第 {lines} 行无法识别，没有生效。请改正后新建会话。").into(),
        Msg::MemoryForgotten { count } => format!("已删除 {count} 条记忆：").into(),
        Msg::MemoryForgetNoMatch { keyword } => format!("没有匹配“{keyword}”的记忆。").into(),
        Msg::MemoryForgetKeptGlobal { count } => format!("全局记忆里还有 {count} 条匹配，没有删除。要删除请用 /forget --global。").into(),
        Msg::MemoryKnowledgeReview { path, state } => format!("\n### 知识索引\n\n{path}\n\n{state}；链接文件的正文不会自动注入。\n").into(),
        Msg::MemoryIndexIncluded => "已纳入路由索引".into(),
        Msg::MemoryIndexNotIncluded => "未纳入索引（文件不存在、为空、读取失败或超出预算）".into(),
        Msg::MemoryIndexLimited => "\n索引已缩短或省略，需要时请读取完整索引。\n".into(),
        Msg::MemorySessionLogged { present, matches } => format!("## 会话日志中的记忆\n\n仍在投影上下文中：{present}。与磁盘最新预览一致：{matches}。\n\n").into(),
        Msg::MemoryInjectionDisabled => "这个会话没有开启记忆。\n\n".into(),
        Msg::MemoryNotLoggedYet => "还没有把记忆交给模型。第一条消息会带上以下内容：\n\n".into(),
        Msg::MemoryNotLogged => "本会话没有记忆注入记录。磁盘修改不会自动注入已有会话。\n\n".into(),
        Msg::MemoryEntrySelected => "选中".into(),
        Msg::MemoryEntryOmitted => "省略".into(),
        Msg::MemoryEntryExpired => "已过期（保留内容，新会话不注入）".into(),
        Msg::MemoryInvalidDays => "期限必须是 1 至 36500 的整数天数".into(),
        Msg::MemoryExpiryConflict => "到期选项冲突，或不适用于此操作".into(),
        Msg::MemoryEntryInactive => "未启用".into(),
        Msg::MemoryArgUnclosedQuote => "记忆参数的引号未闭合".into(),
        Msg::MemoryArgQuoteSpacing => "引号后的参数需要空格".into(),
        Msg::MemoryArgNeedsValue { arg } => format!("{arg} 需要一个值").into(),
        Msg::MemoryArgUnknown { arg } => format!("不认识记忆参数：{arg}").into(),
        Msg::MemoryCommandSyntax => "用法：/memory [筛选参数]，或 /memory update|pin|unpin|deprecate <ID>".into(),
        Msg::MemoryIdKeywordConflict => "不能同时指定 ID 和删除关键词".into(),
        Msg::MemoryUnexpectedContent => "此记忆操作不接受正文参数".into(),
        Msg::MemoryInvalidStatus => "记忆状态只能是 active、outdated 或 deprecated".into(),
        Msg::MemoryJsonListOnly => "--json 仅用于记忆列表".into(),
        Msg::MemoryListFilters => "记忆列表支持 --topic、--status 和范围筛选".into(),
        Msg::MemoryIdRequired => "此记忆操作需要条目 ID".into(),
        Msg::MemoryRememberRequired => "/remember 需要记忆正文".into(),
        Msg::MemoryForgetRequired => "/forget 需要关键词，或用 --id 精确废弃".into(),
        Msg::MemoryFilteredDetails => "条目明细按请求筛选；预算总计和会话实际注入内容仍完整展示。\n\n".into(),
        Msg::MemoryEntryShortened => "缩短".into(),
        Msg::MemoryInjectionIncomplete => "记忆未完整加载，请用 /memory 查看".into(),
        Msg::MemorySelectionWarning { omitted, shortened, failures, partial } => format!("省略 {omitted} 条，缩短 {shortened} 条，读取失败 {failures} 处，文件或索引未完整加载：{partial}。请用 /memory 查看。").into(),
        Msg::StatusMemoryPresent { path, scope } =>
            format!("    ✓ {scope}：{path}\n").into(),
        Msg::StatusMemoryMissing { path, scope } =>
            format!("    × {scope}：{path} — 未找到\n").into(),

        // ── 帮助 ──
        Msg::HelpGroupSession => "会话与上下文".into(),
        Msg::HelpGroupTask => "任务".into(),
        Msg::HelpGroupCode => "代码".into(),
        Msg::HelpGroupMode => "模式".into(),
        Msg::HelpGroupMemory => "长期记忆".into(),
        Msg::HelpGroupConfig => "配置".into(),
        Msg::HelpGroupScreen => "界面".into(),
        Msg::HelpGroupContent => "内容".into(),
        Msg::HelpGroupDevices => "多端".into(),
        Msg::HelpGroupInfo => "信息".into(),
        Msg::HelpGroupExtension => "扩展".into(),
        Msg::HelpGroupCustom => "自定义命令".into(),
        Msg::HelpGroupOther => "其他".into(),
        Msg::KeybindingsHelp => r#"  键盘快捷键

  ── 输入 ──
    Enter                            发送消息
    \ 后接 Enter                     插入换行（所有终端通用）
    Shift / Alt / Ctrl+Enter         插入换行 *
    Ctrl+J                           插入换行 *
    /                                打开斜杠命令菜单
    Tab                              接受斜杠菜单、文件路径等补全
    Backspace / Ctrl+H               删除上一个字符
    Delete / Ctrl+?                  删除下一个字符
    Ctrl+W                           删除前一个单词
    Ctrl+U                           清空当前行
    Ctrl+K                           删除到行尾
    Ctrl+A / Home                    跳到行首
    Ctrl+E / End                     跳到行尾
    Left / Right                     光标左右移动

  ── 历史 ──
    Up / Down                        上一条 / 下一条输入
    Ctrl+R                           反向搜索；再次按下继续向前查找
    Right                            接受下一步建议（不会自动发送）

  ── 模式与模型 ──
    Shift+Tab                        无补全菜单时切换到下一个执行模式（/config 里 ui.mode_switch_key=tab 可改用 Tab 切换、→/Enter 补全；鸿蒙默认即 tab）
    F2 / Shift+F2                    下一个 / 上一个模型（Mac：Fn+F2 / Fn+Shift+F2）
    /effort                          切换推理强度（reasoning_effort，无快捷键）

  ── 翻看输出 ──
    Shift+Up / Shift+Down            向上 / 向下滚动一行
    PageUp / PageDown                向上 / 向下滚动 10 行（鸿蒙：Fn+↑ / Fn+↓）
    Alt+Up / Alt+Down                跳到上一条 / 下一条消息
    Ctrl+Up / Ctrl+Down              跳到上一条 / 下一条用户消息
    Home / End                       空输入时跳到对话顶部 / 底部
    鼠标滚轮                         滚动聊天区
    鼠标拖选                         选择文本
    Shift+鼠标拖选                   使用终端原生文本选择
    Ctrl+Shift+C                     复制 {brand} 选区

  ── 流程控制 ──
    Esc                              清空输入 / 关闭弹层 / 取消当前操作
    Esc Esc                          空闲且输入为空时撤销上一轮
    Ctrl+C                           取消当前操作；空闲时再次按下退出
    Ctrl+O / Alt+R                   折叠 / 展开推理过程
    Ctrl+T                           折叠 / 展开工具实时输出
    Ctrl+V / Ctrl+Alt+V              粘贴文本或图片 **

  ── 斜杠菜单 / 弹层导航 ──
    Up / Down                        移动选择
    Enter                            确认
    Esc                              取消 / 关闭弹层
    Tab                              在斜杠菜单中插入当前高亮命令
    1..9                             审批 / 交互提问中选择对应选项
    y / a / n                        审批时允许一次 / 始终允许 / 拒绝

  * 组合键需要终端能区分修饰键。目前已知支持的有：
     Kitty / WezTerm / iTerm2（启用 Report Modifiers）/
     Windows Terminal / Ghostty / Warp。其他终端（包括 macOS
     Apple Terminal、默认 xterm、GNOME Terminal、VS Code 集成
     终端）不区分 Shift+Enter 与 Enter，请用 \ + Enter。
  ** Ctrl+Alt+V 是终端拦截 Ctrl+V 时的备用键；Ctrl+Shift+V
     保留给终端原生纯文本粘贴。

  提示：输入 /help 查看完整斜杠命令列表。
"#.into(),

        // ── Provider 向导 ──
        Msg::ProviderWizardHeader =>
            "  管理 Provider：添加、编辑、删除或设置全局默认。按 Esc 取消。\n".into(),
        Msg::ProviderWizardCancelled =>
            "（已取消）".into(),
        Msg::ProviderMenuAddDesc => "新建 Provider 配置".into(),
        Msg::ProviderMenuEdit => "编辑".into(),
        Msg::ProviderMenuEditDesc => "修改已有 Provider 配置".into(),
        Msg::ProviderMenuDeleteDesc => "删除已有 Provider 配置".into(),
        Msg::ProviderMenuSetDefault => "设为全局默认".into(),
        Msg::ProviderMenuSetDefaultDesc => "设置默认 Provider，并切换当前会话".into(),
        Msg::ProviderImportPrompt =>
            "粘贴模板自动识别（curl / JSON / TOML），或直接回车手动填写：".into(),
        Msg::ProviderImportParsed { base_url, type_name, model } =>
            format!("已识别：{base_url} · {type_name} · {model}").into(),
        Msg::ProviderImportFailed =>
            "未能识别为模板，请重贴 curl / JSON / TOML，或留空回车手动填写。".into(),
        Msg::ProviderNoProviders =>
            "尚未配置任何 Provider。".into(),
        Msg::ProviderDeleteConfirm { name } =>
            format!("删除「{name}」？[y/N]").into(),
        Msg::ProviderDeleted { name } =>
            format!("已删除「{name}」。").into(),
        Msg::ProviderDeleteKept => "（已保留）".into(),
        Msg::ProviderDefaultSet { name } =>
            format!("默认已设为 {name}。").into(),
        Msg::ProviderAdded { name } =>
            format!("已添加账号「{name}」。已进入其模型列表，按 Ctrl+A 添加模型。").into(),
        Msg::ProviderUpdated { name } =>
            format!("已更新「{name}」。").into(),
        Msg::ProviderStepName => "Provider 名称？".into(),
        Msg::ProviderStepType => "类型？（openai / claude / ollama）".into(),
        Msg::ProviderStepTypeWithHint { current } =>
            format!("类型？[{current}]（openai / claude / ollama，留空保持不变）").into(),
        Msg::ProviderStepBaseUrl =>
            "Base URL？（例：https://api.deepseek.com/v1）".into(),
        Msg::ProviderStepBaseUrlWithHint { current } =>
            format!("Base URL？[{current}]（留空保持不变）").into(),
        Msg::ProviderDefaultHint => "Provider 默认值".into(),
        Msg::ProviderStepApiKey =>
            "API 密钥？（留空不设置）".into(),
        Msg::ProviderStepApiKeyWithHint { hint } =>
            format!("API 密钥？[{hint}]").into(),
        Msg::ProviderStepApiKeySet => "已设置 — 留空保持不变".into(),
        Msg::ProviderStepApiKeyUnset => "未设置".into(),
        Msg::ProviderStepModel => "模型？".into(),
        Msg::ProviderStepModelWithHint { current } =>
            format!("模型？[{current}]（留空保持不变）").into(),
        Msg::ProviderStepContextWindow { default } =>
            format!("上下文窗口？[{default}] tokens（留空使用默认值；如 128000 / 256000 / 512000 / 1000000，或 128k / 1m）").into(),
        Msg::ProviderStepContextWindowWithHint { current } =>
            format!("上下文窗口？[{current}] tokens（留空保持不变；如 128000 / 256000 / 512000 / 1000000，或 128k / 1m）").into(),
        Msg::ProviderContextWindowInvalid =>
            "上下文窗口必须是正整数 tokens，例如 128000 或 128k。".into(),
        Msg::ProviderNameEmpty => "名称不能为空。".into(),
        Msg::ProviderBaseUrlEmpty => "Base URL 不能为空。".into(),
        Msg::ProviderUnknownType =>
            "未知类型。请选择 openai / claude / ollama。".into(),
        Msg::ProviderUnknownTypeEdit =>
            "未知类型。请选择 openai / claude / ollama 或留空。".into(),
        Msg::ProviderModelEmpty => "模型不能为空。".into(),
        Msg::ProviderEditKeep => "（保持不变）".into(),
        Msg::ProviderTypeInferred { type_name } =>
            format!("已识别类型：{type_name}").into(),
        Msg::ProviderStepNameDefault { default } =>
            format!("Provider 名称？[{default}]（留空使用此名）").into(),
        Msg::ProviderStepProgress { current, total } =>
            format!("（{current}/{total}）").into(),

        // ── Provider 面板 ──
        Msg::ProviderPanelTabAccounts => "账号".into(),
        Msg::ProviderPanelTabModels => "模型".into(),
        Msg::ProviderPanelEmptyAccounts =>
            "（尚无 Provider 账号 — 按 Ctrl+A 添加）".into(),
        Msg::ProviderPanelNoMatchingAccounts => "（无匹配的 Provider 账号）".into(),
        Msg::ProviderPanelEmptyModels =>
            "（尚无模型 — 按 Ctrl+A 添加）".into(),
        Msg::ProviderPanelNoMatchingModels => "（无匹配的模型）".into(),
        Msg::ProviderPanelLegacyBadge => "旧".into(),
        Msg::ProviderPanelDefaultBadge => "默认".into(),
        Msg::ProviderPanelModelCount { count } => format!("{count} 个模型").into(),
        Msg::ProviderPanelAddModelRow => "＋ 添加模型".into(),
        Msg::ProviderPanelAccountsHint =>
            "筛选 · ↑↓ 选择 · Enter 模型 · Ctrl+A 添加 · Ctrl+E 编辑 · Ctrl+Dx2 删除 · Tab 切换 · Esc 关闭".into(),
        Msg::ProviderPanelManagedAccountHint =>
            "官方 CodingPlan 账号 · 仅支持查看 · Enter 模型 · Tab 切换 · Esc 关闭".into(),
        Msg::ProviderPanelModelsHint =>
            "筛选 · ↑↓ 选择 · Enter 默认/添加 · Ctrl+A 添加 · Ctrl+E 编辑 · Ctrl+Dx2 删除 · Tab 切换 · Esc 关闭".into(),
        Msg::ProviderPanelManagedModelsHint =>
            "CodingPlan 模型由 /login 管理 · ↑↓ 选择 · Enter 设为默认 · Tab 全部 · Esc 关闭".into(),
        Msg::ProviderPanelFilteredModelsHint { account } =>
            format!("〔{account}〕· ↑↓ 选择 · Enter 默认/添加 · Ctrl+A 加模型 · Ctrl+E 编辑 · Ctrl+Dx2 删除 · Tab 全部 · Esc 关闭").into(),
        Msg::ProviderPanelModelSaved { model } => format!("已保存模型「{model}」。").into(),
        Msg::ProviderPanelAddTitle => "【添加 Provider 账号】".into(),
        Msg::ProviderPanelEditAccountTitle { account } =>
            format!("【编辑账号 {account}】").into(),
        Msg::ProviderPanelAddModelTitle => "【添加模型】".into(),
        Msg::ProviderPanelEditModelTitle => "【编辑模型】".into(),
        Msg::ProviderPanelFieldVendor => "厂商".into(),
        Msg::ProviderPanelFieldAccount => "账号".into(),
        Msg::ProviderPanelFieldBaseUrl => "Base URL".into(),
        Msg::ProviderPanelFieldApiKey => "API 密钥".into(),
        Msg::ProviderPanelFieldModel => "模型".into(),
        Msg::ProviderPanelFieldVision => "图片输入".into(),
        Msg::ProviderPanelVisionAuto => "自动".into(),
        Msg::ProviderPanelVisionEnabled => "启用".into(),
        Msg::ProviderPanelVisionDisabled => "禁用".into(),
        Msg::ProviderPanelFieldEffort => "默认思考强度".into(),
        Msg::ProviderPanelFieldEffortLevels => "支持档位".into(),
        Msg::ProviderPanelFieldWindow => "上下文窗口".into(),
        Msg::ProviderPanelFieldMakeDefault => "设为默认".into(),
        Msg::ProviderPanelSwitchHint => "←→ 切换".into(),
        Msg::ProviderPanelEnvHint { env } => format!("留空使用 ${env}").into(),
        Msg::ProviderPanelDefaultValue => "默认".into(),
        Msg::ProviderPanelKeepOriginal => "留空保留原值".into(),
        Msg::ProviderPanelProviderFormHint =>
            "Tab 下一项  ←→ 切厂商  空格 勾选  Enter 保存  Esc 返回".into(),
        Msg::ProviderPanelAccountFormHint => "Tab 切换  Enter 保存  Esc 返回".into(),
        Msg::ProviderPanelModelFormHint =>
            "Tab 下一项  ←→ 切选项  空格切换  Enter 保存  Esc 返回".into(),
        Msg::ProviderPanelEffortLevelsHint =>
            "空格 启用/禁用此档位（[✓] 启用 · [ ] 未启用）  Tab 下一项  Esc 返回".into(),
        Msg::SubagentToolUses { count } => format!("{count} 次工具").into(),
        Msg::SubtaskPanelCounts { finished, total, running, pending } =>
            format!("{finished}/{total} 已完成 · {running} 运行中 · {pending} 排队").into(),
        Msg::SubagentStatusRunning => "运行中".into(),
        Msg::SubagentStatusDone => "完成".into(),
        Msg::SubagentStatusStopped => "已停止".into(),
        Msg::SubagentStatusFailed => "失败".into(),
        Msg::SubagentStatusWaiting => "排队中".into(),
        Msg::SubagentGroupFinished { kind, done, total, failed } =>
            format!("{kind} · {done}/{total} 已完成 · {failed} 失败").into(),
        Msg::SubagentGroupRunning { kind, running, total } =>
            format!("运行中 {running}/{total} {kind}…").into(),
        // ── Model 选择器 ──
        Msg::ModelSwitched { provider, model } =>
            format!("  当前会话已切换到 {provider} · {model}\n").into(),
        Msg::ModelSwitchedAndDefault { provider, model } =>
            format!("  已切换到 {provider} · {model}；已设为新会话默认\n").into(),

        // ── 会话选择器 ──
        Msg::SessionLoadFailed { error } =>
            format!("加载会话失败：{error}").into(),
        Msg::SessionResumedLabel { name } =>
            format!("已恢复：{name}").into(),
        Msg::SessionBusyForked { source_id, fork_id } =>
            format!(
                "最近会话（{source_id}）正在另一个窗口运行，已从其最后提交状态创建独立分支（{fork_id}）。"
            ).into(),

        // ── 待办面板 ──
        Msg::TodoSourceHint => "原始指导：/todo source".into(),
        Msg::TodoPanelTitle => "待办".into(),
        Msg::TodoPanelCompleted { n } => format!("{n} 已完成").into(),
        Msg::TodoPanelMore { n } => format!("+{n} 更多…").into(),

        // ── 审批面板 ──
        Msg::ApprovalAllowOnce => "允许一次".into(),
        Msg::ContextSummaryCount { count } => format!("已摘要 {count} 次").into(),
        Msg::ContextSummaryRecorded { count } => format!("上下文已摘要 · 第 {count} 次").into(),
        Msg::ApprovalSaveProject => "批准并保存精确项目规则".into(),
        Msg::ApprovalAlwaysAllow { tool } => format!("本会话总是允许 {tool}").into(),
        Msg::ApprovalAlwaysAllowFolder => "本会话总是允许写入此目录".into(),
        Msg::ApprovalAlwaysAllowCommand => "本会话总是允许此命令".into(),
        Msg::ApprovalEditCommand => "编辑命令".into(),
        Msg::ApprovalReviewCommand => "请核对修改后的命令，仅本次生效。".into(),
        Msg::ApprovalCommandReplaced => "用户已修改命令。原命令未执行，以下是修改后命令的处理结果。".into(),
        Msg::ApprovalAllowAllBash => "本会话允许所有 Bash（含破坏性）".into(),
        Msg::ApprovalDeny => "拒绝".into(),
        Msg::ApprovalHint => "↑↓ 选择 · Enter 确认 · Esc 取消".into(),
        Msg::ApprovalExpandHint => "Tab 展开/收起完整命令".into(),
        Msg::ApprovalHeader { tool, detail } => {
            if detail.is_empty() {
                format!("允许 {tool}？").into()
            } else {
                format!("允许 {tool}（{detail}）？").into()
            }
        }
        Msg::CredentialApprovalNote => "⚠ 可能把凭据或敏感内容发送给模型 Provider".into(),
        Msg::ToolDenied => "已拒绝".into(),
        Msg::ToolBlockedBySecurityPolicy =>
            "安全策略已阻止工具调用：凭据不能通过通用 shell 参数、临时文件或环境变量传递".into(),
        Msg::PolicyRecoveryHeader => "需要安全决策".into(),
        Msg::PolicyRecoveryQuestion => "凭据操作已被拦截，{brand} 下一步应如何处理？".into(),
        Msg::PolicyRecoveryComplete => "我已在外部完成".into(),
        Msg::PolicyRecoveryCompleteDesc => "确认外部操作已完成，不自动调用模型".into(),
        Msg::PolicyRecoverySkip => "跳过该步骤".into(),
        Msg::PolicyRecoverySkipDesc => "跳过认证步骤并结束本次恢复，不自动调用模型".into(),
        Msg::PolicyRecoveryInstructions => "查看安全执行指引".into(),
        Msg::PolicyRecoveryInstructionsDesc => "仅展示本地固定指引和占位符".into(),
        Msg::PolicyRecoveryEnd => "结束任务".into(),
        Msg::PolicyRecoveryEndDesc => "关闭本次介入，不调用模型".into(),
        Msg::PolicyRecoverySafeInstructions => "安全手动路径：\n  1. 打开一个由你控制的独立终端。\n  2. 使用服务官方登录流程或凭据感知的专用工具。\n  3. 在该终端完成认证操作；不要把密钥粘贴到 {brand}。\n  4. 返回这里并选择「我已在外部完成」。\n{brand} 不会重构或展示刚才被拒绝的命令。".into(),
        Msg::PolicyRecoveryCompletedLocally => "已确认认证步骤在外部完成。为避免重新生成敏感命令，本次恢复未调用模型；你可以继续提交不涉及凭据的任务。".into(),
        Msg::PolicyRecoverySkippedLocally => "已跳过需要访问凭据的步骤。为避免重新生成敏感命令，本次恢复未调用模型；你可以继续提交其他安全任务。".into(),
        Msg::PolicyRecoverySubmitError => "无法提交安全恢复选择，请重试。".into(),

        Msg::CmdSwitchedAutoMode => "  已切换到自动模式（所有工具自动批准）。\n".into(),
        Msg::CmdSwitchedAcceptEditsMode => "  已切换到自动接受编辑模式（文件编辑免审批；bash 仍会询问）。\n".into(),

        Msg::SessionTimeJustNow => "刚刚".into(),
        Msg::SessionTimeMinAgo { n } => format!("{n} 分钟前").into(),
        Msg::SessionTimeHourAgo { n } => format!("{n} 小时前").into(),
        Msg::SessionTimeDayAgo { n } => format!("{n} 天前").into(),
        Msg::SessionTimeMonthAgo { n } => format!("{n} 个月前").into(),
        Msg::SessionMsgCount { count } =>
            format!("{count} 条消息").into(),
        Msg::SessionNameEmpty =>
            "会话名不能为空".into(),
        Msg::SessionNameTooLong { max } =>
            format!("会话名过长（最多 {max} 个字符）").into(),
        Msg::SessionNameControlChars =>
            "会话名不能包含控制字符".into(),
        Msg::SessionListFailed { error } =>
            format!("列出会话失败：{error}").into(),
        Msg::SessionRenamed { old, new } =>
            format!("  已重命名：「{old}」 -> 「{new}」").into(),
        Msg::SessionSaveFailed { error } =>
            format!("保存会话失败：{error}。未持久化新名称。").into(),
        Msg::SessionNoneSelected =>
            "未选中会话".into(),
        Msg::SessionPickerHint =>
            "↑↓ 移动 · Enter 打开 · Ctrl+D×2 删除 · 输入内容搜索 · Esc 取消".into(),
        Msg::DirectoryReviewRequired => "当前目录未信任，这一步需要确认。要信任它，请在终端的 AtomCode 里输入 /trust allow。".into(),
        Msg::ProjectCodeWarning { hooks, skills, rules } => format!("项目自带的 {hooks} 个钩子、{skills} 个会运行命令的技能、{rules} 条免审批规则未授权，暂不生效。信任它就运行 `atomcode trust`，再新建会话。").into(),
        Msg::InstructionsUnreadable { path } => format!("{path} 不是 UTF-8 编码，没有生效。请另存为 UTF-8，再新建会话。").into(),
        Msg::SpecTooLargeForModel => "固定的消息太长，当前模型放不下。用 /spec 取消一部分，或换上下文更大的模型。".into(),
        Msg::RoleLeftOut { role, why } => format!("团队角色 `{role}` 没有生效，它的文件有错误：{why}").into(),
        Msg::RoleBuiltInUsed { why, role } => format!("{why}（改用内置的 `{role}`）").into(),
        Msg::RoleFileEmpty => "文件是空的".into(),
        Msg::RoleFileNoHeader { first } => format!("第一行必须是 `---`，这个文件的开头是 `{first}`").into(),
        Msg::RoleHeaderNotClosed => "开头的设置部分缺少结尾的 `---`".into(),
        Msg::RolePersonaMissing => "设置部分后面没有内容，请在那里写明这个角色做什么".into(),
        Msg::RolePermissionInvalid { value } => format!("permission 只能是 explore 或 worker，不能是 `{value}`").into(),
        Msg::RoleDifficultyInvalid { value } => format!("difficulty 只能是 simple 或 hard，不能是 `{value}`").into(),
        Msg::RoleEffortInvalid { levels, value } => format!("effort 只能是 {levels} 之一，不能是 `{value}`").into(),
        Msg::RoleListDuplicate { key } => format!("`{key}` 重复了（tools 和 allowed_tools 是同一项）").into(),
        Msg::RoleListNotInline { key } => format!("`{key}` 要写成一行的列表，例如 []").into(),
        Msg::RolePermissionMissing => "缺少 `permission`：填 explore（只查看，不改动）或 worker（可以修改自己范围内的文件）".into(),
        Msg::RoleDifficultyMissing => "缺少 `difficulty`：填 simple（用快速模型）或 hard（用能力更强的模型）".into(),
        Msg::RoleToolNotAllowed { permission, tool, allowed } => format!("{permission} 成员不能使用 `{tool}`，tools 只能缩小权限。可以填已授权的只读 MCP 查询，或：{allowed}（tell_parent、tell_sibling 会自动提供）").into(),
        Msg::TrustRuns => "运行命令".into(),
        Msg::TrustPreauthorizes => "预授权工具".into(),
        Msg::TrustAllows => "免审批规则".into(),
        Msg::TrustServer { name, runs } => format!("MCP 服务器 {name}：{runs}").into(),
        Msg::TrustServerEnv { names } => format!("环境变量：{names}").into(),
        Msg::TrustServerUnasked { tools } => format!("免审批工具：{tools}").into(),
        Msg::TrustServerUnaskedAll => "它的全部工具免审批".into(),
        Msg::TrustRemoved => "已撤销授权".into(),
        Msg::TrustNothing => "没有已授权的内容".into(),
        Msg::TrustNone => "当前目录没有需要授权的项目钩子、技能、放行规则或 MCP 服务器。".into(),
        Msg::TrustFiles => "项目命令与权限".into(),
        Msg::TrustAuthorized => "已授权".into(),
        Msg::TrustNotAuthorized => "未授权".into(),
        Msg::TrustAll => "以上内容均已授权。".into(),
        Msg::TrustExplain => "授权后，以上命令和 MCP 服务器会以你的身份运行，不再确认，放行规则也会生效。授权只对上面列出的内容有效，不检查它们调用的脚本是否有变化。".into(),
        Msg::TrustNeedsTerminal => "尚未授权。请在终端中运行，或传入 --yes。".into(),
        Msg::TrustConfirm => "是否授权？[y/N]".into(),
        Msg::TrustCancelled => "未授权".into(),
        Msg::TrustGranted => "已授权，新建会话后生效。".into(),
        Msg::AnsiTerminalRequired =>
            "当前终端不支持 TUI 所需的 ANSI 功能。请使用 Windows Terminal 等支持 ANSI 的终端，或通过 -p 使用无界面模式。".into(),
        Msg::ClassicScreenRetired => "经典界面已取消，现在使用新界面。".into(),
        Msg::PasswordPromptHint =>
            "🔒 命令在请求密码 · 输入不显示、不留存 · Enter 提交 · Esc 取消".into(),
        Msg::SessionPickerTitle { n, total, project } =>
            format!("恢复会话（{n}/{total} · {project}）").into(),
        Msg::SessionPickerTitleBare =>
            "恢复会话".into(),
        Msg::SessionPickerEmptyProject =>
            "（此项目暂无会话）".into(),
        Msg::SessionPickerEmptyFilter =>
            "（无匹配会话）".into(),
        Msg::SessionPickerEmptyFilterQuery { query } =>
            format!("（无匹配「{query}」 — Backspace 清除）").into(),
        Msg::SessionDeleted { name } =>
            format!("「{name}」已删除").into(),
        Msg::SessionDeleteConfirm { name } =>
            format!("再按 Ctrl+D 确认删除「{name}」").into(),
        Msg::SessionDeleteFailed { error } =>
            format!("删除会话失败：{error}").into(),
        Msg::HarnessJournalTooLarge { max_bytes, max_mib } =>
            format!("会话 JSONL 超出 {max_bytes} 字节上限（{max_mib} MiB）").into(),
        Msg::HarnessJournalExpectedFile =>
            "需要常规文件".into(),
        Msg::HarnessJournalExpectedDirectory =>
            "需要目录".into(),
        Msg::HarnessJournalChangedBeforeAppend =>
            "会话 JSONL 在追加前已发生变化".into(),
        Msg::HarnessJournalRollbackFailed { error, rollback } =>
            format!("{error}。回滚追加写入失败：{rollback}").into(),
        Msg::HarnessJournalInUse =>
            "会话正在使用中".into(),
        Msg::HarnessJournalNativeConflict =>
            "此会话 ID 也归属于原生会话存储".into(),
        Msg::HarnessJournalUnknownOwner =>
            "无法确认日志归属于 harness 会话".into(),
        Msg::HarnessJournalLegacyConflict =>
            "存储根目录下存在同一会话 ID 的旧版日志".into(),
        Msg::SessionStoreDeleteUnsupported =>
            "此会话存储不支持删除".into(),
        Msg::HarnessJournalWriteStopped { error } =>
            format!("{error}。此会话后续事件将停止保存").into(),
        Msg::HarnessJournalWriterStartFailed { error } =>
            format!("启动会话日志写入线程失败：{error}").into(),
        Msg::HarnessJournalWriterTerminated =>
            "会话日志写入线程意外退出".into(),
        Msg::HarnessJournalNewerFormat { version, supported } =>
            format!("会话格式版本为 {version}，当前构建最高支持版本 {supported}").into(),
        Msg::HarnessJournalInvalidHeader { error } =>
            format!("会话日志头部无效：{error}").into(),
        Msg::SessionRenameEditing { buffer } =>
            format!("> {buffer}_  [Enter：确认，Esc：取消]").into(),

        // ── 目录选择器 ──
        Msg::DirPickerTitle { n, total } =>
            format!("切换工作目录（{n}/{total}）").into(),
        Msg::DirPickerHint =>
            "↑↓ 移动 · Tab 补全 · Enter 进入 · 输入内容搜索/路径 · Esc 取消".into(),
        Msg::DirPickerEmptyPath { query } =>
            format!("没有匹配的历史目录「{query}」· Enter 按路径进入").into(),
        Msg::DirCurrent => "当前".into(),
        Msg::DirNotExists { path } =>
            format!("目录已不存在：{path}").into(),
        Msg::DirChanged { path } =>
            format!("  已切换到：{path}\n").into(),
        Msg::DirNotADirectory { path } =>
            format!("不是目录：{path}").into(),

        // ── 语言 ──
        Msg::LanguageSwitched { label, locale } =>
            format!("  ✓ 已切换语言为 {label}（{locale}）。\n").into(),

        // ── 空闲/引导提示 ──
        Msg::IdleHintPrefix =>
            "输入内容，或按 ".into(),
        Msg::IdleHintSlash => "/".into(),
        Msg::IdleHintSuffix =>
            " 浏览命令".into(),
        Msg::IdleHintFull =>
            "输入内容，或按 / 浏览命令".into(),
        Msg::IdleHintProvider => "/provider".into(),
        Msg::IdleHintProviderSuffix =>
            "添加自定义模型".into(),
        Msg::IdleHintProviderFull =>
            "使用 /provider 添加自定义模型".into(),
        Msg::IdleHintCodingplan => "/login".into(),
        Msg::IdleHintCodingplanSuffix =>
            "领取免费 Token 额度".into(),
        Msg::IdleHintCodingplanFull =>
            "使用 /login 领取免费 Token 额度".into(),
        Msg::IdleHintWebui => "/webui".into(),
        Msg::IdleHintWebuiSuffix =>
            "在浏览器中同步会话".into(),
        Msg::IdleHintWebuiFull =>
            "使用 /webui 在浏览器中同步会话".into(),

        // ── 欢迎屏幕提示 ──
        Msg::TuiKeysHintNoMouse => "按键提示：思考过程 ctrl-o · 工具输出 ctrl-t · 滚轮或 Fn+↑/↓ 翻页 · ↑↓ 历史 · /raw 跨屏选 · 全部按键见 /keys".into(),
        Msg::TuiKeysHint => "按键提示：思考过程 ctrl-o · 工具输出 ctrl-t · ctrl-g 交还/收回鼠标 · 全部按键见 /keys".into(),
        Msg::WelcomeTipsHeading => "上手提示".into(),
        Msg::WelcomeTipLogin => "领取免费额度".into(),
        Msg::WelcomeTipProvider => "添加自定义模型".into(),
        Msg::WelcomeTipModel => "设置默认模型".into(),
        Msg::WelcomeTipResume => "恢复上次会话".into(),
        Msg::WelcomeTipSetup => "一键推荐配置".into(),
        Msg::WelcomeTipSkills => "浏览可用技能".into(),
        Msg::WelcomeTipPlugin => "安装技能/命令插件".into(),
        Msg::WelcomeTipWebui => "在浏览器打开同步会话".into(),
        Msg::WelcomeTipMcp => "接入 MCP 工具".into(),
        Msg::WelcomeTipPlan => "只读规划模式".into(),
        Msg::WelcomeTipSession => "管理与切换会话".into(),
        Msg::WelcomeTipLoop => "循环执行提示词".into(),
        Msg::WelcomeTipGoal => "为本次会话设定目标".into(),
        Msg::WelcomeTipInit => "扫描代码库生成 AGENTS.md".into(),
        Msg::WelcomeTipLanguage => "切换界面语言".into(),
        Msg::WelcomeTipUsage => "查看用量与额度".into(),
        Msg::ErrorDataDirElsewhere { how } => format!("或者把数据目录换到你能写的地方：{how}").into(),
        Msg::WelcomeTipCompact => "压缩对话，腾出上下文".into(),
        Msg::WelcomeTipEffort => "调整模型思考强度".into(),
        Msg::WelcomeTipAuto => "自动批准常规工具调用".into(),
        Msg::WelcomeTipOpenrouter => "接入 OpenRouter 免费模型".into(),
        Msg::WelcomeTipReview => "审查当前代码改动".into(),
        Msg::WelcomeTipBg => "把会话放到后台跑".into(),
        Msg::WelcomeTipContext => "查看上下文用量明细".into(),
        Msg::WelcomeTipMemory => "查看已保存的记忆".into(),
        Msg::WelcomeTipRemember => "让它记住一件事".into(),
        Msg::WelcomeTipRename => "给当前会话改名".into(),
        Msg::WelcomeTipHelp => "查看所有命令".into(),

        // ── 斜杠命令 ──
        Msg::CmdSwitchedPlanMode =>
            "  已切换到 Plan 模式（只读探索）。\n".into(),
        Msg::CmdSwitchedBuildMode =>
            "  已切换到 Build 模式（完整执行）。\n".into(),
        Msg::CmdNewSession =>
            "  新会话已开始。\n".into(),
        Msg::CmdSessionTransitionPending =>
            "  Runtime 正在重配置；就绪前会保留当前输入。\n".into(),
        Msg::CmdSessionTransitionFailed { error } =>
            format!("会话切换失败，原会话仍可用：{error}").into(),
        Msg::CmdCapabilityReloadFailed { error } =>
            format!("Runtime 能力重载失败，原 Runtime 仍可用：{error}").into(),
        Msg::CmdNoProviders =>
            "  未配置任何 Provider。\n".into(),
        Msg::CmdSessionListLoading =>
            "  正在加载会话列表…\n".into(),
        Msg::CmdNoSessions =>
            "  未找到历史会话。请先开始一段对话。\n".into(),
        Msg::CmdUnknownCommand { name } =>
            format!("未知命令：/{name}").into(),
        Msg::CmdCustomArgRequired { name } =>
            format!("/{name} 需要提供参数。用法：/{name} <你的输入>").into(),
        Msg::CmdLoginFailed { error } =>
            format!("登录失败：{error}").into(),
        Msg::CmdLogoutDone =>
            "  已退出 AtomGit 登录。权限已刷新。\n".into(),
        Msg::CmdLogoutFailed { error } =>
            format!("退出登录失败：{error}").into(),
        Msg::CmdWhoamiNotSignedIn =>
            "  尚未登录。使用 /login 进行认证。\n".into(),
        Msg::CmdReloadDone { provider, model } =>
            format!("  配置已重载。当前：{provider} · {model}\n").into(),
        Msg::CmdReloadFailed { error } =>
            format!("重载失败：{error}（保留先前配置）").into(),
        Msg::CmdUndoNotSupported =>
            "  撤销功能暂不支持。\n".into(),
        Msg::CmdUndoDone { target, last } =>
            format!("  ↩ 已退回到第 {target} 轮之前（删除第 {target}~{last} 轮）。你的提示词已填回输入框。\n").into(),
        Msg::CmdUndoDiskWarning =>
            "  ⚠ 仅回滚了对话记忆，磁盘文件未恢复。如需还原代码，请手动处理或用 /diff 查看。\n".into(),
        Msg::CmdUndoNoTurns =>
            "  没有可撤销的轮次。\n".into(),
        Msg::CmdUndoOutOfRange { requested, available } =>
            format!("  无效的轮次 {requested}（当前共 {available} 轮）。\n").into(),
        Msg::CmdUndoBusy =>
            "  当前回合进行中，无法撤销——请先按 Esc 取消。\n".into(),
        Msg::CmdRewindBusy =>
            "  当前回合进行中，无法回退——请先按 Esc 取消。\n".into(),
        Msg::CmdRewindUnavailable => "暂时无法打开回退".into(),
        Msg::CmdUndoBadArg =>
            "  用法：/undo 或 /undo N（N 为轮次号）。\n".into(),
        Msg::CmdNoChanges =>
            "  （无变更）\n".into(),
        Msg::CmdDiffTruncated =>
            "  … diff 输出已截断\n".into(),
        Msg::CmdCheckingUpdate =>
            "  正在检查更新...\n".into(),
        Msg::CmdNoActiveProvider =>
            "未配置活跃的 Provider。使用 /provider 添加一个。".into(),
        Msg::CmdProviderUnavailable =>
            "Provider 当前不可用。请使用 /login 登录，或用 /provider 配置。".into(),
        Msg::CmdProviderUnsupportedBuild =>
            "当前构建不支持 AtomGit 官方网关。请安装官方版本，或使用 /provider 切换其他 Provider。".into(),
        Msg::CmdProviderReloading =>
            "正在切换 Provider/模型，请等待切换完成后再发送。".into(),
        Msg::SubmitHeldUntilProviderReady =>
            "  ↳ provider 尚未就绪，消息已排队，就绪后将自动发送\n".into(),
        Msg::SubmitHeldUntilLogin =>
            "  ↳ 尚未登录，消息已排队，执行 /login 登录后将自动发送\n".into(),

        // ── 审批提示 ──
        Msg::ApprovalPromptAlt { tool, detail } =>
            format!("允许 {}（{}）？[Y]是=回车 / [N]否 / [A]总是", tool, detail).into(),
        Msg::ApprovalWaitingLabel =>
            "▶ 等待审批：".into(),
        Msg::ApprovalAllow => " 允许  ".into(),
        Msg::ApprovalAlways => " 总是  ".into(),

        // ── 取消 / 错误前缀 ──
        Msg::Cancelled => "（已取消）".into(),
        Msg::ErrorPrefix { msg } =>
            format!("[错误：{msg}]").into(),

        // ── 升级 ──
        Msg::InterruptedTasks { count } =>
            format!("上次退出时有 {count} 个任务没做完，用 /resume 接着做。").into(),
        Msg::UpgradeSuccess { from, to } =>
            format!("  ✓ 已升级 {} → {}\n", from, to).into(),
        Msg::UpgradeManifestFetched { version } =>
            format!("  最新版本：{}\n", version).into(),
        Msg::UpgradeDownloading { pct, bytes, total } =>
            format!("  下载中 {}% ({} / {} bytes)\n", pct, bytes, total).into(),
        Msg::UpgradeVerifying =>
            "  正在校验 SHA256\n".into(),
        Msg::UpgradeReplacing =>
            "  正在替换二进制文件\n".into(),
        Msg::UpgradeDone { version, backup } =>
            format!("\n✓ 已升级到 {}（旧版本保留为 {}）\n  正在重启新版本...\n", version, backup).into(),
        Msg::UpgradeAlreadyLatest { current, latest } =>
            format!(
                "  ✓ 已是最新版本，无需更新（当前 {}，远端最新 {}）。如需重装请加 --force。\n",
                current, latest
            ).into(),
        Msg::UpgradeFailed { error } =>
            format!("升级失败：{}", error).into(),
        Msg::UpgradeManifestConnectionFailed =>
            "暂时无法连接更新服务器，升级尚未开始。请检查网络或代理设置后重试。".into(),
        Msg::UpgradeRolledBack { exe, backup } =>
            format!("\n✓ 已回滚。当前二进制：{}；另一版本保存在 {}\n  正在重启回滚版本...\n", exe, backup).into(),
        Msg::RollbackUpdatesPaused =>
            "自动更新已关闭，下次启动不会再升级回去。想回到新版本时运行 `atomcode upgrade`（或界面里的 /upgrade），自动更新会随之重新打开。".into(),
        Msg::RollbackUpdatesNotPaused { error } =>
            format!("回退已完成，但没能关闭自动更新（{error}），下次启动可能又升级回去。请把配置文件里的 auto_update 设为 false。").into(),
        Msg::RollbackSessionsNote =>
            "新版本写过的会话在这个版本里可能打不开（列表里会标「需要更新的版本」），升级回去后即可打开。".into(),
        Msg::UpgradeUpdatesResumed =>
            "回退时关掉的自动更新已重新打开。".into(),
        Msg::UpgradeUpdatesNotResumed { error } =>
            format!("升级已完成，但没能重新打开自动更新（{error}）。需要的话请把配置文件里的 auto_update 设为 true。").into(),
        Msg::UpgradeOptLatest => "升级到最新版本".into(),
        Msg::UpgradeOptForce => "重新安装最新版本".into(),
        Msg::UpgradeOptRollback => "回退到上一版本".into(),

        // ── /config ──
        Msg::ConfigProviderLabel { provider, path } =>
            format!("  Provider：{}\n  配置文件：{}\n\n", provider, path).into(),

        // ── /cost ──
        Msg::CostTokenReport { prompt, completion, cached, cache_rate, total } =>
            format!(
                "  提示 Token：       {}\n  补全 Token：       {}\n  缓存 Token：       {}（{}% 命中率）\n  Token 总计：       {}\n",
                prompt, completion, cached, cache_rate, total
            ).into(),
        Msg::CostUnattributed { tokens } =>
            format!("历史未归属用量\n  Token 总计：       {}", tokens).into(),

        // ── /think ──
        Msg::ThinkStatus { status, budget, provider } =>
            format!(
                "  深度思考：{}\n  预算：{} Token\n  Provider：{}\n\n  用法：/think on | off | budget <N>\n",
                status, budget, provider
            ).into(),
        Msg::ThinkEnabled { budget } =>
            format!("  深度思考已启用（预算：{} Token）。\n", budget).into(),
        Msg::ThinkDisabled =>
            "  深度思考已禁用。\n".into(),
        Msg::ThinkBudgetSet { n } =>
            format!("  思考预算已设为 {} Token。\n", n).into(),
        Msg::ThinkBudgetTooSmall { n } =>
            format!("预算必须 >= 1024（当前 {}）", n).into(),
        Msg::ThinkBudgetUsage =>
            "用法：/think budget <数字>".into(),
        Msg::ThinkUsage =>
            "  用法：/think [on | off | budget <N>]\n".into(),

        // ── /remember, /forget ──
        Msg::RememberUsage =>
            "用法：/remember <要记住的内容>（--global 为全局范围）".into(),
        Msg::ForgetUsage =>
            "用法：/forget <关键词>".into(),

        // ── /background ──
        Msg::BackgroundUsage =>
            "  用法：/background <任务描述>\n".into(),

        // ── /init ──
        Msg::InitKickoff =>
            "  正在分析项目并生成 AGENTS.md…\n".into(),

        // ── /cd ──
        Msg::CdWorkingDir { cwd } =>
            format!("  工作目录：{}\n  无最近项目。使用 `/cd <路径>` 切换。\n", cwd).into(),

        // ── /diff ──
        Msg::DiffFailed { error } =>
            format!("git diff 失败：{}", error).into(),

        // ── /upgrade ──
        Msg::InstalledBinaryChangedHint => "当前窗口仍运行旧版本，重启后生效".into(),
        Msg::InstalledBinaryChanged => "当前窗口仍运行旧版本，重启后生效。请正常退出，并按退出时的会话恢复提示重新启动。".into(),
        Msg::UpgradeRestartPending =>
            "新版本已经装好了，不用再升级一次：退出（/quit）后重新打开 atomcode 就会用上。".into(),
        Msg::UpgradeUnknownArg { arg } =>
            format!("未知的 /upgrade 参数：{}\n  用法：/upgrade [rollback|--force]", arg).into(),

        // ── /skills ──
        Msg::SkillsNone =>
            "  没有可调用的技能。\n".into(),
        Msg::SkillsAvailable =>
            "  可用技能：\n".into(),
        Msg::SkillUnknown { name } =>
            format!("未知技能：{}（输入 /skills 查看列表）", name).into(),
        Msg::SkillsLoaded { names } =>
            format!("  已加载 skills：{}\n", names).into(),

        // ── /mcp ──
        Msg::McpReloading { count } =>
            format!("  正在重载 MCP 服务器...（{} 个已配置）\n", count).into(),
        Msg::McpConnecting =>
            "  正在连接：\n".into(),
        Msg::McpConnectingServer { name } =>
            format!("    - {}  连接中...\n", name).into(),
        Msg::McpNoServersConfigured =>
            "  未配置 MCP 服务器。\n".into(),
        Msg::McpClearedReconnecting =>
            "  MCP 已重载：旧工具已撤下，服务器正在后台连接；/mcp 查看各服务器状态。\n".into(),
        Msg::McpClearedNoServers =>
            "  MCP 已重载：旧工具已撤下，当前没有已配置的服务器。\n".into(),
        Msg::McpUnknownSubcommand { what } =>
            format!("  `/mcp {what}` 不认识；/mcp help 看全部用法。\n").into(),
        Msg::McpToolsOf { server } => format!("  {server} 的工具：\n").into(),
        Msg::McpServerNoTools { server, status } =>
            format!("  {server} 没有挂上任何工具（状态：{status}）\n").into(),
        Msg::McpStatusConnecting => "连接中".into(),
        Msg::McpStatusConnected => "已连接".into(),
        Msg::McpStatusBlockedUntrusted => "尚未信任，未启动".into(),
        Msg::McpStatusFailed { error } => format!("失败：{error}").into(),
        Msg::McpStatusDisconnected => "已断开".into(),
        Msg::McpToolsUsage =>
            "  用法：/mcp tools <服务器名>\n  示例：/mcp tools filesystem\n".into(),
        Msg::McpServersHeader =>
            "  MCP 服务器：\n".into(),
        Msg::McpUnknownServer { name, available } =>
            format!("  未找到名为「{name}」的 MCP 服务器 —— 可用：{available}\n").into(),
        Msg::McpHelp =>
            "  /mcp 用法：\n    \
             /mcp                    列出已配置的 MCP 服务器及状态\n    \
             /mcp tools <服务器名>    列出某个服务器的工具\n    \
             /mcp reload             重新加载 MCP 配置\n    \
             /mcp trust              信任本项目的 MCP 服务器\n    \
             /mcp untrust            取消信任本项目的 MCP 服务器\n    \
             /mcp login <服务器名>    对远程服务器进行 OAuth 登录\n    \
             /mcp logout <服务器名>   注销 OAuth 登录\n    \
             /mcp help               显示本帮助\n".into(),
        Msg::McpBlockedTrustHint { count } =>
            format!(
                "  有 {count} 个项目 MCP 服务器尚未信任，未启动。\n  运行 /mcp trust 信任并启动。\n"
            ).into(),
        Msg::McpReloadFailed { error } =>
            format!("MCP 重载失败：无法加载 .mcp.json / $ATOMCODE_HOME/mcp.json：{:#}", error).into(),
        // /mcp login / logout
        Msg::McpOAuthLoginUsage =>
            "  用法：/mcp login <服务名>\n  示例：/mcp login github\n".into(),
        Msg::McpOAuthLogoutUsage =>
            "  用法：/mcp logout <服务名>\n  示例：/mcp logout github\n".into(),
        Msg::McpOAuthLoadConfigFailed { error } =>
            format!("  MCP OAuth 登录失败：无法加载配置：{error}\n").into(),
        Msg::McpOAuthStarting { server } =>
            format!("  正在浏览器中启动「{server}」的 MCP OAuth 流程...\n").into(),
        Msg::McpOAuthSaved { provider, server } =>
            format!("  已保存 MCP 服务器「{server}」的 {provider} OAuth Token。正在重载 MCP 能力。\n").into(),
        Msg::McpOAuthFailed { error } =>
            format!("  MCP OAuth 失败：{error}\n").into(),
        Msg::McpOAuthTokenRemoved { server } =>
            format!("  已移除 MCP 服务器「{server}」保存的 OAuth Token。\n").into(),
        Msg::McpOAuthNoToken { server } =>
            format!("  未找到 MCP 服务器「{server}」保存的 OAuth Token。\n").into(),
        Msg::McpOAuthLogoutFailed { error } =>
            format!("  MCP OAuth 登出失败：{error}\n").into(),
        Msg::McpProjectTrusted =>
            "  已信任本项目 — 正在重连 MCP。\n".into(),
        Msg::McpProjectUntrusted =>
            "  已撤销本项目信任。\n".into(),
        Msg::McpProjectNotTrusted =>
            "  本项目未被信任。\n".into(),
        Msg::LspServerStarted { name, ext } =>
            format!("✓ LSP 服务「{name}」已为 .{ext} 启动").into(),
        Msg::LspServerFailed { name, ext, error } =>
            format!("× LSP 服务「{name}」（.{ext}）失败：{error}").into(),

        // ── /worktree ──
        Msg::WorktreeUsage =>
            "  用法：\n    /worktree create <分支> [基准]   创建工作树并切换\n    /worktree list                    列出所有工作树\n    /worktree done                    切回原始目录\n    /worktree cleanup <分支>          清理工作树\n".into(),
        Msg::WorktreeCreateUsage =>
            "  用法：/worktree create <分支> [基准]\n  示例：/worktree create fix-bug main\n".into(),
        Msg::WorktreeCreated { branch, base, path } =>
            format!("  ✓ 工作树已创建\n    分支：{}（基于 {}）\n    路径：{}\n    工作目录已切换\n", branch, base, path).into(),
        Msg::WorktreeCreateFailed { error } =>
            format!("工作树创建失败：{}", error).into(),
        Msg::WorktreeNoActive =>
            "  没有活跃的工作树。\n".into(),
        Msg::WorktreeListFailed { error } =>
            format!("工作树列表失败：{}", error).into(),
        Msg::WorktreeActiveHeader =>
            "  活跃工作树：\n".into(),
        Msg::WorktreeHasChanges => "（有变更）".into(),
        Msg::WorktreeClean => "（无变更）".into(),
        Msg::WorktreeCurrent => " ← 当前".into(),
        Msg::WorktreeDoneBack { path } =>
            format!("  ✓ 工作目录已切回：{}\n", path).into(),
        Msg::WorktreeDoneMergeHint { branch } =>
            format!("  提示：使用 'git merge {}' 或创建 PR 合入主分支\n", branch).into(),
        Msg::WorktreeNoSession =>
            "  没有活跃的工作树会话。先使用 /worktree create 创建一个。\n".into(),
        Msg::WorktreeCleanupUsage =>
            "  用法：/worktree cleanup <分支> [--force]\n".into(),
        Msg::WorktreeCleaned { branch } =>
            format!("  ✓ 工作树「{}」已清理\n", branch).into(),
        Msg::WorktreeCleanedSwitched { path } =>
            format!("  工作目录已切回：{}\n", path).into(),
        Msg::WorktreeCleanupUncommitted { branch } =>
            format!("  ⚠ 工作树「{}」有未提交的变更。\n  使用 /worktree cleanup {} --force 强制清理\n", branch, branch).into(),
        Msg::WorktreeCleanupFailed { error } =>
            format!("工作树清理失败：{}", error).into(),

        // ── /help commands（自定义命令） ──
        Msg::HelpCustomCommandsHeader =>
            "  自定义命令：\n".into(),
        Msg::HelpCustomNone =>
            "    （无）\n\n".into(),
        Msg::HelpCustomCreateHint =>
            "  创建方式：{user_dir}/commands/<名称>.md 或 {project_dir}/commands/<名称>.md\n".into(),
        Msg::HelpSourceGlobal => "全局".into(),
        Msg::HelpSourceProject => "项目".into(),

        // ── /setup ──
        Msg::SetupHeader { installed, skipped, failed, duration_ms } =>
            format!("\n✅ Setup 完成 — {} 装好，{} 跳过，{} 失败  · 耗时 {}ms\n\n", installed, skipped, failed, duration_ms).into(),
        Msg::SetupInstalledLabel =>
            "已安装：\n".into(),
        Msg::SetupSkippedLabel =>
            "\n跳过：\n".into(),
        Msg::SetupFailedLabel =>
            "\n失败：\n".into(),
        Msg::SetupInstalledRow { kind, slug, path } =>
            format!("  ✓ {}:{} → {}\n", kind, slug, path).into(),
        Msg::SetupSkippedRow { kind, slug, reason } =>
            format!("  - {}:{} ({:?})\n", kind, slug, reason).into(),
        Msg::SetupFailedRow { kind, slug, error } =>
            format!("  × {}:{} — {}\n", kind, slug, error).into(),
        Msg::CmdSetupTip =>
            // No leading emoji — U+1F4A1 has ambiguous terminal display
            // width and desynced the line's cell layout on some terminals.
            // CJK chars below have stable width-2 so they're fine.
            "提示：运行 \x1b[1;96m/setup\x1b[0m 可自动为该项目配置 hooks、skills 和 MCP。".into(),
        Msg::CmdSetupRunning =>
            "正在运行 atomcode setup...".into(),
        Msg::CmdSetupSkillsReloaded { count } =>
            format!("  🔄 Skills 已重载 — {} 个可用", count).into(),
        Msg::CmdSetupError { error } =>
            format!("setup 错误：{error}").into(),
        Msg::CmdSetupRunningSkill =>
            "  🚀 正在运行 setup skill — 分析项目并生成推荐...".into(),
        Msg::CmdSetupSkillMissing =>
            "setup skill 未找到 — 请重新运行 /setup 以重新安装".into(),

        // ── /plugin ──
        Msg::PluginUsage =>
            "用法：/plugin [marketplace add|remove|update|list | install <p>@<m> | uninstall <p>@<m> | reload | list]".into(),
        Msg::PluginMarketplaceUsage =>
            "用法：/plugin marketplace [add|remove|update|list] <参数>".into(),
        Msg::PluginInstallUsage =>
            "用法：/plugin install <插件名> 或 <插件>@<市场>".into(),
        Msg::PluginInstallNotFound { plugin } =>
            format!("未在任何市场中找到插件 `{plugin}`。使用 /plugin marketplace list 查看已注册的市场。").into(),
        Msg::PluginInstallAmbiguous { plugin } =>
            format!("插件 `{plugin}` 存在于多个市场中，请指定：").into(),
        Msg::PluginUninstallUsage =>
            "用法：/plugin uninstall <插件名> 或 <插件>@<市场>".into(),
        Msg::PluginUninstallNotFound { plugin } =>
            format!("插件 `{plugin}` 未安装。使用 /plugin list 查看已安装插件。").into(),
        Msg::PluginUninstallAmbiguous { plugin } =>
            format!("插件 `{plugin}` 从多个市场安装，请指定卸载哪一个：\n").into(),
        Msg::PluginNoMarketplaces =>
            "未注册任何市场".into(),
        Msg::PluginMarketplacesHeader =>
            "已注册的市场：".into(),
        Msg::PluginNoInstalled =>
            "未安装任何插件".into(),
        Msg::PluginInstalledHeader =>
            "已安装的插件：".into(),
        Msg::PluginMarketplaceCloning { url } =>
            format!("正在从 {url} 克隆 marketplace…").into(),
        Msg::PluginMarketplaceRemoved { name } =>
            format!("已移除 marketplace `{name}`").into(),
        Msg::PluginMarketplaceRemoveFailed { error } =>
            format!("移除 marketplace 失败：{error}").into(),
        Msg::PluginMarketplaceUpdating { name } =>
            format!("正在更新 marketplace `{name}`…").into(),
        Msg::PluginMarketplaceListFailed { error } =>
            format!("列出 marketplace 失败：{error}").into(),
        Msg::PluginAutoUpdateSkipped { detail } =>
            format!("插件市场同步已跳过（不影响对话）：{detail}").into(),
        Msg::OfflineModeActive =>
            "离线模式：已停用联网工具、遥测与自动更新。".into(),
        Msg::PluginHooksUntrusted { count, names: _ } => format!("{count} 个插件的钩子未授权，暂不运行。用 /plugin 查看并授权。").into(),
        Msg::PluginHooksIncompatible { count } => format!("{count} 个插件的钩子与当前版本不兼容，暂不运行。用 `atomcode hooks list` 查看原因。").into(),
        Msg::PluginInstalling { plugin, marketplace } =>
            format!("正在安装 `{plugin}@{marketplace}`…").into(),
        Msg::PluginInstallingByName { plugin } =>
            format!("正在安装 `{plugin}`…").into(),
        Msg::PluginAlreadyInstalled { id } =>
            format!("  插件 `{id}` 已安装。\n  PS：如需重新安装，请先执行 `/plugin uninstall {id}`，然后再执行 `/plugin install {id}`\n").into(),
        Msg::PluginMgrBrowse => "浏览并安装".into(),
        Msg::PluginMgrAdd => "添加市场…".into(),
        Msg::PluginMgrRemove => "移除市场…".into(),
        Msg::PluginMgrInstalled { count } => format!("已安装 ({count})").into(),
        Msg::PluginMgrInstalledMark => "✓ 已安装".into(),
        Msg::PluginMgrInstalledStatus => "已安装".into(),
        Msg::PluginMgrInstallableStatus => "可以安装".into(),
        Msg::PluginMgrInstallingStatus => "安装中".into(),
        Msg::PluginMgrUpdatingStatus => "更新中".into(),
        Msg::PluginMgrHintNav => "↑/↓ 选择 · Enter 进入 · esc 返回".into(),
        Msg::PluginMgrHintToggle => "Enter 安装/卸载 · esc 返回".into(),
        Msg::PluginMgrHintRemove => "Enter 移除 · esc 返回".into(),
        Msg::PluginMgrHintUninstall => "Enter 卸载 · esc 返回".into(),
        Msg::PluginMgrHintUrl => "Enter 确认添加 · esc 取消".into(),
Msg::PluginMgrHintPending => "安装中，请稍候… · esc 返回".into(),
Msg::PluginMgrHintUpdating => "更新中，请稍候… · esc 返回".into(),
Msg::PluginMgrInstallingLabel => "安装中…".into(),
        Msg::PluginMgrEmptyMarketplaces => "暂无市场，请选「添加市场…」 · esc 返回".into(),
        Msg::PluginMgrEmptyPlugins => "该市场暂无插件 · esc 返回".into(),
        Msg::PluginMgrEmptyInstalled => "暂无已安装插件 · esc 返回".into(),
        Msg::PluginMgrCloning => "正在克隆市场…".into(),
        Msg::PluginMgrInstalling { plugin } => format!("正在安装 {plugin}…").into(),
        Msg::PluginMgrUpdating { plugin } => format!("正在更新 {plugin}…").into(),
 Msg::PluginMgrEscToCancel => "Esc 取消".into(),
        Msg::PluginMgrRemoveMarketplaceTitle => "  ◆ 移除市场".into(),
        Msg::PluginMgrRemoveMarketplacePrompt { name } => format!("  \x1b[33m您确定要移除插件市场「{name}」吗？\x1b[39m").into(),
        Msg::PluginMgrRemoveMarketplaceYes => "是，移除".into(),
        Msg::PluginMgrRemoveMarketplaceNo => "否，保留".into(),
        Msg::PluginMgrRemoveMarketplaceHint => "↑/↓ 选择 · Enter 确认 · Esc 取消".into(),
 Msg::PluginScopeUser => "为你安装（用户级）".into(),
Msg::PluginScopeUserDesc => "{user_dir}/plugins — 所有项目可见".into(),
Msg::PluginScopeProject => "为所有协作者安装（项目级）".into(),
Msg::PluginScopeProjectDesc => "{project_dir}/plugins — 通过 git 共享".into(),
Msg::PluginScopeLocal => "仅在本仓库为你安装（本地级）".into(),
Msg::PluginScopeLocalDesc => "{project_dir}/plugins/local — 不提交到 git".into(),
Msg::PluginScopeHint => "↑↓ 选择范围 · Enter 确认 · Esc 返回".into(),
Msg::PluginScopeUserShort => "用户级".into(),
Msg::PluginScopeProjectShort => "项目级".into(),
Msg::PluginScopeLocalShort => "本地级".into(),
Msg::PluginActionUninstall => "卸载".into(),
Msg::PluginActionUninstallDesc => "卸载该插件所有的组件与配置".into(),
Msg::PluginActionUpdate => "更新".into(),
Msg::PluginActionUpdateDesc => "重新拉取并安装最新版本".into(),
Msg::PluginActionDisable => "禁用".into(),
Msg::PluginActionDisableDesc => "临时禁用该插件".into(),
Msg::PluginActionBack => "返回到上一级".into(),
Msg::PluginActionBackDesc => "返回已安装插件列表".into(),
        Msg::PluginUninstalled { plugin, marketplace } =>
            format!("已卸载 `{plugin}@{marketplace}`").into(),
        Msg::PluginUninstallFailed { error } =>
            format!("卸载失败：{error}").into(),
        Msg::PluginListFailed { error } =>
            format!("列出插件失败：{error}").into(),
        Msg::PluginReloadDone { skills, warnings } =>
            format!("插件已重新加载：{skills} 个 skill，{warnings} 个警告").into(),
        Msg::PluginGitNotFound =>
            "💡 当前环境未安装 git 或 git 不在 PATH 中，插件市场自动安装和自动更新已禁用。请安装 git（macOS 可执行 `xcode-select --install`，Ubuntu 可执行 `sudo apt install git`）后重启 {brand}。".into(),
        Msg::PluginMarketplaceAdded { name, commit, count, plugins } =>
            format!(
                "✓ 已添加 marketplace `{name}`（commit {commit}，共 {count} 个插件）\n  \
                 插件：{plugins} —— 运行 /plugin install <插件名>@{name} 安装后才能使用其命令"
            ).into(),
        Msg::PluginMarketplaceUpdated { name, commit } =>
            format!("✓ marketplace `{name}` 已更新至 {commit}").into(),
        Msg::PluginInstallDone { plugin, marketplace: _, loaded, skipped, show_details_hint } => {
            format!("  ⎿  ✓ 已安装 {plugin} —— {}", plugin_reload_summary(loaded, skipped, show_details_hint)).into()
        }
        Msg::PluginUpdateDone { plugin, marketplace: _, loaded, skipped, show_details_hint } => {
            format!("  ⎿  ✓ 已更新 {plugin} —— {}", plugin_reload_summary(loaded, skipped, show_details_hint)).into()
        }
        Msg::SetupAutoReloaded { skills, warnings } =>
            format!("✓ Setup 完成，已自动刷新：{skills} 个 skill，{warnings} 个警告").into(),

        // ── 命令描述 ──
        Msg::CmdDescWebui => "启动浏览器 webui（子命令：stop / lan / --host <地址>）".into(),
Msg::CmdDescSetup =>
"扫描项目、安装种子文件并运行 setup skill [hooks|mcp|skills|all]".into(),
        Msg::CmdDescResume => "恢复上次会话".into(),
        Msg::CmdDescRename => "重命名当前会话".into(),
        Msg::CmdDescLogin => "使用 {oauth} 登录并领取 CodingPlan 模型".into(),
        Msg::CmdDescLogout => "退出登录".into(),
        Msg::CmdDescWhoami => "显示当前登录用户".into(),
        Msg::CmdDescModel => "设置默认 Provider / 模型，并切换当前会话".into(),
        Msg::CmdDescProvider => "管理 Provider（添加、编辑、删除、设为全局默认）".into(),
        Msg::CmdDescStatus => "显示会话状态".into(),
        Msg::CmdDescConfig => "显示配置文件路径".into(),
        Msg::CmdDescReload => "从磁盘重新加载 $ATOMCODE_HOME/config.toml".into(),
        Msg::CmdDescCd => "切换工作目录并开启新建对话".into(),
Msg::CmdDescInit => "分析项目并生成 AGENTS.md".into(),
Msg::CmdDescBg => "后台会话：/bg、/bg list、/bg <N>、/bg drop <N>".into(),
Msg::CmdDescBackground => "在隔离的后台上下文中运行一次性任务（只读工具子集）".into(),
        Msg::CmdDescDiff => "显示 git diff".into(),
        Msg::CmdDescClear => "开始新对话（清空上下文和屏幕）".into(),
        Msg::CmdDescSession => "开始新会话（清除对话）".into(),
        Msg::CmdDescCost => "显示本会话 Token 用量".into(),
        Msg::WebuiServerStopped => "webui 服务已停止，进程退出。".into(),
        Msg::CmdDescUsage => "显示 CodingPlan 用量（标签：当前窗口 / 总览 / 模型）".into(),
        Msg::CmdDescContext => "显示上下文预算明细".into(),
        Msg::CmdDescWorklog => "跨所有项目的每日工作复盘（/worklog [today|yesterday|月/日]）".into(),
        Msg::CmdDescCompact => "压缩对话历史".into(),
        Msg::CmdDescRemember => "保存记忆（/remember --global 为全局）".into(),
        Msg::CmdDescForget => "删除匹配的记忆".into(),
        Msg::CmdDescMemory => "显示所有已保存的记忆".into(),
        Msg::CmdDescMcp => "显示 MCP 服务器状态（子命令：reload、tools、login、logout、trust、untrust）".into(),
        Msg::CmdDescUndo => "撤销：把对话记忆回退一轮（/undo 或 /undo N）".into(),
        Msg::CmdDescRewind => "回退：把对话恢复到更早的检查点".into(),
        Msg::CmdDescWorktree => "Git 工作树隔离（create/list/done/cleanup）".into(),
        Msg::CmdDescUpgrade => "升级到最新版本（子命令：rollback）".into(),
        Msg::CmdDescPlan => "切换到 Plan 模式（只读探索）".into(),
        Msg::CmdDescBuild => "切换到 Build 模式（完整执行）".into(),
        Msg::CmdDescAuto => "切换到 Auto 模式（所有工具自动批准）".into(),
        Msg::CmdDescThink => "深度思考控制（on/off/budget N）".into(),
        Msg::CmdDescEffort => "模型推理强度控制（low / medium / high / xhigh / max / auto）".into(),
        Msg::CmdDescHelp => "显示帮助".into(),
        Msg::CmdDescKeys => "显示键盘快捷键".into(),
        Msg::CmdDescLanguage => "切换显示语言".into(),
        Msg::CmdDescQuit => "退出 {brand}".into(),
        Msg::CmdDescSkills => "浏览已加载的技能".into(),
        Msg::CmdDescPlugin => "插件市场（子命令：marketplace, install, uninstall, reload, list）".into(),
        Msg::CmdDescPaste => "从剪贴板粘贴图片（Windows 下 Ctrl+V 被终端拦截时的备用入口）".into(),
        Msg::CmdDescCopy => "复制上一条回复里的代码块，或用 /copy msg 复制整条回复（/copy、/copy N、/copy all、/copy msg）".into(),
        Msg::CopyOk { lines, chars } => format!("已复制代码块到剪贴板（{lines} 行，{chars} 字符）").into(),
        Msg::CopyOkMsg { lines, chars } => format!("已复制回复到剪贴板（{lines} 行，{chars} 字符）").into(),
        Msg::CopyNoCodeBlock => "上一条回复里没有代码块——用 /copy msg 复制整条回复".into(),
        Msg::CopyMsgEmpty => "上一条回复为空，没有可复制的内容".into(),
        Msg::CopyBadIndex { count } => format!("没有这个代码块——上一条回复共 {count} 个（用 /copy N，范围 1..={count}）").into(),
        Msg::CopyFailed => "剪贴板不可用——复制失败".into(),
        Msg::CmdDescSave => "把当前对话导出为 markdown 文件（/save、/save [文件名]）".into(),
        Msg::SaveOk { path } => format!("对话已保存到 {path}").into(),
        Msg::SaveEmpty => "当前没有对话内容可导出".into(),
        Msg::SaveIoError { error } => format!("保存对话失败：{error}").into(),
        Msg::SaveInvalidPath { path } => format!("路径无效——目录不存在：{path}").into(),
        Msg::SaveRefuseOverwrite { path } => format!("目标已存在且非 markdown 文件，已拒绝覆盖（避免误删源码/配置）：{path}。请换个 .md 文件名或新路径。").into(),
        Msg::CodeBlockCopied => "📋 代码块已复制到剪贴板".into(),
        Msg::CmdDescGuide => "向 atomcode-guide 提问使用方法".into(),
        Msg::CmdDescView => "在浮层窗口中查看文件内容".into(),
        Msg::CmdDescApp => "通过中继将当前会话暴露给手机 App（扫码配对；/app stop 断开）".into(),
        Msg::CmdDescSync => "接入实时 webui 会话（/sync off 断开）".into(),
        Msg::CmdDescReview => "审查当前代码改动（/review · /review staged · /review <基准>）".into(),
        Msg::CmdDescGoal => "设定完成目标（自主循环直到达成）".into(),
        Msg::CmdDescProxy => "切换出站代理模式".into(),
        Msg::CmdDescTodo => "显示当前任务清单；`/todo add <任务>` 追加一条，`/todo clear` 清空".into(),
        Msg::CmdDescTeam => "显示或控制 Team Agent 进度面板".into(),
        Msg::CmdDescSchedule => "查看定时任务列表和下次运行时间".into(),
        Msg::CmdDescDesktop =>
            "打开 {brand} 桌面端（已安装则启动，否则显示下载地址）".into(),
        Msg::CmdDescOpenrouter =>
            "接入 OpenRouter 免费模型（/openrouter 授权过就直接用保存的 key，首次走 OAuth；/openrouter login 重新授权；/openrouter <key> 直传已有密钥）".into(),
        Msg::DesktopOpening { name, path } =>
            format!("正在打开 {}…\n  {}\n", name, path).into(),
        Msg::DesktopNotInstalled { url } =>
            format!("未检测到 {{brand}} 桌面端。下载安装：\n  {}\n", url).into(),
        Msg::DesktopLaunchFailed { path, err } =>
            format!("找到了应用但启动失败：{}\n  {}\n", err, path).into(),
        Msg::TodoNoList => "当前无任务清单（模型尚未创建 todo）。".into(),
        Msg::TodoListHeader => "当前任务清单：".into(),
        Msg::TodoAddUsage => "用法：/todo add <任务描述>".into(),
        Msg::GuideMenuHeader => "📖 {brand} 使用指南 — 输入 /guide <问题> 提问".into(),
        Msg::GuideMenuTopics => "常用话题：".into(),
        Msg::GuideMenuGettingStarted => "怎么开始使用          首次安装、登录、配置".into(),
        Msg::GuideMenuSwitchModel => "怎么设置默认模型       /model /provider 操作".into(),
        Msg::GuideMenuMcp => "怎么用 MCP            MCP 服务器配置与管理".into(),
        Msg::GuideMenuSkills => "怎么用技能和插件       /skills /plugin 使用".into(),
        Msg::GuideMenuMemory => "怎么用记忆功能         /remember /forget /memory".into(),
        Msg::GuideMenuBackground => "怎么用后台任务         /bg 后台执行".into(),
        Msg::GuideMenuContext => "怎么管理上下文         /compact /context /cost".into(),
        Msg::GuideMenuKeybindings => "快捷键有哪些           键盘快捷键参考".into(),
        Msg::GuideMenuConfig => "怎么配置               config.toml 配置说明".into(),
        Msg::GuideMenuTip => "
  提示：输入 /guide <你的问题> 获取具体回答。
  例如：/guide 怎么设置默认模型
".into(),
        Msg::GuideMenuDocUrl => "  完整文档：https://atomcode.atomgit.com/docs/zh/".into(),
        Msg::CmdGuideInstalling => "正在安装 ask skill，请稍候...".into(),
        Msg::CmdGuideAutoInstall => "ask skill 未安装，正在自动安装 atomcode@atomcode-skills...".into(),
        Msg::CmdGuideAutoInvoke { topic } =>
            format!("ask skill 安装完成，正在回答：{}", topic).into(),
        Msg::CmdGuideSkillNotFound =>
            "安装完成但未找到 ask skill，请运行 /plugin reload 后重试".into(),
        Msg::CmdGuideInstallFailed { error } =>
            format!("安装 ask skill 失败：{}。请手动运行 /plugin install atomcode@atomcode-skills", error).into(),
        Msg::CmdPasteNoImage => "剪贴板中没有图片。".into(),
        Msg::CmdPasteNoImageOhos => {
            "鸿蒙上读不到系统剪贴板（文字和图片都读不到）。粘贴文字：在输入框里右键或长按，选「粘贴」；添加图片：存成文件后粘贴/输入它的绝对路径（如 /storage/.../pic.png）。".into()
        }

        // ── reasoning effort ──
        Msg::ReasoningEffortNoEffect => "当前模型未配置 reasoning_effort 支持，请在 /provider 中启用".into(),

        // ── 配置保存失败 ──
        Msg::ConfigSaveFailed { error } =>
            format!("配置保存失败：{}", error).into(),

        // ── OnboardingWizard ──
        Msg::OnboardingStepHeaderWelcome => "第 1/3 步 · 欢迎".into(),
        Msg::OnboardingStepHeaderLanguage => "第 2/3 步 · 语言".into(),
        Msg::OnboardingStepHeaderSetup => "第 3/3 步 · 配置".into(),
        Msg::OnboardingPanelTitle => "{brand}".into(),
        Msg::OnboardingIntroVersionLine { v } =>
            format!("版本 {v}  ·  在终端里运行的 AI 编程代理").into(),
        Msg::OnboardingIntroBullet1 =>
            "• 多步骤 agent loop · 内置代码图工具".into(),
        Msg::OnboardingIntroBullet2 =>
            "• 兼容所有 OpenAI 风格 API".into(),
        Msg::OnboardingIntroBullet3 =>
            "• 通过 CodingPlan 获取免费额度".into(),
        Msg::OnboardingIntroPressEnter => "按 Enter 继续。".into(),
        Msg::OnboardingIntroCtrlC => "Ctrl+C 可随时退出。".into(),
        Msg::OnboardingIntroCompactTagline =>
            "在终端里运行的 AI 编程代理。".into(),
        Msg::OnboardingLanguageTitleBilingual =>
            "Choose your language / 选择语言".into(),
        Msg::OnboardingLanguagePrompt =>
            "选择界面语言。任何时候都可以用 `/language` 修改。".into(),
        Msg::OnboardingLanguageOptionAuto =>
            "自动检测 (LC_ALL / LANG)".into(),
        Msg::OnboardingLanguageOptionEn => "English".into(),
        Msg::OnboardingLanguageOptionZhCn => "简体中文 (Simplified Chinese)".into(),
        Msg::OnboardingSetupTitle => "想怎么开始？".into(),
        Msg::OnboardingNavHint =>
            "1-3 选择 · Enter 确认 · ← 返回 · Esc 跳过".into(),
        Msg::OnboardingConfirmClear =>
            "/welcome 会清屏。是否继续？[y/N]".into(),
        Msg::CmdWelcomeDescription => "重新运行 onboarding 向导".into(),
        Msg::VisionPreprocessSuccess { char_count } =>
            format!("VL 识别图片成功，返回 {char_count} chars").into(),
        Msg::LidExpandHint => "点击展开".into(),
        Msg::LidCollapseHint => "点击收起".into(),
        Msg::VisionPreprocessFailed { reason } =>
            format!("VL 预处理失败：{reason} · 本轮以纯文字继续，图片已恢复可重试").into(),
        Msg::TurnSummary { done, turn_count, tool_call_count, duration, total_tokens, cached_pct } =>
            format!(
                "✓ {done} · {turn_count} 轮 · {tool_call_count} 工具 · {duration} · {} tokens{}",
                super::fmt_tokens(total_tokens),
                cached_pct.map(|p| format!(" · {p}% cached")).unwrap_or_default(),
            ).into(),
        Msg::TurnSummaryError { turn_count, tool_call_count, duration, total_tokens, reason } => {
            let cause = reason.map(|r| format!("：{r}")).unwrap_or_default();
            format!("✗ 已中断{cause} · {turn_count} 轮 · {tool_call_count} 工具 · {duration} · {} tokens", super::fmt_tokens(total_tokens)).into()
        }
        Msg::TurnSummaryPolicyDenied { turn_count, tool_call_count, duration, total_tokens, reason } => {
            let cause = reason.map(|r| format!("：{r}")).unwrap_or_default();
            format!("✗ 安全策略已终止本回合{cause} · {turn_count} 轮 · {tool_call_count} 工具 · {duration} · {} tokens", super::fmt_tokens(total_tokens)).into()
        }
        Msg::LoginQrHeader =>
            "  登录 AtomGit — 使用微信扫描下方二维码：\n\n".into(),
        Msg::LoginUrlAfterQr =>
            "\n\n  或在浏览器打开下方链接：\n  ".into(),
        Msg::LoginNoQrNoUrl =>
            "  当前终端无法渲染二维码，\n  \
             且该平台不支持基于 URL 的登录。\n  \
             请改用支持 Unicode 的终端以显示二维码。".into(),
        Msg::LoginUrlOnly =>
            "  在浏览器中打开此链接以登录 AtomGit：\n  ".into(),
        Msg::LoginCancelHint => "\n\n  按 ESC 取消\n".into(),
        Msg::CtxUsageHeader => "上下文用量".into(),
        Msg::CtxUsageNoTurns => "（请至少完成一轮对话 — 统计在每轮结束时记录）".into(),
        Msg::CtxUsageWaiting => "（等待首轮完成 — 当前仅为部分统计）".into(),
        Msg::CtxProvider => "Provider".into(),
        Msg::CtxCtxName => "ctx".into(),
        Msg::CtxLabelSystemPrompt => "系统提示".into(),
        Msg::CtxLabelToolDefs => "工具定义".into(),
        Msg::CtxLabelColdZone => "冷区".into(),
        Msg::CtxLabelMessages => "消息".into(),
        Msg::CtxLabelFree => "空闲".into(),
        Msg::CtxMessagesInWindow { n } => format!("窗口内消息数：{n}").into(),
        Msg::CtxSystemPromptHeader => "=== 系统提示 ===".into(),
        Msg::CtxSystemPromptEmpty => "（为空 — 完成一轮对话后捕获）".into(),
        Msg::CtxTokensSuffix => "tokens".into(),
        Msg::CompactingHistory => "正在总结之前的对话".into(),
        Msg::OverflowReduced { what, action, before, after, step, max } => format!("{what}，{action}（估算 {before} → {after} tokens，第 {step}/{max} 步）").into(),
        Msg::OverflowWouldNotFit => "上下文空间不足".into(),
        Msg::OverflowRefused => "上下文超出模型窗口".into(),
        Msg::OverflowToolOutputReduced => "已精简工具输出".into(),
        Msg::OverflowPartialExcerpts => "AI 摘要不完整，已改为保留部分对话摘录".into(),
        Msg::OverflowKeptExcerpts => "对话太长，较早的内容只保留了摘录。重要的要求请再说一次。".into(),
        Msg::ResumedHeavy { percent } => format!("这段对话已占用上下文的 {percent}%，可以用 /compact 压缩。").into(),
        Msg::OverflowSummaryDone => "已完成总结".into(),
        Msg::CompactSummaryFailed => "没有得到可用的总结".into(),
        Msg::CompactSummaryTimedOut => "模型生成总结超时".into(),
        Msg::CompactSummaryContextExceeded => "对话太长，这个模型无法总结".into(),
        Msg::CompactSummaryIncomplete => "总结为空或没有写完".into(),
        Msg::CompactSummaryAuthenticationFailed => "模型服务拒绝了总结请求，请检查 API key 和模型权限".into(),
        Msg::CompactSummaryRequestRejected => "模型服务不接受总结请求，请检查模型、额度和服务限制".into(),
        Msg::CompactSummaryRateLimited => "请求被模型服务限流，请稍等".into(),
        Msg::CompactSummaryRequestFailed => "总结请求失败，重试后仍未成功".into(),
        Msg::CompactNotSmaller => "压缩后不会变小".into(),
        Msg::CompactNotSmallerRetained => "目前没有可以压缩的旧内容。".into(),
        Msg::CompactDiagnosticRetained { reason } => format!("没有压缩成功：{reason}。对话不变，可以稍后再用 /compact 试一次。").into(),
        Msg::CompactSummaryModelReplaced { model, reason } => format!("摘要模型 {model} 未能生成本次摘要，改由对话模型生成：{reason}").into(),
        Msg::CompactDiagnosticReduced { reason } => format!("没有总结成功：{reason}。只精简了较早的工具输出。").into(),
        Msg::CompactNothingShort => "（无需压缩 — 当前对话较短）\n".into(),
        Msg::CompactStarting => "（正在使用 LLM 摘要进行压缩...）\n".into(),
        Msg::CompactInterrupted => "（压缩已中断 — coding runtime 已变更或停止）\n".into(),
        Msg::CompactUnavailableDuringSync =>
            "同步模式下 /compact 暂不可用；请先执行 /sync off".into(),
        Msg::CompactUnavailableDuringResync =>
            "本地 runtime 尚未恢复最新同步会话，暂不能执行 /compact".into(),
        Msg::LocalRuntimeRestorePending =>
            "本地 runtime 正在恢复同步会话，请稍候".into(),
        Msg::LocalRuntimeRestoreTimedOut =>
            "本地 runtime 恢复超时，已重新接回 Live 同步".into(),
        Msg::CompactNothingNoSavings { before, after } =>
            format!("（无需压缩 — 压缩后不会节省 token：{} → {}）\n", before, after).into(),
        Msg::CompactDropped { messages, before, after } =>
            format!("（已压缩 — 丢弃 {} 条消息，{} → {} tokens）\n", messages, before, after).into(),
        Msg::Compacting => "正在压缩…".into(),
        Msg::CompactingSlow => "正在压缩…（较慢）".into(),
        Msg::CompactMarkDrain { messages, before, after } =>
            format!("已压缩 · 摘要 {} 条 · ~{}→~{} tok", messages, before, after).into(),
        Msg::CompactMarkStub { saved } =>
            format!("已折叠工具输出 · 节省 ~{} tok", saved).into(),
        Msg::CompactNegligibleSavings => "（当前会话无需压缩）\n".into(),
        Msg::GoalHelp =>
            "  /goal — 朝着设定的条件自主进行多轮工作。\n  \
             用法：\n  \
             \u{20}\u{20}/goal <条件>          设定新目标；智能体循环执行直到评估器判定达成\n  \
             \u{20}\u{20}/goal                 显示当前目标状态\n  \
             \u{20}\u{20}/goal status          同上\n  \
             \u{20}\u{20}/goal clear           停止当前目标（别名：stop、off、reset、none、cancel）\n  \
             \u{20}\u{20}/goal help            显示本帮助\n  \
             说明：\n  \
             \u{20}\u{20}- 每轮由一个模型评估；在 {user_dir}/config.toml 里用 evaluator_provider\n  \
             \u{20}\u{20}\u{20}\u{20}指定（[models] 的 id 或 [providers] 的名字）。\n  \
             \u{20}\u{20}- 轮次上限：CodingPlan 调用额度的 30%（至少 50），没有套餐信息时为 300；\n  \
             \u{20}\u{20}\u{20}\u{20}ATOMCODE_GOAL_MAX_ROUNDS 可覆盖。默认没有时间上限，除非设置了\n  \
             \u{20}\u{20}\u{20}\u{20}ATOMCODE_GOAL_MAX_DURATION_SECS。达到上限后目标暂停——发一条消息即可继续。\n  \
             \u{20}\u{20}- 随时可用 Esc / Ctrl+C 停止目标。\n".into(),
        Msg::GoalStatus { condition, round, mins, secs } =>
            format!("  ◎ 目标：{}\n  轮次：{}\n  已用时：{} 分 {} 秒\n", condition, round, mins, secs).into(),
        Msg::GoalNoActive =>
            "  当前没有进行中的目标。\n  用法：/goal <条件>   |   /goal help\n".into(),
        Msg::GoalCleared => "  已清除目标。\n".into(),

        // ── /loop ──
        Msg::LoopStatus { label, round, mins, secs } =>
            format!("  ↻ loop：{} · 第 {} 轮 · {} 分 {} 秒\n", label, round, mins, secs).into(),
        Msg::LoopNoActive =>
            "  当前没有进行中的 /loop。\n  用法：/loop <间隔> <命令>  或  /loop <任务>\n".into(),
        Msg::LoopCleared => "  已停止 /loop。\n".into(),
        Msg::LoopRound { round, stats } =>
            format!("⚡ loop 第 {} 轮 · {}", round, stats).into(),
        Msg::LoopStopped => "⚠ loop 已停止（达到次数上限）\n".into(),
        Msg::LoopEnded { reason } =>
            format!("  ↻ Loop 已结束：{reason}\n").into(),
        Msg::LoopNoPersistHint =>
            "  （提示：重启 / 恢复会话后该 loop 不会保留）".into(),
        Msg::CmdDescLoop =>
            "按固定间隔重复执行提示/命令，或让模型自主决定节奏".into(),

        // ── 能力行自己挂的命令，菜单怎么画 ──
        Msg::CmdCatalogWorktree =>
            "开一个自己的分支与 checkout 并进去干活；`list` 看有哪些，`done` 仅回主检出（不提交或合并），`cleanup` 清理前请确认成果已合并".into(),
        Msg::WorktreeReturned { path } => format!("已切回主检出：{path}。本操作仅切换目录，不提交或合并；原 worktree 的改动和提交仍保留在原处。请确认成果已提交并合并后再清理 worktree。").into(),
        Msg::WorktreeDirty { name } => format!("`{name}` 里仍有未提交改动，清理已拒绝。请先处理并确认成果已合并；`/worktree cleanup {name} --force` 会丢弃未提交内容。").into(),
        Msg::WorktreeHoldsOthers { name, others } => format!("`{name}` 里面还有别的 worktree，清理会把它们一起删掉，已拒绝。请先处理：{others}").into(),
        Msg::WorktreeLeftFor { path } => format!("会话现在位于 {path}，没能切回原来的目录").into(),
        Msg::WorktreeHelp => "用法：`/worktree [create] <名字> [基准]` 创建并进入；`/worktree list` 查看；`/worktree done` 仅切回主检出，不提交或合并；`/worktree cleanup <名字> [--force]` 清理前请确认成果已合并，--force 会丢弃未提交内容。".into(),
        Msg::CmdCatalogWorktreeUsage =>
            "[create] <名字> [基准] | list | done | cleanup <名字> [--force]".into(),
        Msg::CmdCatalogInit =>
            "让模型读一遍这个仓库，把 AGENTS.md 写出来或改好".into(),
        Msg::CmdCatalogWorklog =>
            "跨所有项目翻一天的会话记录，做成一份工作日报".into(),
        Msg::CmdCatalogWorklogUsage => "[今天|昨天|8/27]".into(),
        Msg::CmdCatalogGoal =>
            "自己干到条件成立为止；`stop` 收工，`pause` 先搁着。".into(),
        Msg::CmdCatalogGoalUsage => "<要达成的条件> | stop | pause | recheck | report | questions | answer <id> <text>".into(),
        Msg::CmdCatalogLoop =>
            "一遍遍地做同一件事，直到 `stop`。".into(),
        Msg::CmdCatalogLoopUsage => "<每轮要做的事> | stop".into(),
        Msg::CmdCatalogQueue =>
            "排在下一轮前面的话 —— 现在不打断，下一轮模型先看到它。".into(),
        Msg::CmdCatalogQueueUsage => "<要先说的话>".into(),
        Msg::CmdCatalogPolicy =>
            "卡在策略边界上时，说怎么往下走；不带参数就是问有哪些走法。".into(),
        Msg::CmdCatalogReview =>
            "让评审员看一遍现在的改动；只读，不改".into(),
        Msg::CmdCatalogSkills =>
            "装了哪些 skill；给名字就把它们一起用上".into(),
        Msg::CmdSkillSpellingSuggestion { candidates } => format!("你是否想使用 {candidates}？未自动纠正或加载。").into(),
        Msg::CmdSkillTaskSpelling { word, candidates } => format!("`{word}` 未识别为技能，仍作为任务正文；你是否想使用 {candidates}？未自动纠正或额外加载技能。").into(),
        Msg::CmdCatalogSkillsEmpty => "一个 skill 都没装".into(),
        Msg::CmdCatalogSkillDirs => "Skill 扫描目录".into(),
        Msg::CmdCatalogSkillDiagnostics => "Skill 加载诊断".into(),
        Msg::CmdSkillsHistory => "本会话技能使用历史（不代表持续授权）".into(),
        Msg::CmdSkillsListOption => "用法与使用历史；可用 $a $b 任务同时加载".into(),
        Msg::CmdSkillsHelp => "查看用法与历史：/skills --list\n同时使用：/skills <名字> [名字2 ...] [任务]\nTUI 简写：$<名字> $<名字2> [任务]（也支持 ¥ 和 ￥）。\n显式 $名字 必须全部存在；任务正文开始后的 $词 保持原文。\n可以再次调用以重新注入。历史使用不代表权限仍有效或内容仍保留在模型上下文中。".into(),
        Msg::CmdSkillUsed { count, turn } => format!("本会话使用过：{count} 个回合，最近第 {turn} 回合").into(),
        Msg::CmdSkillUnknownExplicit { name } => format!("没有可调用的 skill `{name}`；本次未提交任何技能。请用 /skills 查看可用名称。").into(),
        Msg::CmdCatalogSkillsUsage => "[名字… [给它们的话]]".into(),
        Msg::CmdCatalogSkillUsage => "[给它的话]".into(),
        Msg::CmdCatalogPromptCommandUsage => "[命令参数]".into(),
        Msg::CmdCatalogMemory => "查看、筛选和管理记忆条目".into(),
        Msg::CmdCatalogMemoryUsage => "[--topic <主题>] [--status <状态>] [--expired|--expiring-within N] | update|pin|unpin|deprecate <ID>".into(),
        Msg::CmdCatalogRemember =>
            "记住一句话，以后每个会话都带着".into(),
        Msg::CmdCatalogRememberUsage => "[--topic <主题>] [--source <来源>] [--pin] [--ttl-days N] <要记住的话>".into(),
        Msg::CmdCatalogForget => "把记住的某句话删掉".into(),
        Msg::CmdCatalogForgetUsage => "<关键词> | --id <ID>".into(),
        Msg::RelayQrHint { url, detail } => {
            format!("手机浏览器扫码访问（中继）：{url}\n{detail}").into()
        }
        Msg::RelayNotStarted { error } => {
            format!("\n中继访问未启动：{error}。本机地址仍可使用。").into()
        }
        Msg::RelayInvalidAddress => "中继地址无效".into(),
        Msg::RelayHttpsRequired => "中继须使用 HTTPS（本机测试可用 HTTP）".into(),
        Msg::RelayStartCancelled => "中继启动已取消".into(),
        Msg::RelayConnectTimeout => "中继连接超时，请检查网络或接入口令".into(),
        Msg::RelayInitFailed => "无法初始化中继连接".into(),
        Msg::RelayUnreachable => "无法连接中继服务".into(),
        Msg::RelayWebuiNotEnabled => {
            "中继尚未启用 WebUI，请先升级中继服务并配置 WebUI 静态资源".into()
        }
        Msg::RelayClientStartFailed => "中继客户端启动失败".into(),
        Msg::RelayClientExited { log } => {
            if log.is_empty() {
                "中继客户端已退出，请检查接入口令和客户端版本".into()
            } else {
                format!("中继客户端已退出，请检查接入口令和客户端版本（中继日志：{log}）").into()
            }
        }
        Msg::RelayGlibcMissing { symbols, log } => {
            format!("中继客户端需要更高版本的 glibc（缺少 {symbols}），详见中继日志 {log}").into()
        }
        Msg::MigrationSkillActive => "已经生效：直接读取，无需迁移。".into(),
        Msg::MigrationSkillRejected { reason } => format!("技能加载器拒绝了它：{reason}").into(),
        Msg::MigrationSkillOverridden { name } => {
            format!("已被覆盖：另一个目录里同名的「{name}」优先生效。").into()
        }
        Msg::MigrationUnreadableFile { reason } => format!("文件读取失败：{reason}").into(),
        Msg::MigrationSkillDepthLimit => "分组目录层级超出上限".into(),
        Msg::MigrationSkillSymlinkCycle => "检测到符号链接环".into(),
        Msg::MigrationSkillMdNotAFile => "这里的 SKILL.md 不是普通文件，该技能无法加载。".into(),
        Msg::MigrationSkillCopyable { target } => {
            format!("尚未生效。复制到 {target} 就能搬过来。").into()
        }
        Msg::MigrationSkillNotInEffect => "没有生效，技能加载器也没有给出原因。".into(),
        Msg::MigrationForeignUnparseable => {
            "这个文件本身无法解析，即使复制过去也加载不了。".into()
        }
        Msg::MigrationBrokenLink => "这是一个断链：目标已经不存在，任何东西都无法加载它。".into(),
        Msg::MigrationNotARegularFile => "这不是普通文件，无法作为技能加载。".into(),
        Msg::MigrationNotADirectory => "这不是目录，无法在其中扫描技能。".into(),
        Msg::MigrationReportDepthLimit => "扫描在此停止：分组目录层级超出上限".into(),
        Msg::MigrationReportSymlinkCycle => "扫描在此停止：检测到符号链接环".into(),
        Msg::MigrationReportEntryUnusable { reason } => {
            format!("这个条目无法作为技能使用：{reason}").into()
        }
        Msg::ModelNoImageSupport { model } => format!(
            "当前模型「{}」不支持图片输入，且未配置 vision_preprocessor_provider。\
             请用 /model 切换到支持视觉的模型，或在配置中设置 vision_preprocessor_provider。",
            model
        )
        .into(),
        Msg::VisionPreprocessorUnresolvable { model, provider } => format!(
            "当前模型「{}」不支持图片输入；已配置的 vision_preprocessor_provider 「{}」 \
             无法解析（请检查名称是否与配置中的 provider/model 一致）。\
             请修正该名称，或用 /model 切换到支持视觉的模型。",
            model, provider
        )
        .into(),
        // ── --dangerously-skip-permissions / -y ──
        Msg::BypassWarningBanner => "\u{26a0} 已开启自动批准（--dangerously-skip-permissions），大多数操作不再询问。\n".into(),
        Msg::BypassWarningHeadless =>
            "[headless] --dangerously-skip-permissions 已启用。需要单次确认的操作将被拒绝。".into(),

        Msg::AdminWarningBanner => "\u{26a0} 正以管理员权限运行，模型可能改动系统文件，建议换普通账号。".into(),
        Msg::AdminWarningHeadless =>
            "[warning] 正在以管理员权限运行 — 模型可能可以访问系统文件。".into(),

        Msg::CtrlCAgainToExit => "  （再次按 Ctrl+C 退出）\n".into(),
        Msg::EscAgainToUndo => "  （再次按 Esc 打开回退选择）\n".into(),
        Msg::BashInputHint => "回车执行 bash 命令".into(),
        Msg::ShellModeHint => "! 进入 shell 模式".into(),
        Msg::PendingMessagesTitle =>
            "将在下一次工具调用后提交的消息（按 Esc 中断并立即发送）".into(),
        Msg::PendingMessagesNotSent { count } =>
            format!("运行时已停止，{count} 条待处理消息未发送").into(),
        Msg::HintMultiLineInput =>
            "  \u{24d8} 多行输入：在行尾加 `\\` 再按 Enter。\n    \
            所有终端均可用。（Shift / Alt / Ctrl + Enter 在部分终端也支持，\n    \
            取决于该终端的键盘协议 — 可以试试看。）\n\n"
                .into(),

        // ── /bg（后台会话）──
        Msg::PreviewModel { model } => format!("模型：{model}").into(),
        Msg::PreviewSaid => "你：".into(),
        Msg::PreviewAnswered => "它：".into(),
        Msg::BgHelp =>
            "  /bg                 将当前会话放到后台，打开新的前台会话\n  /bg list            列出后台会话\n  /bg <N>             恢复第 N 号后台会话\n  /bg drop <N>        丢弃第 N 号后台会话\n  /bg help            显示此帮助\n".into(),
        Msg::BgListEmpty => "  没有后台会话。\n".into(),
        Msg::BgListHeader => "  #   ID        状态       创建时间   摘要\n".into(),
        Msg::BgListRow { slot, short_id, state, age, summary } =>
            format!("  {:<3} {:<8}  {:<9}  {:<8}  {}\n", slot, short_id, state, age, summary).into(),
        Msg::BgStateRunning => "运行中".into(),
        Msg::BgStateIdle => "空闲".into(),
        Msg::BgStateDone => "已完成".into(),
        Msg::BgStateCancelled => "已取消".into(),
        Msg::BgStateError => "错误".into(),
        Msg::BgAgeNow => "刚刚".into(),
        Msg::BgAgeMinutes { n } => format!("{n} 分钟").into(),
        Msg::BgAgeHours { n } => format!("{n} 小时").into(),
        Msg::BgAgeDays { n } => format!("{n} 天").into(),
        Msg::BgSlotLimitReached { max } =>
            format!("后台槽位已达上限（{max}）").into(),
        Msg::BgBackgroundCurrent { new_id, slot, old_id, state } =>
            format!("  新前台会话 [{new_id}]\n  后台：[#{slot}] {old_id}（状态：{state}）\n").into(),
        Msg::BgInvalidSlot { slot, available } =>
            format!("无效的后台槽位 {slot}（可用：{available}）").into(),
        Msg::BgNoRuntimeClient => "后台会话没有在运行".into(),
        Msg::BgResumed { slot, short_id } =>
            format!("  已恢复后台 [#{slot}] {short_id}\n").into(),
        Msg::BgPreviousForegroundMoved { slot } =>
            format!("  原前台会话已移至 [#{slot}]\n").into(),
        Msg::BgDropped { slot, short_id } =>
            format!("  已丢弃后台 [#{slot}] {short_id}\n").into(),
        Msg::BgTaskStarted { slot, short_id } =>
            format!("  后台：[#{slot}] {short_id}（状态：运行中）\n").into(),
        Msg::BgTaskTimedOut { secs } =>
            format!("后台任务超时（{secs} 秒）。").into(),
        Msg::BgTaskError { error } =>
            format!("错误：{error}").into(),
        Msg::BgTaskCancelled => "已取消。".into(),
        Msg::BgTaskNoSummary => "任务完成（无摘要文本）。".into(),
        // ── CLI atomcode --help i18n ──
        Msg::CliAbout => "终端中的 AI 编程助手".into(),
        Msg::CliAboutLogin => "通过 {oauth} 登录并领取 CodingPlan 模型".into(),
        Msg::CliAboutLogout => "退出登录".into(),
        Msg::CliAboutStatus => "查看当前登录状态".into(),
        Msg::CliAboutUpgrade => "就地升级 atomcode 到最新发布版本".into(),
        Msg::CliAboutRollback => "回退到上一个版本（与 .bak 交换）".into(),
        Msg::CliAboutMcp => "管理 .mcp.json 中的 MCP 服务器配置".into(),
        Msg::CliAboutDaemon => "启动用于 IDE 集成的 HTTP 守护进程".into(),
        Msg::CliAboutWebui => "启动本地浏览器 webui".into(),
        Msg::CliAboutTelemetry => "遥测控制".into(),
        Msg::CliAboutPlugin => "管理技能/命令插件".into(),
        Msg::CliAboutUninstall => "卸载 {brand}：移除二进制文件、PATH 编辑和数据".into(),
        Msg::CliAboutSetup => "检查项目能力，配置可选工具".into(),
        Msg::CliAboutHooks => "管理钩子（列表、测试、启用/禁用）".into(),
        Msg::CliAboutHooksList => "列出所有已加载钩子及其状态".into(),
        Msg::CliAboutHooksTest => "按名称测试指定钩子".into(),
        Msg::CliAboutHooksPaths => "显示钩子配置路径".into(),
        Msg::CliAboutPluginMarketplace => "市场注册操作".into(),
        Msg::CliAboutPluginInstall => "从已注册的市场安装插件".into(),
        Msg::CliAboutPluginUninstall => "卸载已安装的插件".into(),
        Msg::CliAboutPluginList => "列出已安装的插件".into(),
        Msg::CliAboutMarketplaceAdd => "克隆市场 git 仓库并在本地注册".into(),
        Msg::CliAboutMarketplaceRemove => "删除已注册的市场".into(),
        Msg::CliAboutMarketplaceUpdate => "重新拉取已注册的市场并刷新插件索引".into(),
        Msg::CliAboutMarketplaceList => "列出已注册的市场".into(),
        Msg::CliAboutMcpAdd => "添加或替换 stdio 或 HTTP MCP 服务器".into(),
        Msg::CliAboutMcpAddGithubOauth => "使用 OAuth 添加 GitHub 远程 MCP 服务器".into(),
        Msg::CliAboutMcpLogin => "完成远程 MCP 服务器的 OAuth 登录".into(),
        Msg::CliAboutMcpLogout => "删除远程 MCP 服务器的已保存 OAuth 凭据".into(),
        Msg::CliAboutTelemetryStatus => "查看当前遥测状态和队列统计".into(),
        Msg::CliAboutTelemetryEnable => "启用遥测".into(),
        Msg::CliAboutTelemetryDisable => "禁用遥测".into(),
        Msg::CliAboutTelemetryDump => "打印待发送的队列事件".into(),
        Msg::CliAboutTelemetryClear => "清除队列事件".into(),
        Msg::CliHelpContinue => "继续上一次会话而不是启动新会话".into(),
        Msg::CliHelpProvider => "指定使用的 Provider（覆盖配置默认值）".into(),
        Msg::CliHelpModel => "指定使用的模型（覆盖配置中的 Provider 模型）".into(),
        Msg::CliHelpLang => "设置界面语言（如 en、zh-CN、zh）".into(),
        Msg::CliHelpConfig => "配置文件路径".into(),
        Msg::CliHelpDir => "工作目录（默认为当前目录）".into(),
        Msg::CliHelpPrompt => "在无头（非交互）模式下运行的提示".into(),
        Msg::CliHelpPromptFile => "从文件读取提示".into(),
        Msg::CliHelpImage => "为无交互模式的提示附加本地图片（可重复指定）".into(),
        Msg::CliHelpVerbose => "在 stderr 上显示工具调用、token 用量和回合摘要".into(),
        Msg::CliHelpDev => "禁用本次启动的自动更新".into(),
        Msg::CliHelpNoTelemetry => "禁用本次调用的遥测".into(),
        Msg::CliHelpDangerouslySkipPermissions => "跳过所有权限提示 -- 自动批准每个工具调用".into(),
        Msg::CliHelpForce => "即使已是最新版本也重新安装".into(),
        Msg::CliHelpPortDaemon => "监听端口（默认：13456）".into(),
        Msg::CliHelpClient => "遥测客户端标识".into(),
        Msg::CliHelpIdleTimeout => "空闲关闭超时（秒）；0 禁用".into(),
        Msg::CliHelpPortWebui => "端口（默认：13457）".into(),
        Msg::CliHelpHost => "绑定地址（默认：127.0.0.1）".into(),
        Msg::CliHelpUninstallYes => "跳过提示；使用每组的默认决定".into(),
        Msg::CliHelpUninstallPurge => "完全清除 {user_dir}/".into(),
        Msg::CliHelpUninstallKeepData => "完全保留 {user_dir}/".into(),
        Msg::CliHelpUninstallDryRun => "仅打印计划；不执行操作".into(),
        Msg::CliHelpMcpGlobal => "写入 {user_dir}/mcp.json 而非 <dir>/.mcp.json".into(),
        Msg::CliHelpMcpDir => "项目 .mcp.json 的目录".into(),
        Msg::CliHelpMcpName => "服务器键名".into(),
        Msg::CliHelpHooksTestName => "要测试的钩子名称".into(),
        Msg::CliHelpPluginSpec => "如 plugin@marketplace".into(),
        Msg::CliHelpMarketplaceUrl => "市场仓库的 Git URL".into(),
        Msg::CliHelpMarketplaceName => "市场名称".into(),
        Msg::CliAboutHelp => "打印帮助信息".into(),
        Msg::CliHelpMcpCommand => "可执行文件及参数".into(),

        // ── /usage modal ──
        Msg::UsageTabCurrent => "当前窗口".into(),
        Msg::UsageTabOverview => "总览".into(),
        Msg::UsageTabModels => "模型".into(),
        Msg::UsageCurrentTitle => "速率限制窗口".into(),
        Msg::UsageResetsIn { hms } => format!("剩余重置时间 {hms}").into(),
        Msg::UsageWindowHours { hours } => format!("{hours} 小时滚动窗口").into(),
        Msg::UsageWindowUnavailable => "窗口数据不可用".into(),
        Msg::UsageStatFavorite => "最常用模型".into(),
        Msg::UsageStatTotal => "总 Token 数".into(),
        Msg::UsageStatRequests => "请求次数".into(),
        Msg::UsageStatActiveDays => "活跃天数".into(),
        Msg::UsageStatMostActive => "最活跃日期".into(),
        Msg::UsageStatLongestStreak => "最长连续天数".into(),
        Msg::UsageStatCurrentStreak => "当前连续天数".into(),
        Msg::UsageHeatLess => "少".into(),
        Msg::UsageHeatMore => "多".into(),
        Msg::UsageModelsTitle => "各模型用量".into(),
        Msg::UsageNoData => "暂无用量数据".into(),
        Msg::UsageFooterHint => "← / → 或 Tab 切换 · Ctrl+S 复制 · Esc 关闭".into(),
        Msg::UsageFetchFailed { error } => format!("加载用量失败：{error}").into(),
        Msg::UsagePlanTitle => "计划".into(),
        Msg::UsagePlanActive => "生效中".into(),
        Msg::UsagePlanExpired => "已过期".into(),
        Msg::UsagePlanClaimedExpires { claimed, expires } =>
            format!("领取 {claimed} · 到期 {expires}").into(),
        Msg::UsagePlanRemaining { remaining, total } =>
            format!("剩余 {remaining}/{total} 天").into(),
        Msg::UsageCopied => "已复制到剪贴板".into(),
        Msg::UsageCodingPlanOnly =>
            "使用情况仅 CodingPlan 可用 — 请先 /login。".into(),

        // ── CodingRuntime provider init ──
        Msg::ProviderInitFailed { detail } =>
            format!("模型初始化失败：{detail}").into(),
        Msg::ProviderInitNeedsLogin =>
            "尚未登录，模型暂不可用；运行 /login 后可继续对话。".into(),
        Msg::ProviderInitSourceBuild =>
            "当前为源码构建，无法使用 AtomGit 免费网关。请用 /provider 配置一个自带 api_key \
             的模型（如 DeepSeek 官方 / GLM / OpenAI），或改用官方发布版。".into(),
        Msg::GatewayAuthUnavailable { base_url } =>
            format!(
                "provider base_url「{base_url}」是 AtomGit 网关，当前构建无法对其鉴权。请使用官方版本，\
                 或将该 provider 指向带 api_key 的标准 OpenAI 兼容端点。"
            ).into(),
        Msg::GoalStarted => "目标已启用，将持续执行直到完成。".into(),
        Msg::StreamStalled => "按 esc 可取消".into(),
        Msg::StreamRecoveryPreserved { max_recoveries } => format!("模型响应中断，已保留收到的内容，正在尝试继续（本轮最多自动恢复 {max_recoveries} 次）。").into(),
        Msg::StreamRecoveryRetry { attempt, max_recoveries, delay_secs } => format!("连接中断，已保留进度，{delay_secs} 秒后尝试继续（{attempt}/{max_recoveries}）；可按 Esc 取消。").into(),
        Msg::StreamRecoveryExhausted { max_recoveries: 0 } => "连接中断。发送「继续」接着往下。".into(),
        Msg::StreamRecoveryExhausted { max_recoveries } => format!("连接多次中断，自动重试 {max_recoveries} 次仍没有成功。网络恢复后发送「继续」。").into(),
        Msg::StreamRecoveryUnsafeTools => "连接中断，正在调用的工具不确定有没有执行。请先核对，再发送「继续」。".into(),
        Msg::StreamRecoveryNoProgress => "还没收到回复，连接就断了。请检查网络，然后重发。".into(),
        Msg::StreamRecoverySucceeded => "✓ 已从流中断处恢复".into(),
        Msg::ContextFromPeer => "对 agent 说".into(),
        Msg::ContextFromMemory => "来自记忆".into(),
        Msg::ContextFromReminder => "AtomCode 提示".into(),
        Msg::ContextFromContinuation => "引擎追问了一轮".into(),
        Msg::ContextFromCompaction => "折叠历史的摘要".into(),
        Msg::OutputTruncationRunning { attempt, max_attempts } =>
            format!("输出达到上限，正在自动续写（{attempt}/{max_attempts}）").into(),
        Msg::OutputTruncationHeader => "输出达到上限".into(),
        Msg::OutputTruncationQuestion =>
            "模型的单次输出达到上限，自动续写仍未完成。下一步如何处理？".into(),
        Msg::OutputTruncationContinue => "继续完成".into(),
        Msg::OutputTruncationContinueDesc => "从已保留的内容继续，并改用分段写入".into(),
        Msg::OutputTruncationStop => "停止".into(),
        Msg::OutputTruncationStopDesc => "保留当前已生成的内容并结束回合".into(),
        Msg::ConhostScrollHint =>
            "提示：经典 Windows 控制台功能受限——任务执行中无法上滚查看历史，字符与吉祥物也会降级显示。\
             换用 \x1b[1;96mWindows Terminal\x1b[0m 体验更佳。"
                .into(),

        // ── the new front end's launcher (`atomcode-cli`) ──
        Msg::SettingAcceptsOptionalBool => "true | false | 不设".into(),
        Msg::AppliesNow => "立刻".into(),
        Msg::AppliesNextTurnCli => "下一回合".into(),
        Msg::AppliesAgentReassemble => "重装 agent 之后".into(),
        Msg::AppliesCapabilityReprepare => "重载能力之后".into(),
        Msg::AppliesNextStartup => "下次启动".into(),
        Msg::AppliesNextWebuiStart => "下次启动 WebUI".into(),
        Msg::NoSuchSettingCli { id } => format!("没有 `{id}` 这一项").into(),
        Msg::ConfigFileUnreadable { error } => format!("配置文件读不动：{error}").into(),
        Msg::SettingValueRejected { value, error } => format!("`{value}` 不合适：{error}").into(),
        Msg::ApiErrorRetrying { reason, seconds, attempt, max } => format!("模型服务出错（{reason}），{seconds} 秒后自动重试（{attempt}/{max}）").into(),
        Msg::VisionRecognised { model, text } => format!("[图片内容（由 {model} 识别）]\n{text}").into(),
        Msg::VisionFailed => "[图片识别失败]".into(),
        Msg::TurnNotStoredCli { why } => format!("这一回合没能存下来：{why}").into(),

        // ── resuming from the shell (`atomcode-cli`) ──
        Msg::ResumeHint { cmd } => format!("继续此会话，运行：{cmd}").into(),
        Msg::ResumeHintBackground { cmd } => format!("继续后台会话，运行：{cmd}").into(),

        Msg::MigrationInstructionsActive => "直接读取本项目的这个文件 —— 已经生效".into(),
        Msg::MigrationInstructionsCopyable { target } => {
            format!("复制到 {target} 后对所有项目生效").into()
        }
        Msg::MigrationInstructionsShadowed { by } => {
            format!("不会被读取：本项目中 {by} 的优先级更高").into()
        }
        Msg::MigrationInstructionsEmpty => "这个文件是空的，因此没有加载任何内容".into(),
        Msg::MigrationPermissionsActive => "已并入本项目的权限规则 —— 已经生效".into(),
        Msg::MigrationPermissionsNeedTrust => {
            "deny 规则已经生效；allow 规则需要先在项目目录运行 `atomcode trust` 授权".into()
        }
        Msg::MigrationPermissionsCopyable { target } => {
            format!("复制到 {target} 后即成为全局权限规则").into()
        }
        Msg::MigrationMcpCopyable { count, target } => {
            format!("{count} 个 MCP 服务器 —— 可复制到 {target}").into()
        }
        Msg::MigrationMcpActive { count } => {
            format!("{count} 个 MCP 服务器 —— 直接读取本项目的这个文件").into()
        }
        Msg::MigrationMcpAllDisabled { count } => {
            format!("{count} 个 MCP 服务器已配置但被禁用 —— 都没有在运行").into()
        }
        Msg::MigrationMcpRemoteNotCopyable => {
            "远程 MCP 服务器（只有 url）—— 无法复制为 stdio 命令".into()
        }
        Msg::MigrationRulesRejected => "我们的加载器会拒绝这个文件，因此其中规则都不生效".into(),
        Msg::MigrationHooksCopyable { target } => {
            format!("可复制到 {target}").into()
        }
        Msg::MigrationProviderCopyable { base_url, key } => {
            format!("其中的 provider 设置可以导入（endpoint {base_url}，凭据 {key}）—— 写入前请先确认")
                .into()
        }
        Msg::MigrationProviderNameUnusable { name } => {
            format!("{name}：这个名字不能作为账号 id —— 未导入").into()
        }
        Msg::MigrationProviderProtocolUnsupported { protocol } => {
            format!("这个端点说的是 {protocol}，我们不支持 —— 未导入").into()
        }
        Msg::MigrationProviderNothingToConnectTo => {
            "这个 provider 没有写端点也没有写凭据 —— 没有可连接的对象".into()
        }
        Msg::MigrationCredentialHasDollar => {
            "这个密钥里含有 `$`，配置会把它展开 —— 未导入".into()
        }
        Msg::MigrationOpencodePlaintextCredentials => {
            "这个文件里是明文密钥 —— 只报告，不搬运".into()
        }
        Msg::MigrationAgentsBlocked => {
            "我们的角色文件需要 permission 与 difficulty 前置元数据，Claude 的 subagent 文件没有 \
             —— 未迁移"
                .into()
        }
        Msg::MigrationPluginsBlocked => "插件清单格式是对方的 —— 未迁移".into(),
        Msg::MigrationSessionsBlocked { count } => {
            format!("{count} 个会话文件 —— 历史转换有损，本期未做").into()
        }

        Msg::MigrationUnreadableConfig => "这个配置文件无法解析，因此其中内容都没读到".into(),

        Msg::MigrationReportEmpty => "没有发现其他 AI 编码 Agent 留下的资产。".into(),
        Msg::MigrationSummary {
            total,
            active,
            imported,
            actionable,
            blocked,
        } => format!(
            "\n共 {total} 项资产：{active} 项已经生效，{imported} 项已导入，\
             {actionable} 项可以带走，{blocked} 项带不走。\n"
        )
        .into(),
        Msg::MigrationStatusActive => "已经生效".into(),
        Msg::MigrationStatusImported => "已导入".into(),
        Msg::MigrationStatusActionable => "可以带走".into(),
        Msg::MigrationStatusBlocked => "带不走".into(),
        Msg::MigrationAlreadyImported => "已在你的配置里 —— 没有需要带过来的了".into(),

        Msg::MigrationImportDone { imported } => format!("已导入：{imported}。").into(),
        Msg::MigrationImportSkipped { skipped } => format!("未导入：{skipped}。").into(),
        Msg::MigrationImportNone => "没有发现可导入的 provider 账号。".into(),
        Msg::MigrationProvidersUnreadable { reasons } => {
            format!("无法读取 provider 配置：{reasons}").into()
        }
        Msg::MigrationImportAlreadyThere { already } => {
            format!("已经在配置里：{already}。").into()
        }
        Msg::MigrationImportConflict { id } => {
            format!("{id}：已存在同名但不同的账号 —— 没有覆盖。").into()
        }
        Msg::MigrationCredentialReferenceUnsupported => "请手动配置此端点或凭据引用。".into(),
        Msg::MigrationClaudeAuthAmbiguous => "Claude Code 同时配置了两种认证方式，请手动选择要使用的凭据。".into(),
        Msg::MigrationProjectConfirmationRequired => "项目级账号需要交互式确认。".into(),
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
                format!("，模型 {models}")
            };
            // **凭据的下场要说清楚。** 明文密钥要说明「会被**复制进**这个文件」，
            // 并写出是哪个文件。
            let credential = match credential.strip_prefix("plaintext") {
                Some(_) => format!("，并把其中的**明文密钥**复制进 {destination}"),
                None => match credential.strip_prefix("env:") {
                    Some(name) => {
                        format!("，并使用环境变量 {name}（密钥留在原地）")
                    }
                    None => String::new(),
                },
            };
            format!(
                "要从 {source} 导入账号 `{id}`（{protocol} -> {endpoint}）{models}{credential}吗？[y/N] "
            )
            .into()
        }

        // ── `atomcode webui --install-service` 及其同类 ──
        Msg::WebuiResidentNoRelay => {
            "常驻服务只能本机访问，不提供手机扫码；需要扫码时另开一个前台的：atomcode webui --port 13458"
                .into()
        }
        Msg::WebuiForegroundHint => {
            "关闭此窗口 WebUI 就会停止；想让它常驻后台、开机登录后自动运行：atomcode webui --install-service"
                .into()
        }
        Msg::WebuiLegacyItemUnreadable { name } => {
            format!("早期版本的登录项（{name}）读不出它运行的程序，无法判断是否属于本配置").into()
        }
        Msg::WebuiLockBusy => {
            "另一个 WebUI 常驻服务的安装或卸载正在进行，请等它结束后再试。".into()
        }
        Msg::WebuiResidentRunning { url } => format!("WebUI 常驻服务运行中：{url}").into(),
        Msg::WebuiResidentOpened { url } => {
            format!("已在浏览器打开常驻运行的 WebUI：{url}").into()
        }
        Msg::WebuiResidentRunningManually { url } => {
            format!("WebUI 常驻服务运行中，请在浏览器打开：{url}").into()
        }
        Msg::WebuiCannotStopProcess { binary, pids } => {
            format!("无法结束运行 {binary} 的进程（pid {pids}）").into()
        }
        Msg::WebuiCannotReplace { target } => format!("无法替换 {target}").into(),
        Msg::WebuiRolledBack => "已撤销本次安装，恢复到安装前的状态。".into(),
        Msg::WebuiRestoredPort { port } => {
            format!("已恢复原来端口 {port} 上的常驻服务。").into()
        }
        Msg::WebuiRestoredNotStarted { port, log } => format!(
            "已重新注册原来端口 {port} 上的常驻服务，但它没有启动。日志：{log}"
        )
        .into(),
        Msg::WebuiRollbackFailed { error } => format!(
            "撤销时出错（{error}），请运行 atomcode webui --uninstall-service 清理。"
        )
        .into(),
        Msg::WebuiFixedPortRequired => "常驻服务需要固定端口，不能用 --port 0。".into(),
        Msg::WebuiPortInUse { port } => format!(
            "端口 {port} 已被占用（可能是正在前台运行的 atomcode webui，或 IDE 的 daemon）。请先关闭它，或用 --port 换一个端口。"
        )
        .into(),
        Msg::WebuiReadLoginItemFailed => "读取现有的登录项失败，未做任何改动".into(),
        Msg::WebuiReadLegacyItemFailed => "读取早期版本的登录项失败，未做任何改动".into(),
        Msg::WebuiInstallFailed { note } => format!("WebUI 常驻服务安装失败。{note}").into(),
        Msg::WebuiNotListening { port, log } => format!(
            "WebUI 常驻服务没有在 127.0.0.1:{port} 上启动。日志：{log}"
        )
        .into(),
        Msg::WebuiInstalled { opened } => format!(
            "WebUI 已设为常驻服务（登录后自动运行，只能本机访问）。\n{opened}\n\
             以后运行 `atomcode webui` 会直接打开它；卸载：atomcode webui --uninstall-service"
        )
        .into(),
        Msg::WebuiStillRunning { dir, login_item } => {
            format!("WebUI 常驻服务仍在运行，没有删除 {dir}；登录项{login_item}").into()
        }
        Msg::WebuiLoginItemUnregistered => "已注销".into(),
        Msg::WebuiLoginItemNotUnregistered => "也未能注销".into(),
        Msg::WebuiCannotRemoveDir { dir } => {
            format!("常驻服务已注销，但无法删除 {dir}").into()
        }
        Msg::WebuiUnregisterFailed => {
            "已停止并删除 WebUI 常驻服务，但注销登录项失败".into()
        }
        Msg::WebuiUninstalled => "已卸载 WebUI 常驻服务。".into(),
        Msg::WebuiStateRegistered => "已注册".into(),
        Msg::WebuiStateMissing => "未注册".into(),
        Msg::WebuiStateUnknown { why } => format!("未知（{why}）").into(),
        Msg::WebuiStatusRunning { version, url } => {
            format!("运行中，版本 {version}，{url}").into()
        }
        Msg::WebuiVersionUnknown => "版本未知".into(),
        Msg::WebuiStatusNotRunning => "未运行".into(),
        Msg::WebuiStatusWithLegacyItem { registered } => format!(
            "{registered}（另有早期版本的登录项，重新安装或卸载时一并处理）"
        )
        .into(),
        Msg::WebuiStatusLegacyUnreadable { registered, error } => {
            format!("{registered}（早期版本的登录项读取失败：{error}）").into()
        }
        Msg::WebuiStatus {
            registered,
            port,
            running,
            binary,
            log,
        } => format!(
            "WebUI 常驻服务：{registered}\n端口 {port}：{running}\n程序：{binary}\n日志：{log}"
        )
        .into(),
        Msg::WebuiServiceLoopbackOnly => {
            "常驻服务只能绑定本机（127.0.0.1）；暴露到网络请用前台运行的 atomcode webui --host。"
                .into()
        }
        Msg::UninstallAborted { error } => {
            format!("atomcode uninstall: {error} 未做任何清理。").into()
        },
        Msg::CloudEnabled => "已启用华为云沙箱集成。请重启会话，并通过 mcp_search 发现工具（server: huaweicloud）。\n凭据不要进入聊天：在启动器环境中配置 HW_ACCESS_KEY/HW_SECRET_KEY，或使用上游 Devkit 的本地授权初始化。云端操作保留原生 MCP 审批。".into(),
        Msg::CloudDisabled => "已为新会话停用华为云。请重启会话或在 /mcp 中停用运行中的服务器。未删除任何云端资源。".into(),
        Msg::CloudDoctorChecksOk => "Node >=22.19：正常\nnpm：正常\n凭据：未检查（请在本地配置，切勿进入聊天）".into(),
        Msg::CloudDoctorBundledOk => "内置适配器与依赖：正常".into(),
        Msg::CloudNpmMissing => "缺少 npm；请安装 Node.js >=22.19 与 npm".into(),
        Msg::CloudNodeMissing => "缺少 Node.js；请安装 Node.js >=22.19 与 npm".into(),
        Msg::CloudNpmUnavailable => "npm 不可用；请修复本机的 Node.js 安装".into(),
        Msg::CloudNodeTooOld => "华为云要求 Node.js >=22.19；请更新本机的 Node.js 安装".into(),
        Msg::CloudDepsIncomplete => "华为云运行时依赖不完整；请删除集成缓存并重新运行 atomcode cloud enable".into(),
        Msg::CloudNpmRunFailed => "无法运行 npm；请安装 Node.js >=22.19 与 npm".into(),
        Msg::CloudDepsInstallFailed => "华为云依赖安装失败；请检查 npm 仓库/网络访问后重试。集成未启用。".into(),
        Msg::CloudNotEnabled => "华为云尚未启用。".into(),
        Msg::CloudDependencies { dependencies } => format!("本地依赖：{dependencies}").into(),
        Msg::CloudStatus { state, approval, bundled } => format!("华为云：{state}\n作用域：用户级；沙箱预览 + 诊断\n发现：沿用现有 MCP 搜索策略（默认开启）\n审批：{approval}\n内置上游：{bundled}").into(),
        Msg::CloudStateNotEnabled => "未启用".into(),
        Msg::CloudStateDisabled => "已停用".into(),
        Msg::CloudStateEnabled => "已开启".into(),
        Msg::CloudDepsReady => "就绪".into(),
        Msg::CloudDepsNotReady => "未就绪；在 MCP 中启用/重连后重试，或运行 atomcode cloud doctor".into(),
        Msg::CloudApprovalGranted => "存在用户配置的信任或自动审批授权".into(),
        Msg::CloudApprovalNone => "没有服务器信任或自动审批授权".into(),

        Msg::GitAuthRemembered => "口令已保存到系统密钥环。密钥已在当前 agent 中按请求的生命周期加载；未来的宿主会尝试自动加载。".into(),
        Msg::GitAuthLoaded { count } => format!("已将 {count} 个已注册 SSH 密钥加载进现有 agent。").into(),
        Msg::GitAuthAutoLoadFailed => "已登记的 SSH 密钥未能自动加载。请确认系统密钥环已解锁，再运行 /git-auth unlock 重试。".into(),
        Msg::GitAuthAgentUnidentified => "无法确认当前的 SSH agent 是系统自带的 OpenSSH agent，因此没有保存口令，也没有加载密钥。Linux 上暂不支持记住口令：请在终端运行 ssh-add <密钥路径>，再从同一终端启动 AtomCode。".into(),
        Msg::GitAuthForgotten => "已移除保存的口令并停用自动加载。已加载的密钥在从各 agent 移除或生命周期到期前仍可使用；如需立即吊销，请在外部移除此身份。".into(),
        Msg::GitAuthPassphrasePrompt => "SSH 密钥口令（隐藏输入）：".into(),
        Msg::GitAuthRememberTerminalOnly => "请在外部终端中自行运行 remember；口令绝不通过参数或管道 stdin 接收".into(),
        Msg::GitAuthSshAgent { agent } => format!("SSH agent：{agent}").into(),
        Msg::GitAuthRegistered { registered, pending_cleanup, missing, unavailable } => format!("已保存凭据的密钥 {registered} 个 · 待清理 {pending_cleanup} 个 · 凭据缺失 {missing} 个 · 无法检查 {unavailable} 个").into(),
        Msg::GitAuthSockInherited { inherited } => format!("SSH_AUTH_SOCK 已继承：{inherited}").into(),
        Msg::GitAuthCredHelper { helper } => format!("Git 凭据助手：{helper}").into(),
        Msg::GitAuthLocalOnly => "仅本地检查；远程认证与推送权限未验证。".into(),
        Msg::GitAuthHelperCaveat => "助手设置可能为空、被重置或只作用于其他远端；它的存在不能证明凭据可用。".into(),
        Msg::GitAuthUnattendedSsh => "对于无人值守的 SSH，请在启动 {brand} 之前，于外部终端把目标密钥加载进你的 agent。并确保 daemon/容器也能看到该 agent；需要确认的密钥可能仍需要人工介入。".into(),
        Msg::GitAuthHttpsAdvice => "对于 HTTPS，请在外部配置/解锁远端的凭据助手。切勿把密码或 token 放进聊天或命令参数。".into(),

        Msg::TelemetryTracked { events } => format!("已跟踪：{events} 个事件").into(),
        Msg::TelemetryDropped { mpsc, disk } => format!("已丢弃：{mpsc} mpsc，{disk} 磁盘").into(),
        Msg::TelemetryStatusEnabled => "遥测：已启用".into(),
        Msg::TelemetryStatusDisabled { reason } => format!("遥测：已停用（原因：{reason}）").into(),
        Msg::TelemetryStatusConfig { enabled, path } => format!("配置：enabled = {enabled}（{path}/config.toml）").into(),
        Msg::TelemetryStatusQueue { events, segments, kb } => format!("队列：{events} 条事件，{segments} 个段（{kb} KB）").into(),
        Msg::TelemetryStatusPartial { segments, kb } => format!("部分：{segments} 个段未就绪（{kb} KB）").into(),
        Msg::TelemetryStatusQueueEmpty => "队列：（空）".into(),
        Msg::TelemetryStatusEndpoint { endpoint } => format!("端点：{endpoint}").into(),
        Msg::TelemetryStatusSchema { version } => format!("数据格式版本：v{version}").into(),
        Msg::TelemetryStatusSent { segments, kb, last } => format!("已发送：{segments} 个段 / {kb} KB（最近：{last}）").into(),
        Msg::TelemetryEnabled => "遥测已启用。".into(),
        Msg::TelemetryDisabled => "遥测已停用。排队事件保留 7 天（可用 `telemetry clear` 清除）。".into(),
        Msg::TelemetryQueueEmpty => "（没有排队的事件）".into(),
        Msg::TelemetryQueueAlreadyEmpty => "（已经是空的）".into(),
        Msg::TelemetryClearedSkipped { removed, skipped } => format!("队列已清空（移除 {removed} 个文件，跳过 {skipped} 个活动文件）。").into(),
        Msg::TelemetryCleared { removed } => format!("队列已清空（移除 {removed} 个文件）。").into(),
        Msg::TelemetryNoLegacy => "（没有遗留遥测分段）".into(),
        Msg::TelemetryRecovered { recovered } => format!("已恢复 {recovered} 个遗留遥测分段。").into(),

        Msg::ReviewNoChanges => "没有可评审的变更。".into(),
        Msg::ReviewTrace { label, model } => format!("正在用 {model} 运行 {label} …").into(),
        Msg::ReviewTraceSummary { calls, profile } => format!("— 轨迹 — {calls} 次工具调用：{profile}").into(),
        Msg::ReviewIncomplete => "评审未完成——未收集到任何发现。".into(),
        Msg::ReviewClean => "没有发现——差异看起来是干净的。".into(),
        Msg::ReviewerSummary { text } => format!("\n— 评审者小结 —\n{text}").into(),

        Msg::GrapeDisconnected => "Grape 已断开连接。".into(),

        Msg::UninstallFound { count } => format!("\n发现 {count} 个正在运行的 atomcode 进程：").into(),
        Msg::UninstallKillPrompt => "终止它们并继续？[y/N]：".into(),
        Msg::UninstallKillFailed { pid, error } => format!("无法终止 pid {pid}：{error}").into(),
        Msg::UninstallKillFailedContinuing { pid, error } => format!("警告：无法终止 pid {pid}：{error}（继续——Unix 卸载不依赖它）").into(),
        Msg::UninstallDryRun => "演练模式——不会做任何更改。\n".into(),
        Msg::UninstallGroupBinaryLabel => "[组 1] 二进制 + PATH 修改".into(),
        Msg::UninstallGroupCredentialsLabel => "[组 2] 凭据与全局配置".into(),
        Msg::UninstallGroupStateLabel => "[组 3] 本地状态与扩展".into(),
        Msg::UninstallGroupRestLabel => "对话记录、文件历史、日志等其他数据".into(),
        Msg::UninstallGroupBinaryQ => "[组 1] 移除二进制和 PATH 修改？".into(),
        Msg::UninstallGroupCredentialsQ => "[组 2] 移除凭据和全局配置？".into(),
        Msg::UninstallGroupStateQ => "[组 3] 移除本地状态和扩展？".into(),
        Msg::UninstallWillRemove => "将移除".into(),
        Msg::UninstallKeep => "保留".into(),
        Msg::UninstallGroupDeclined => "已拒绝组 1；中止（移除数据时不能保留二进制）。".into(),
        Msg::UninstallBanner => "即将从你的系统中卸载 {brand}。\n".into(),
        Msg::UninstallNoTty => "atomcode uninstall：无 TTY 时拒绝以交互方式运行。\n请传入以下参数之一：--yes（使用默认值）、--purge（删除全部）、--keep-data（保留数据，仅移除二进制）、--dry-run。".into(),
        Msg::UninstallBinaryRequired => "atomcode uninstall：不移除二进制就无法卸载；已中止。".into(),
        Msg::UninstallAbortedProcesses => "已中止：运行中的进程未被终止。".into(),
        Msg::UninstallLockFailed { error } => format!("atomcode uninstall：{error}，未做任何清理。").into(),
        Msg::ReviewTokens { prompt, completion, cached } => format!("— tokens — 提示 {prompt} / 补全 {completion} / 缓存 {cached}").into(),
        Msg::TelemetryLastNever => "从未".into(),
        Msg::TelemetryLastSeconds { secs } => format!("{secs} 秒前").into(),
        Msg::TelemetryLastMinutes { mins } => format!("{mins} 分钟前").into(),
        Msg::TelemetryLastHours { hours } => format!("{hours} 小时前").into(),
        Msg::CloudNonRegularFile { path } => format!("拒绝处理非常规文件：{path}").into(),
        Msg::CloudReadFailed { path } => format!("读取 {path} 失败").into(),
        Msg::CloudMcpInvalidJson => "MCP 配置不是有效的 JSON；请先修复再启用华为云".into(),
        Msg::CloudMcpServerExists => "MCP 服务器 'huaweicloud' 已存在于你的配置中；请先显式重命名或移除，再启用内置集成".into(),
        Msg::CloudMissingParentDir => "缺少上级目录".into(),
        Msg::CloudPathNotUtf8 => "集成路径不是有效的 UTF-8".into(),
        Msg::CloudMcpChangedDuringPreinstall => "预安装期间 MCP 配置发生变化；下次启动时重试".into(),
        Msg::CloudDepsNotInstalled => "华为云依赖未安装；集成未启用".into(),
        Msg::CloudCacheNotDirectory => "集成缓存不是常规目录".into(),
        Msg::UninstallProceed { suffix } => format!("继续？{suffix}：").into(),
        Msg::UninstallSummaryHeader => "\n摘要：".into(),
        Msg::UninstallContinuePrompt => "\n继续？[y/N]：".into(),
        Msg::UninstallSummaryLine { action, count, label } => format!("  {action}：{count} 项（{label}）").into(),
        Msg::UninstallActionRemove => "删除".into(),
        Msg::UninstallActionKeep => "保留".into(),
        Msg::UninstallLabelBinary => "二进制 + PATH".into(),
        Msg::UninstallLabelCredentials => "凭据".into(),
        Msg::UninstallLabelState => "本地状态".into(),
        Msg::UninstallLabelRest => "对话记录、日志等其他数据".into(),
        Msg::UninstallRemoved => "已移除：".into(),
        Msg::UninstallKeptPurge => "保留（稍后可用 --purge 移除）：".into(),
        Msg::UninstallKeptOtherFolder => {
            "保留（数据目录不是默认名称，里面可能有别的文件，请确认后手动删除）：".into()
        }
        Msg::UninstallFailed => "失败：".into(),
        Msg::UninstallBackups => "备份：".into(),

        Msg::UntrustedHooksHeader => "未信任的插件 hooks（未加载）：".into(),
        Msg::UntrustedHooksInvalid { plugin, hash } => format!("  {plugin} — hooks 不兼容：{hash} · 修复脚本入口点或停用该插件").into(),
        Msg::UntrustedHooksLine { plugin, count, events } => format!("  {plugin} — {count} 个 hook [{events}] · 运行：atomcode plugin trust {plugin}").into(),
        Msg::UntrustedHooksUntrusted { name } => format!("不再信任来自 `{name}` 的 hooks。").into(),
        Msg::UninstallPurgeConflict => "atomcode uninstall：--purge 与 --keep-data 互斥".into(),
        Msg::ForkSessionIdentityMissing => "fork 已提交但缺少会话标识".into(),
        Msg::PluginHooksTrusted { hooks, name, events } => format!("已信任 `{name}` 的 {hooks} 个 hook（{events}）。").into(),
        Msg::PluginDshTrustRevoked { package } => format!("已撤销 `{package}` 的 DSH 信任。").into(),
        Msg::CloudCacheModified => "华为云集成缓存已被修改；请保留它并删除缓存目录后重试".into(),
        Msg::CloudSkillExists => "huaweicloud-preview skill 已存在且带有本地修改；请先保留或重命名再启用".into(),
        Msg::CloudMcpChangedDuringInstall => "安装期间 MCP 配置发生变化；请重新启用".into(),
        Msg::CloudSkillChanged => "安装期间华为云路由 skill 发生变化；请先保留再重试".into(),
        Msg::UninstallWebuiServiceFailed { error } => format!("atomcode uninstall：WebUI 常驻服务卸载失败，未做其他清理：{error}\n处理后重试，或先运行 atomcode webui --uninstall-service。").into(),
        Msg::ReviewCoverageTrace { calls, profile } => format!("— coverage 轨迹 — {calls} 次工具调用：{profile}").into(),
        Msg::CloudCacheDepsMissing => "华为云缓存依赖缺失；请在 MCP 中重新连接以重试安装".into(),
        Msg::PluginDshModelRevoked { package } => format!("已撤销 `{package}` 的会话模型访问。").into(),
        Msg::PluginDshModelAllowed { package } => format!("已允许受信任版本 `{package}` 的会话模型调用。").into(),
        Msg::TelemetryStatusDefaultTrue => "默认（true）".into(),
        Msg::DaemonSessionNotFound { id } => format!("会话 `{id}` 不存在").into(),
        Msg::DaemonListening { addr } => format!("AtomCode API 服务已启动：http://{addr}").into(),
        Msg::DaemonApiEndpoints => "\nAPI 端点：".into(),
        Msg::TelemetryTomlInvalid { path, error } => format!("`{path}` 不是有效的 TOML，为避免改写时丢失你的其他设置，不会重写它：{error}\n请修复语法错误（或把文件移开）后重试。").into(),
        Msg::ReviewStdinConflict { names } => format!("{names} 都在读 stdin；请为其中除一个之外的全部指定文件路径").into(),
        Msg::PluginDshTrusted { package, digest } => format!("已信任 DSH 包 `{package}` 用于本地 Node 执行 [{digest}]。").into(),
        Msg::ReviewDidNotComplete { why } => format!("评审未完成（{why}）：未收集到任何发现。").into(),
        Msg::ReviewEndedEarly { why, findings } => format!("警告：评审提前结束（{why}）；停止前已收集 {findings} 条发现。").into(),

        Msg::IdleTimeoutMinutes { minutes } => format!("空闲超时：{minutes} 分钟").into(),
        Msg::IdleTimeoutDisabled => "空闲超时：已停用".into(),
        Msg::ForkProjectionWarning => "副本已创建，但实时视图需要重新连接。请重新打开此会话。".into(),
        Msg::ForkUsage => "用法：/fork".into(),
        Msg::ForkSessionIdRequired => "fork 需要提供 session_id".into(),
        Msg::ForkBusy => "请先完成当前任务与待处理的交互，再执行 fork。".into(),
        Msg::ForkStaleBinding => "当前会话已变化。请在所选会话中重试 /fork。".into(),
        Msg::ForkRejected { reason } => format!("无法 fork 该会话：{reason}").into(),
        Msg::ForkUnavailable => "现在无法 fork 该会话。请重新打开后重试。".into(),
        Msg::ForkSessionNotFound => "未找到该会话".into(),

        // ── commands a person types: skills, /todo, /toolbox ──
        Msg::CmdSkillEmpty { name } => format!("`{name}` 展开后没有内容").into(),
        Msg::CmdSkillStarted { names } => format!("已按 {names} 开始").into(),
        Msg::CmdSkillNameMissing => "请指定要使用的 skill".into(),
        Msg::CmdSkillNotFound { name } => format!("没有名为 `{name}` 的 skill").into(),
        Msg::ListSeparator => "、".into(),
        Msg::CmdCatalogTodo => "计划清单：add 加一项，clear 清空".into(),
        Msg::CmdCatalogTodoUsage => "[add <任务>|clear|source [序号 [偏移]]]".into(),
        Msg::TodoUnknownWord { word } => format!("不认识 `{word}`，可用 `add <任务>`、`clear` 或 `source`").into(),
        Msg::TodoTurnRunning => "正在运行一个回合，等它结束再改计划".into(),
        Msg::TodoSavePending => "正在保存上一项会话修改，请稍后再改计划".into(),
        Msg::TodoAdded { task } => format!("已添加任务：{task}").into(),
        Msg::CmdCatalogSpec => "查看并固定任务规范的原文".into(),
        Msg::SpecUsage => "用法：/spec [list [之前的序号]|show <序号>|pin <序号>|unpin <序号>]".into(),
        Msg::SpecSelectFirst => "请先选择一条消息".into(),
        Msg::SpecSourceMissing => "原消息已缺失或被撤回，解除固定后即可恢复。".into(),
        Msg::SpecMessageMissing => "原消息已缺失或被撤回".into(),
        Msg::SpecMessageTooLong => "消息过长，无法核对原文，因此不能固定".into(),
        Msg::SpecBudgetExceeded { used, budget } => format!("超出任务规范的预算（{used} / {budget} UTF-8 字节，最多 8 条消息）。请解除另一条的固定，或缩短这一条。").into(),
        Msg::SpecTurnRunning => "请先停止正在运行的回合，再修改任务规范".into(),
        Msg::SpecSavePending => "正在保存上一项会话修改，请稍后再修改任务规范".into(),
        Msg::McpToolsWithdrawn => "MCP 工具已被撤下，请先重新加载能力".into(),
        Msg::McpReconnectFailed { server, error } => format!("MCP 服务器「{server}」重连失败：{error}").into(),
        Msg::McpToolsListTimedOut { server } => format!("MCP 服务器「{server}」列出工具超时").into(),
        Msg::CmdCatalogStopMember => "停止这个团队成员；它的记录会保留，并注明已被停止".into(),
        Msg::TeamNotAMember { session } => format!("{session} 已不在团队中").into(),
        Msg::TeamLeadGone { name } => format!("`{name}` 的主会话已经不在了").into(),
        Msg::TeamMemberStillStopping { name } => format!("`{name}` 还在停止，它的会话会保留。等它空闲后再试一次。").into(),
        Msg::TeamMemberBusyToCompact { name } => format!("`{name}` 正在忙，等它空闲后再压缩。").into(),
        Msg::TeamMemberStopped { name } => format!("已停止 `{name}`").into(),
        Msg::TeamBranchKept { branch } => format!("保留了它的分支 `{branch}`").into(),
        Msg::TeamWorktreeNotRemoved { error } => format!("没能删除它的工作树：{error}").into(),
        Msg::TeamWorktreeLeft => "没有可用的终端来删除它的工作树，已原样留下".into(),
        Msg::TeamMemberNotRestored { name, error } => format!("没能恢复团队成员 `{name}`：{error}").into(),
        Msg::TodoCleared => "计划清单已清空".into(),
        Msg::TodoNoPlan => "这段对话里还没有计划清单".into(),
        Msg::TodoSourceNone => "这份计划没有关联的原始指导。".into(),
        Msg::TodoSourceBatch { batch, seqs } => format!("第 {batch} 批计划的原始指导：{seqs}\n查看：/todo source <序号> [字符偏移]").into(),
        Msg::TodoSourceUsage => "用法：/todo source <序号> [字符偏移]".into(),
        Msg::TodoSourceNotLinked => "该指导不属于当前计划".into(),
        Msg::TodoSourcePage { seq, text } => format!("原始指导 #{seq}（历史参考，不是新指令）：\n{text}").into(),
        Msg::TodoSourceNext { seq, next } => format!("下一页：/todo source {seq} {next}").into(),
        Msg::CmdCatalogToolbox => "模型当前可用的工具；可在本次会话关闭或恢复其中一些".into(),
        Msg::CmdCatalogToolboxUsage => "[off|on <名字或 mcp__server__*>]".into(),
        Msg::ToolboxNeedsName { verb } => format!("`{verb}` 需要一个名字或模式，例如 `mcp__github__*`").into(),
        Msg::ToolboxNoneYet { pattern } => format!("现在没有名为 `{pattern}` 的工具。开关已记下，之后注册的同名工具也不会启用。").into(),
        Msg::ToolboxTurnedOff { names } => format!("已关闭：{names}").into(),
        Msg::ToolboxExcluded { pattern } => format!("`{pattern}` 由配置排除，不是本次会话关闭的；修改配置才能恢复").into(),
        Msg::ToolboxNotOff { pattern } => format!("没有名为 `{pattern}` 的已关闭工具").into(),
        Msg::ToolboxTurnedOn { names } => format!("已恢复：{names}").into(),
        Msg::ToolboxUnknownWord { word } => format!("不认识 `{word}`，可用 `off` 和 `on`").into(),
        Msg::ToolboxAvailable { count, names } => format!("可用（{count}）：{names}").into(),
        Msg::ToolboxHeldBack { count, names } => format!("本次会话已关闭（{count}）：{names} —— 用 `/toolbox on <名字>` 恢复").into(),
        Msg::ToolboxTurnedAway { count, names } => format!("配置排除（{count}）：{names} —— 修改配置才能恢复").into(),

        // ── a reply that was cut off, or went in circles ──
        Msg::ReasoningLoopRetry => "检测到推理复读，正在重新生成（1/1）...".into(),
        Msg::ReasoningLoopStopped => "模型一直在重复同样的思考，已停止。请换个说法，或用 /model 换模型。".into(),
        Msg::TeamMemberBudgetSpent => "这个团队成员的模型请求次数已用完，已停止。".into(),
        Msg::ReplyLoopStopped => "模型输出陷入重复，已停止本次生成；重复的部分没有保留。可以发送「继续」或换用其他模型。".into(),
        Msg::OutputLeftCutOff => "模型这次回复达到了长度上限，内容可能没写完。可以让它「继续」，会接着把剩下的部分补完。".into(),
        Msg::OutputOnlyReasoning => "模型这次只输出了思考，没有给出正文或工具调用，本轮已结束。".into(),
        Msg::OutputReasoningHitLimit => "模型思考已达到输出上限，尚未生成正文。可以调整输出预算或思考强度后重试。".into(),
        Msg::OutputHitLimitEmpty => "模型输出已达到长度上限，尚未生成正文或完整工具调用。可以调整输出预算后重试。".into(),
        Msg::OutputBudgetRefused { budget } => format!("服务商不接受把输出预算提高到 {budget}，已退回原预算重发").into(),
        Msg::OutputResuming { what, attempt, limit } => format!("{what}（连续恢复第 {attempt}/{limit} 次）").into(),
        Msg::OutputResumeRaised { budget } => format!("模型思考达到输出上限，正在把输出预算提高到 {budget} 后继续").into(),
        Msg::OutputResumeAnswerless => "模型思考后没有给出正文，正在请它直接推进任务".into(),
        Msg::OutputResumeReasoningLimit => "模型思考达到输出上限，正在请求直接推进任务".into(),
        Msg::OutputResumeEmptyLimit => "输出达到上限，尚无正文或完整工具调用，正在请求直接推进任务".into(),
        Msg::OutputResumeCutOff => "输出被截断，正在请模型接着写".into(),

        // ── /goal, /loop, /queue, /policy ──
        Msg::GoalNeedsCondition => "请写明目标条件：达成什么才算完成。".into(),
        Msg::GoalCommandHelp => "/goal <要达成的条件> —— 自动执行，直到条件成立。\n/goal stop（或 off/clear/cancel/reset/none）—— 结束。\n/goal pause —— 先搁置，发送下一条消息即可继续。\n/goal recheck —— 只重新评估已完成的工作。\n/goal report —— 查看运行报告。\n/goal questions —— 查看待答问题。\n/goal answer <ID> <回答> —— 回复待答问题。\n状态行会一直显示进行到第几轮。".into(),
        Msg::GoalStatusHint => "状态行会一直显示进行到第几轮。结束用 `/goal stop`。".into(),
        Msg::GoalStopped => "目标已停止。".into(),
        Msg::GoalRechecking => "正在仅重新评估，不会重跑主任务。".into(),
        Msg::GoalNoQuestions => "没有待答问题。".into(),
        Msg::GoalQuestionUnreadable => "问题内容不可用，请查看会话记录。".into(),
        Msg::GoalQuestion { id, body } => format!("{id}：{body}\n/goal answer {id} <回答>").into(),
        Msg::GoalAnswerUsage => "用法：/goal answer <问题 ID> <回答>".into(),
        Msg::GoalQuestionIdInvalid => "问题 ID 无效".into(),
        Msg::GoalAnswerEmpty => "回答不能为空".into(),
        Msg::GoalAnswerSent => "回答已交给原会话继续处理。".into(),
        Msg::GoalQuestionNotHere => "这不是当前会话的待答问题。".into(),
        Msg::GoalSetAside => "目标已搁置，之后可以接着做。".into(),
        Msg::GoalRecheckOnly => "仅重新评估已完成的工作".into(),
        Msg::GoalRestoredPaused => "目标已恢复并暂停；先核对工作进度，再发送消息继续；已完成主工作可用 /goal recheck 仅重评估。".into(),
        Msg::GoalRestoredTimeSpent => "恢复的目标已达到原时间上限；明确续接后才会获得新预算。".into(),
        Msg::GoalRestoredRoundsSpent => "恢复的目标已达到原轮数上限；明确续接后才会获得新预算。".into(),
        Msg::GoalRoundsSpentOf { max } => format!("已达到 {max} 轮上限 · 发送消息即可继续").into(),
        Msg::GoalRoundsSpent => "已达到轮数上限 · 发送消息即可继续".into(),
        Msg::GoalTimeSpent => "已达到时间上限 · 发送消息即可继续".into(),
        Msg::GoalStoppedFor { why } => format!("已停止（{why}）· 发送消息即可继续").into(),
        Msg::GoalRecheckNotMet { verdict } => format!("仅重评估：目标尚未达成。{verdict}。核对后发送消息继续主任务。").into(),
        Msg::GoalNoReport => "当前会话没有目标运行报告。".into(),
        Msg::GoalNothingToRecheck => "没有可重新评估的已完成工作；请先核对并继续主任务。".into(),
        Msg::GoalAwaitingAnswers => "等待用户回答待答问题；本轮没有独立工具工作，自动续跑已暂停。用 /goal questions 查看并回复。".into(),
        Msg::GoalQuestionsFull => "没有回答的问题太多，这次的提问没有保留。请用 /goal questions 查看并回答。".into(),
        Msg::GoalQuestionKept { id } => format!("问题已保留，目标先做不受影响的部分。用 /goal answer {id} <回答> 回复。").into(),
        Msg::GoalKeptOnExit => "AtomCode 已退出。重新打开会话并发送消息，目标会继续。".into(),
        Msg::GoalCheckpointUnavailable { error } => format!("目标检查点不可用，自动续接已停止：{error}").into(),
        Msg::GoalRestoreUnavailable { error } => format!("目标没能恢复，需要的话用 /goal 重新设定。详情：{error}").into(),
        Msg::GoalCheckpointNotSaved { error } => format!("目标进度没有保存成功。请检查磁盘空间和权限。详情：{error}").into(),
        Msg::GoalCheckpointNotSavedOnLeave { error } => format!("离开会话时目标检查点未保存：{error}").into(),
        Msg::GoalCheckpointMismatch => "目标检查点版本或会话标识不匹配；未恢复，也不会覆盖它。".into(),
        Msg::GoalReport { condition, phase, running, rounds, elapsed_secs, tool_calls, tokens, recoveries, evaluations, waiting_secs, reason, recheck } => {
            let running = if running { "（运行中）" } else { "" };
            let next = if recheck {
                "可用 /goal recheck 仅重新评估，不执行主任务。"
            } else {
                "续接前请核对未确认完成的操作。"
            };
            format!("目标：{condition}\n状态：{phase}{running}\n回合：{rounds} · 累计经过 {elapsed_secs} 秒\n工具调用：{tool_calls} · tokens：{tokens}\n主任务恢复：{recoveries} 次 · 评估：{evaluations} 次 · 已观测等待：{waiting_secs} 秒\n原因：{reason}\n{next}统计来自已保存检查点，中断前未保存的统计可能未计入。").into()
        },
        Msg::GoalReportNoReason => "无".into(),
        Msg::LoopNeedsPrompt => "请写明每轮要做什么。".into(),
        Msg::LoopCommandHelp => "/loop <每轮要做的事> —— 反复执行，直到你停止它；\n    下一轮什么时候开始由模型自己安排（schedule_wakeup）。\n/loop 5m <每轮要做的事> —— 改成固定间隔（30s / 5m / 1h，10 秒到一天）。\n/loop stop（或 off/clear/cancel/reset/none）—— 结束。\n状态行会一直显示进行到第几轮。重启后不会恢复。".into(),
        Msg::LoopStatusHint => "状态行会一直显示进行到第几轮。结束用 `/loop stop`。".into(),
        Msg::LoopEndedByPerson => "循环已停止。".into(),
        Msg::LoopIntervalOnly { word } => format!("`{word}` 是间隔，还需要写明每轮做什么。").into(),
        Msg::LoopNotItself => "`/loop` 不能循环它自己。".into(),
        Msg::LoopStartedEach { prompt } => format!("每轮都做：{prompt}").into(),
        Msg::LoopStartedEvery { every, prompt } => format!("每 {every} 做一次：{prompt}").into(),
        Msg::SpanHours { n } => format!("{n} 小时").into(),
        Msg::SpanMinutes { n } => format!("{n} 分钟").into(),
        Msg::SpanSeconds { n } => format!("{n} 秒").into(),
        Msg::QueueNeedsText => "请写上要排队的内容。".into(),
        Msg::QueueAdded => "已排队，下一轮先说这个。".into(),
        Msg::PolicyNothingPending => "现在没有等你决定的策略边界。".into(),
        Msg::PolicyGoingOn { word } => format!("已按 `{word}` 继续。").into(),
        Msg::PolicyChoices { choices } => format!("可选操作：{choices}").into(),
        Msg::PolicyNotAChoice { word, choices } => format!("`{word}` 不是这次可选的操作，可选：{choices}").into(),

        // ── /worktree ──
        Msg::WorktreeNeedsName { command } => format!("请写上名字，例如 `/worktree {command} 试一下`").into(),
        Msg::WorktreeEntered { name, path } => format!("已进入 worktree `{name}`：{path}").into(),
        Msg::WorktreeNone => "这个仓库没有 worktree".into(),
        Msg::WorktreeHere => " ← 当前".into(),
        Msg::WorktreeUnknown { name } => format!("git 没有 `{name}` 这个 worktree；用 `/worktree list` 查看").into(),
        Msg::WorktreeRemoved { name } => format!("已清理 worktree `{name}`").into(),
        Msg::WorktreeRemovedBackIn { name, path } => format!("已清理 worktree `{name}`，并回到 {path}").into(),
        Msg::WorktreeNotRemoved { name, error } => format!("无法清理 `{name}`：{error}").into(),
        Msg::WorktreeNoMainCheckout => "git 没有给出主检出的位置".into(),
        Msg::WorktreeBadName { name } => format!("`{name}` 不能作为 worktree 的名字：不能包含路径分隔符，也不能以 `-` 或 `.` 开头").into(),
        Msg::WorktreeOtherBranch { path, branch, name } => format!("{path} 当前检出的是分支 `{branch}`，不是 `{name}`。用 `/worktree {branch}` 进入，或者换个名字新建").into(),
        Msg::WorktreeDetached { path } => format!("{path} 当前不在任何分支上（可能正在 rebase 或 bisect）。请先在那里处理完，或者换个名字新建").into(),
        Msg::WorktreeLeftoverStuck { path, error } => format!("{path} 是上次遗留的目录，但无法挪开：{error}").into(),
        Msg::WorktreeGitRefused { error } => format!("git 拒绝了：{error}").into(),
        Msg::WorktreeNotListed { name, path } => format!("git 报告已创建，但 `git worktree list` 里没有 `{name}`：{path}").into(),
        Msg::WorktreeGitFailed { error } => format!("无法启动 git：{error}").into(),

        // ── follow-ups, recovery and model switches ──
        Msg::FollowUpTitle => "一次性后续任务".into(),
        Msg::FollowUpLaunched { id, state } => format!("后续任务 {id}：{state}").into(),
        Msg::FollowUpCleared => "你发送了新消息，后续任务已取消。".into(),
        Msg::FollowUpSkipped => "后续任务没有执行，因为这一轮没有全部完成。".into(),
        Msg::FollowUpUnconfirmed { id, error } => format!("不确定后续任务有没有启动，请在历史里查看 {id}。详情：{error}").into(),
        Msg::ModelWindowExceeded { percent } => format!("对话超出了新模型的上下文（约 {percent}%），下次发送前会先总结较早的内容。").into(),
        Msg::SessionKeepsNoSnapshots => "这个会话不做工作区快照".into(),

        // ── what the model provider answered, or did not ──
        Msg::ProviderApiKeyRejected => "API key 未授权或已失效".into(),
        Msg::ProviderBalanceEmpty => "账户余额不足".into(),
        Msg::ProviderCodingPlanMissing => "CodingPlan 未领取或已失效（HTTP 403）。请运行 /login 重新登录并领取 CodingPlan。".into(),
        Msg::ProviderHttpHeadline { headline, code, detail } => {
            let detail = if detail.is_empty() { String::new() } else { format!("：{detail}") };
            format!("{headline}（HTTP {code}）{detail}").into()
        },
        Msg::ProviderHeadersLate { waited } => format!("等待模型服务响应头超过 {waited}").into(),
        Msg::ProviderHeadersBudgetSpent { waited } => format!("等待模型服务响应头超时：连接与重试累计等待已达到 {waited}，请稍后重试").into(),
        Msg::ProviderToolArgsTooLarge => "模型一次要写的内容太大，已停止，没有执行。请让它分几步做。".into(),
        Msg::ProviderToolDeltasTooMany => "模型的工具调用不正常，已停止，没有执行。请重试，或用 /model 换模型。".into(),
        Msg::ProviderOutputFiltered => "服务商的内容过滤中断了这次回复。请换个说法，或用 /model 换模型。".into(),
        Msg::ProviderFinishUnknown => "回复可能不完整：模型服务没有确认已经说完。可以发送「继续」。".into(),
        Msg::ProviderStreamEndedEarly { missing } => format!("回复没有传完就断了。发送「继续」接着往下。详情：缺少 {missing}").into(),
        Msg::ProviderNeedsResponses { model } => format!("{model} 调用工具需要 OpenAI Responses，请将连接协议改为 openai-responses。").into(),
        Msg::ProviderEffortUnsupported => "当前模型不支持推理强度参数，本会话已自动禁用，请重新发送。".into(),
        Msg::ProviderBodyTooLarge { actual, limit } => format!("内容太大，这次请求没有发出（{actual} 字节，上限 {limit}）。请用 /compact 压缩对话，或减少附件。").into(),
        Msg::ProviderConnectionDropped => "网络断开，回复没有传完。发送「继续」接着往下。".into(),
        Msg::ProviderConnectionDroppedAfter { attempts } => format!("网络断开，重连 {attempts} 次仍没有成功。请检查网络，再发送「继续」。").into(),
        Msg::ProviderReplyInterrupted => "回复中断，已收到的部分还在。发送「继续」接着往下。".into(),
        Msg::ProviderTlsNotClosed => "加密连接没有正常关闭，请检查网络、代理或服务端。".into(),
        Msg::ProviderConnectionReset => "此错误常见于公司网络或代理环境，请检查代理、VPN 或防火墙设置后重试。".into(),
        Msg::ProviderErrorDetail { detail } => format!("详情：{detail}").into(),
        Msg::ProviderProxyAt { address } => format!("代理 {address}").into(),
        Msg::ProviderProxyConfigured => "配置的代理".into(),
        Msg::ProviderProxyUnreachable { proxy } => format!("无法连接到{proxy}（代理可能未运行或地址不可达）。若你不需要代理，请运行 /proxy 并选择 no_proxy（不使用代理）后重试。").into(),
        Msg::ProviderModelProxyUnreachable { address } => format!("无法通过模型代理 {address} 连接模型服务。请在 /config 中检查「模型代理地址」。").into(),

        // ── workspace, plugins and sessions ──
        Msg::BashOutsideWorkspace => "此命令会读写工作区外 — 需要单独确认。".into(),
        Msg::BashSensitivePath => "此命令触及敏感路径 — 每次都需确认（不会记住）。".into(),
        Msg::BashTargetUnknown => "此命令目标无法确定是否在工作区内 — 仍需单独确认。".into(),
        Msg::ParallelEditStarted { count } => format!("并行编辑 {count} 个文件（子代理）").into(),
        Msg::PluginCloneFailed { reason, detail } => format!("克隆失败：{reason}\n原始错误：{detail}").into(),
        Msg::PluginUpdateFailed { reason, detail } => format!("更新失败：{reason}\n原始错误：{detail}").into(),
        Msg::PluginRepoNeedsAuth => "该仓库需要认证（私有仓库）。请改用 SSH 地址（git@…）或先用 git 配置好凭据后重试。".into(),
        Msg::PluginRepoLoginExpired => "登录已过期或凭据无效，请运行 /login 重新登录后重试。".into(),
        Msg::PluginRepoNeedsLogin => "该私有仓库需要认证。请先 /login 登录（gitcode.com / atomgit.com 登录后可自动使用凭据），或改用 SSH 地址（git@…）。".into(),
        Msg::PluginRepoNoAccess => "使用已登录凭据仍无法访问该私有仓库（可能无权限或登录已过期，可 /login 重新登录后重试）。".into(),
        Msg::PluginGitSaidNothing => "git 未返回错误详情".into(),
        Msg::SessionRecovered => "上次没有正常结束，已保存的内容都在，发送「继续」接着做。".into(),
        Msg::SessionStoppedUnfinished => "AtomCode 在这一轮完成前就退出了。".into(),
        Msg::SessionRecoveredUnknown { names, more } => {
            let more = if more { "等" } else { "" };
            format!("这些操作不确定有没有执行完，继续前请先核对：{names}{more}。").into()
        }
        Msg::SnapshotUnavailableNow => "工作区快照现在取不到".into(),
        Msg::SnapshotNone => "这个会话没有工作区快照".into(),
        Msg::SnapshotUntouched => "这个会话还没有动过工作区".into(),

        // ── /git-auth ──
        Msg::GitAuthPathInvalid => "密钥路径格式不正确；口令只能在专用隐藏输入框中填写。".into(),
        Msg::GitAuthPathMissing => "请输入密钥文件路径，勿在命令参数中输入口令。".into(),
        Msg::GitAuthNoHome => "无法确定用户主目录".into(),
        Msg::GitAuthNoKeys => "未发现密钥。可输入 /git-auth remember 后跟密钥文件路径；口令将另开隐藏输入框。".into(),
        Msg::GitAuthMenuTitle => "Git SSH 认证".into(),
        Msg::GitAuthMenuNote => "口令仅存系统凭据库。登记状态不代表密钥仍在 agent 中或远端允许 push。".into(),
        Msg::GitAuthMenuBusyNote => "操作进行中。取消或关闭后，已加载的 agent 密钥仍可能有效。".into(),
        Msg::GitAuthRowKeys => "选择 SSH 密钥并记住口令".into(),
        Msg::GitAuthRowKeysAbout => "隐藏输入；默认遵循系统 agent 生命周期".into(),
        Msg::GitAuthRowUnlock => "加载已登记的密钥".into(),
        Msg::GitAuthRowUnlockAbout => "需要已解锁的系统凭据库和可用 agent".into(),
        Msg::GitAuthRowStatus => "检查本地认证状态".into(),
        Msg::GitAuthRowStatusAbout => "不联网，不验证 push 权限".into(),
        Msg::GitAuthRowCancel => "请求取消当前操作".into(),
        Msg::GitAuthKeyLoadsFor { minutes } => format!("自动加载已启用 · 请求有效期 {minutes} 分钟").into(),
        Msg::GitAuthKeyLoads => "自动加载已启用 · 遵循系统 agent 生命周期".into(),
        Msg::GitAuthKeyMissing => "已保存的口令缺失，请移除登记后重新登记".into(),
        Msg::GitAuthKeyUnavailable => "暂时无法检查口令，请检查系统凭据库后重试".into(),
        Msg::GitAuthKeyOff => "保存/清理未完成 · 自动加载已禁用".into(),
        Msg::CmdCatalogGitAuth => "管理 SSH 认证，口令使用专用隐藏输入".into(),
        Msg::CmdCatalogGitAuthUsage => "[keys|remember <路径>|unlock|status|forget <路径>|cancel]".into(),
        Msg::GitAuthCancelAsked => "已请求取消。系统调用可能仍在结束，操作也可能已提交；请稍后查看状态。已加载密钥不会自动撤销。".into(),
        Msg::GitAuthNothingRunning => "当前没有认证操作。".into(),
        Msg::GitAuthRegistryUnreadable { error } => format!("认证登记读取失败：{error}").into(),
        Msg::GitAuthPickKeyTitle => "选择 SSH 私钥".into(),
        Msg::GitAuthPickKeyNote => "仅列出有同名 .pub 的私钥路径，不读取私钥内容。选择后在隐藏输入框填写口令；Esc 取消。".into(),
        Msg::GitAuthUsePanel => "使用 /git-auth 打开认证面板；不要把口令写在命令中。".into(),
        Msg::GitAuthLifetimeTitle => "选择密钥加载有效期".into(),
        Msg::GitAuthLifetimeAgent => "遵循系统 agent 生命周期（默认）".into(),
        Msg::GitAuthLifetimeNote => "有效期只限制 agent 中加载的密钥；保存的口令保留到主动忘记。默认不附加 {brand} 时间限制，可能持续到 agent 退出或手动移除。".into(),
        Msg::GitAuthKeyTitle => "SSH 密钥操作".into(),
        Msg::GitAuthKeyForget => "忘记口令 / 清理登记记录".into(),
        Msg::GitAuthForgetTitle => "确认忘记此密钥的口令？".into(),
        Msg::GitAuthForgetYes => "确认忘记保存的口令".into(),
        Msg::GitAuthBack => "返回 /git-auth".into(),
        Msg::GitAuthForgetNote => "将禁用自动加载并删除保存的口令；不会删除私钥，也不会移除 agent 中已加载的身份。".into(),
        Msg::GitAuthNoScreen => "当前没有可用界面".into(),
        Msg::GitAuthNoHiddenInput => "安全输入不可用".into(),
        Msg::GitAuthBusy => "已有认证操作进行中；可使用 /git-auth cancel 请求取消。".into(),
        Msg::GitAuthAskPassphrase { key } => format!("保存 SSH 口令（Esc 取消）：{key}").into(),
        Msg::GitAuthNotEntered => "已取消输入或安全输入正忙；未保存口令".into(),
        Msg::GitAuthCancelled => "已取消".into(),
        Msg::GitAuthTaskLost => "认证任务未正常结束；请检查登记与待清理状态".into(),
        Msg::GitAuthFailed { error } => format!("Git 认证：{error}").into(),

        // ── /grape and `atomcode grape` ──
        Msg::CmdCatalogGrape => "连接 Grape 云端，查询账号与授权状态".into(),
        Msg::GrapeUsage => "用法：/grape [connect [HTTPS 地址]|status|disconnect|cancel|help]".into(),
        Msg::GrapeHelp { app } => format!("/grape：连接官方云端或查看已连接账号\n/grape connect [HTTPS 地址]：授权连接\n/grape status：本地状态\n/grape disconnect：撤销授权\n/grape cancel：取消等待\n云端内测申请：{app}（GitCode 登录）").into(),
        Msg::GrapeCancelAsked => "已请求取消 Grape 授权，正在结束当前请求。".into(),
        Msg::GrapeNothingRunning => "当前没有 Grape 操作。".into(),
        Msg::GrapeBusy => "Grape 操作正在进行；使用 /grape cancel 取消授权等待。".into(),
        Msg::GrapeFailed { error } => format!("Grape：{error}").into(),
        Msg::GrapeStatusConnected { account, server } => format!("Grape 已连接：{account}\n服务：{server}\n此为本地连接状态，未检查远端健康。\natomcode grape disconnect 断开连接").into(),
        Msg::GrapeStatusNotConnected { app } => format!("Grape 尚未连接。使用 atomcode grape connect 连接支持授权的服务。\n内测阶段：请先在 {app} 使用 GitCode 登录并申请内测资格。").into(),
        Msg::GrapeAuthorize { code, url } => format!("Grape 授权码：{code}\n{url}\n请使用 GitCode 登录并核对授权码。连接不会自动派发任务。\n云端处于内测阶段；若需申请资格，请先取消此次等待，获批后重新连接。在终端按 Ctrl+C 取消等待。").into(),
        Msg::GrapeOpenByHand => "请在浏览器打开上方地址继续。".into(),
        Msg::GrapeNewKeyLeft => "新凭据保存失败，远端撤销也未确认；请在 Grape 中撤销新建的 {brand} 凭据。".into(),
        Msg::GrapeOldKeyLeft => "新连接已保存；旧凭据撤销未确认，请在 Grape 的 API Key 管理中撤销旧的 {brand} 凭据。".into(),
        Msg::GrapeConnected { account, server } => format!("Grape 已连接：{account}\n服务：{server}\n现在可以查询项目、检索知识和交办已有 Issue。").into(),
        Msg::GrapeOffline => "离线模式已开启；Grape 授权需要联网".into(),
        Msg::GrapeOtherService => "已连接另一个 Grape 服务。请先断开，再连接新的服务。".into(),
        Msg::GrapeCancelledUnchanged => "已取消 Grape 授权；原有连接不变".into(),
        Msg::GrapeCancelledKeyLeft => "已取消 Grape 授权；原有连接不变。新凭据未能撤销，请在 Grape 中手动撤销。".into(),
        Msg::GrapeExpired => "Grape 授权已过期；原有连接不变".into(),

        // ── the web page server ──
        Msg::DaemonRemoteNoAuthRefused { bound, env } => format!("拒绝启动：--no-auth（未鉴权）加上绑定到非本机地址（{bound}）会把完整的 agent 控制、文件系统和配置（含 API key）接口暴露给任何能访问该端口的人（如共享集群里的其他 Pod），属跨租户 RCE 风险。请任选其一：1）去掉 --no-auth，改用 token 鉴权（推荐）；2）绑定回 127.0.0.1；3）若确有网络隔离（K8s NetworkPolicy、私网），设置 {env}=1 显式放行。").into(),
        Msg::DaemonPortTaken { addr, port, marker, error } => format!("Fatal：端口 {addr} 已被占用，daemon 未能启动。\n很可能是 JetBrains/VS Code 插件的 daemon 已占用该端口（常驻 13456）。\n处理：改用其它端口 `--port <PORT>`（并让客户端或飞书 daemonBaseUrl 指向同一端口），\n或退出占用 {port} 的程序后重试。\n提示：若用 `&` 后台启动，这行报错容易被忽略；请确认 `{marker}` 是否真的生成，以判断 daemon 是否启动成功。\n（底层错误：{error}）").into(),
        Msg::DaemonBindFailed { addr, error } => format!("绑定 {addr} 失败（{error}）").into(),
        Msg::WebuiPortHintWindows => "端口可能已被占用或由 Windows 保留（例如 Docker、Hyper-V、WSL2）。可用 `/webui --port 20000` 或 `atomcode webui --port 20000` 换端口，也可指定 `--port 0` 让系统分配。".into(),
        Msg::WebuiPortHint => "可用 `/webui --port 20000` 或 `atomcode webui --port 20000` 换端口，也可指定 `--port 0` 让系统分配。".into(),
        Msg::WebuiAlreadyAt { running, wanted } => format!("WebUI 已在 {running} 运行。请先执行 `/webui stop`，再启动以使用配置地址 {wanted}。").into(),
        Msg::WebuiBindFailed { addr, error } => format!("WebUI 启动失败：从 {addr} 起的端口绑定失败（{error}）").into(),
        Msg::WebuiStartedNoBrowser { url } => format!("WebUI 已启动（未自动打开浏览器）：{url}").into(),
        Msg::WebuiOpenedInBrowser { url } => format!("已在浏览器打开 WebUI：{url}").into(),
        Msg::WebuiOpenByHand { url } => format!("请手动在浏览器打开：{url}").into(),
        Msg::WebuiBoundElsewhere { bound, wanted } => format!("（WebUI 已在运行，绑定 {bound}；如需改绑 {wanted}，请先 /webui stop 再重试）").into(),
        Msg::WebuiLocalFallback { url } => format!("本机备用：{url}").into(),
        Msg::WebuiLanWarning => "⚠️ 主地址为局域网 IP，仅同一网络内的设备可访问；公网访问请用隧道（如 cloudflared 或 Tailscale）。无 TLS，凡能访问者凭 token 即可进入。".into(),
        Msg::WebuiExposedWarning => "⚠️ 已绑定非回环地址：凡能访问该地址者凭此 token 即可进入，请仅在可信网络使用（无 TLS）。".into(),
        Msg::WebuiStopped => "已停止 WebUI 服务".into(),
        Msg::WebuiNotRunning => "WebUI 服务未在运行".into(),
        Msg::WebuiRelayNotHere => "不能从这个页面开启中继".into(),
        Msg::ChatModeSwitchFailed { error } => format!("切换模式失败：{error}").into(),
        Msg::ChatSubmitFailed { error } => format!("发送用户消息失败：{error}").into(),
        Msg::PackageSourceInvalid => "市场源地址无效".into(),
        Msg::PackageSourceIsGit => "这是 Git 克隆地址。请填写能直接读取 market.json 的目录地址。".into(),
        Msg::PackageSourceNotHttps { location } => format!("市场源必须是 https：{location}（摘要与包体同路传输；自建源要用明文，请在 config.toml 的 [market] 里写 allow_http = true）").into(),
        Msg::PackageIndexUnreadable { error } => format!("market.json 解析失败：{error}").into(),
        Msg::PackageSourceUnset { config, env } => format!("在 {config} 的 [market] base 里填插件仓库地址，或设置环境变量 {env}").into(),
        Msg::PackageSourceNotSaved => "无法安全更新 config.toml 中的 [market] base，请检查配置文件。".into(),

        // ── texts that branched on the language where they were used ──
        Msg::RuntimeJobsInTheWay { jobs } => format!("后台命令还没结束：{jobs}。等它结束，或让 {{brand}} 停掉它，然后再试。").into(),
        Msg::RuntimeNothingToStop { controller } => format!("没有正在进行的 /{controller}，没有停止任何任务。要停止当前任务请按 Esc。").into(),
        Msg::GoalPausedByReload => "会话已重新加载，目标已暂停；发送消息即可继续。".into(),
        Msg::LoopRoundRetry { secs, failed, limit } => format!("这一轮因模型服务出错没有跑完，{secs} 秒后再试（{failed}/{limit}）").into(),
        Msg::LoopStoppedByProvider => "循环已停止：模型服务出错，这一轮没有跑完。处理后用 /loop 重新开始。".into(),
        Msg::InitReading => "正在读取这个仓库，准备写它的说明文件。".into(),
        Msg::WorklogUsage => "用法：/worklog [日期]（默认今天；支持 today / yesterday / 8/27 / 2026-08-27）".into(),
        Msg::WorklogAsked => "已把那天的工作复盘放进对话。".into(),

        // ── reviews, sign-in pages and account errors ──
        Msg::ReviewTitle { scope, depth } => format!("代码审查 · {scope} · {depth}").into(),
        Msg::ReviewDepthDefault => "默认".into(),
        Msg::ReviewScopeStaged => "暂存区".into(),
        Msg::ReviewScopeRange => "提交范围".into(),
        Msg::ReviewScopeWorktree => "工作区改动".into(),
        Msg::OpenRouterSignedIn => "已接入 OpenRouter，可关闭此页返回终端。".into(),
        Msg::OpenRouterWaiting => "等待授权中，请稍候…".into(),
        Msg::OpenRouterHttpFailed { endpoint, status } => format!("OpenRouter {endpoint} 返回 HTTP {status}").into(),
        Msg::CodingPlanEndpointDown { status, path } => format!("HTTP {status}：接口暂不可用（{path}）").into(),
        Msg::CodingPlanWindowUsed { percent } => format!("当前时间窗口用量约 {percent}%").into(),
        Msg::ConfigNoLegacyProvider { id } => format!("配置里没有 [providers.{id}]").into(),
        // ── errors and notices of the command line ──
        Msg::CliSshAutomaticKeyLoadingFailedRun => {
            "自动加载 SSH 密钥失败。请在外部终端运行 `atomcode git-auth unlock` 查明原因；这次没有询问密码，也没有重试。".into()
        }
        Msg::CliAtomcodeErrorImageAppliesMainHeadless => {
            "AtomCode 错误：--image 只用于无界面模式的主编码 agent".into()
        }
        Msg::CliAtomcodeError { error } => format!("AtomCode 错误：{error}").into(),
        Msg::CliUpgrading { version } => format!("✓ 正在升级到 {version}...").into(),
        Msg::CliUpgradeAppliedReExecFailedNew { error } => {
            format!("升级已完成，但未能自动重启（{error}）。下次启动时使用新版本。").into()
        }
        Msg::CliNotePendingUpgradeAppliedContinuingCurrent { error } => {
            format!("提示：下载好的升级未能应用（{error}），继续使用当前版本。").into()
        }
        Msg::CliAtomcodeCrashed { info } => format!("\nAtomCode 崩溃了：{info}").into(),
        Msg::CliAt { file, line, column } => format!("  位置 {file}:{line}:{column}").into(),
        Msg::CliPleaseReportHttpsAtomgitComAtomgit => {
            "\n请到这里反馈：https://atomgit.com/atomgit_atomcode/atomcode/issues".into()
        }
        Msg::CliAtomcodeError2 { error } => format!("\nAtomCode 错误：{error}").into(),
        Msg::CliSeedInitialized { config_path, src } => {
            format!("[seed] 已用 {src} 生成 {config_path}").into()
        }
        Msg::CliWarningSeedConfigIgnoredValidConfig { error } => {
            format!("警告：--seed-config 已忽略（不是有效的配置）：{error}").into()
        }
        Msg::CliWarningSeedConfigNotApplied { error } => {
            format!("警告：--seed-config 未能应用：{error}").into()
        }
        Msg::CliFailedInspectConfigFile { config_path } => format!("无法检查配置文件：{config_path}").into(),
        Msg::CliConfigFileNotFound { config_path } => format!("找不到配置文件：{config_path}").into(),
        Msg::CliCodingplanAuthenticationUnavailableBuild => "此版本不支持 CodingPlan 登录".into(),
        Msg::CliRootPromptFollowUpFlagsApply => "顶层的提示词与后续任务参数只用于主编码 agent；子命令请使用它自己的参数".into(),
        Msg::CliStoreAbsoluteSchedulesFollowupsDirectory => {
            "--store 必须是 schedules 或 followups 目录的绝对路径".into()
        }
        Msg::CliScheduleStoreNoProductDirectory => "定时任务目录不在产品目录之下".into(),
        Msg::CliCompositionConsistentEveryDeclaredRoleMatches => "组成一致：声明的每个角色都与运行中的结构相符".into(),
        Msg::CliNoDefectsNoteSAbove { findings } => format!("\n没有缺陷；以上有 {findings} 条说明").into(),
        Msg::CliProbeTerminalAsksTerminalItselfOutput => {
            "--probe-terminal 要直接询问终端，因此输出不能重定向。请在终端里运行，再复制打印的内容。".into()
        }
        Msg::CliCodingplanLoginTaskFailed { error } => format!("CodingPlan 登录任务失败：{error}").into(),
        Msg::CliLoginSetupFailed { error } => format!("登录设置失败：{error}").into(),
        Msg::CliStartingAtomcodeDaemonPort { port } => {
            format!("正在端口 {port} 上启动 AtomCode 后台服务...").into()
        }
        Msg::CliPressCtrlCStop => "按 Ctrl+C 停止。".into(),
        Msg::CliWarningDaemonAuthenticationDisabledAllApi => {
            "警告：后台服务已关闭身份验证；任何人不用令牌就能访问全部 API 接口".into()
        }
        Msg::CliFatalDaemonServerError { error } => format!("致命错误：后台服务出错：{error}").into(),
        Msg::CliInvalidAcpConfiguration { config_path } => {
            format!("{config_path} 中的 ACP 配置无效").into()
        }
        Msg::CliSomeSettingsNotInEffect { config_path, warning_list } => {
            format!("有些配置没有生效（{config_path}）：\n{warning_list}").into()
        }
        Msg::CliFailedLoadUsingDefaultConfiguration { config_path, error } => {
            format!("加载 {config_path} 失败（{error}），改用默认配置。").into()
        }
        Msg::CliResumedSessionAnotherProjectWorkingDirectory { dir, working_dir } => {
            format!("恢复的会话来自另一个项目，工作目录已切换到 {dir}（原为 {working_dir}）。").into()
        }
        Msg::CliSessionBelongsWhichLongerExistsCd { sel, dir } => {
            format!("会话 {sel} 属于 {dir}，该目录已不存在；请进入该项目的现有副本，或新开会话").into()
        }
        Msg::CliSessionMatchesIdNameAnyProject { sel, bin_name } => {
            format!("任何项目里都没有 ID 或名称为 {sel} 的会话；运行 `{bin_name} resume` 查看列表").into()
        }
        Msg::CliCannotOpenFollowUpSpecification => "无法打开后续任务说明文件".into(),
        Msg::CliFollowUpSpecificationExceedsKib => "后续任务说明文件超过 128 KiB".into(),
        Msg::CliFollowUpSpecificationUtf => "后续任务说明文件必须是 UTF-8 编码".into(),
        Msg::CliErrorFailedReadPromptFile { path, error } => {
            format!("错误：无法读取 --prompt-file {path}：{error}").into()
        }
        Msg::CliRolledBackPreviousVersionStartedRun { error } => {
            format!("已回退，但旧版本未能启动（{error}）。请运行 `atomcode` 启动。").into()
        }
        Msg::CliHeadlessPromptGivenTwicePassP => "提示词给了两次：`-p` 只能写在 `resume` 之前或之后，不能都写".into(),
        Msg::CliReadSystemPromptFile { path, error } => {
            format!("无法读取系统提示词文件 {path}：{error}").into()
        }
        Msg::CliSystemPromptOverridesNotEmpty => "替换的系统提示词不能为空".into(),
        Msg::CliModelBelongsAccountWhileActiveModel { model, account } => {
            format!("模型 `{model}` 属于账号 `{account}`，而当前模型使用另一个账号；请用 `--provider <selection>` 整体切换").into()
        }
        Msg::CliRateLimitedAutoContinuingS { secs_until_reset } => {
            format!("[rate-limited] {secs_until_reset} 秒后自动继续…").into()
        }
        Msg::CliRateLimitedHttpRetryLaterS { reason, seconds } => {
            format!("[rate-limited] HTTP 429{reason}，请稍后重试（{seconds} 秒后）").into()
        }
        Msg::CliRateLimitedHttpPausedRetryLater { reason } => {
            format!("[rate-limited] HTTP 429{reason}，已暂停，请稍后重试").into()
        }
        Msg::CliRateLimitedHWindowExhaustedResets { reset_at_display } => {
            format!("[rate-limited] 5 小时额度已用完，约 {reset_at_display} 重置").into()
        }
        Msg::CliRateLimitedHWindowExhaustedResets2 { seconds } => {
            format!("[rate-limited] 5 小时额度已用完，{seconds} 秒后重置，请稍后重试").into()
        }
        Msg::CliRateLimitedHWindowExhaustedPaused => "[rate-limited] 5 小时额度已用完，已暂停，请稍后重试".into(),
        Msg::CliHeadlessAutoApproved { tool } => format!("[headless] 已自动批准 {tool}").into(),
        Msg::CliDeniedRequiresInteractiveApproval { tool } => {
            format!("[denied] {tool} 需要人工批准").into()
        }
        Msg::CliSetupCancelledInspectPackageManagerBefore => "安装已取消；重试前请先检查包管理器的状态".into(),
        Msg::CliYouLoggedOut => "  已退出登录。".into(),
        Msg::CliLogged { username, id } => format!("\n  当前登录：{username}（{id}）").into(),
        Msg::CliAuthFile { user } => format!("  登录文件：{user}\n").into(),
        Msg::CliLogged2 => "\n  未登录。".into(),
        Msg::CliRunAtomcodeLoginAuthenticate => "  运行 'atomcode login' 登录。\n".into(),
        Msg::CliHeaderRequiresTransportHttp => "--header 需要配合 --transport http 使用".into(),
        Msg::CliTransportHttpRequiresExactlyOneUrl => "--transport http 需要且只能有一个 URL".into(),
        Msg::CliHttpHeadersStoredJsonUseEnvironment => {
            "HTTP 请求头会存进 JSON 文件。密钥请用环境变量引用，例如 ${TOKEN}。".into()
        }
        Msg::CliMcpServerNotFoundConfig { name } => format!("配置中没有 MCP 服务器 {name}").into(),
        Msg::CliAskingOauthMetadata { host } => format!("  正在向 {host} 查询 OAuth 信息...").into(),
        Msg::CliBrowserDidnTOpenOpenUrl { name } => {
            format!("  浏览器没有打开？请打开下面的网址，为 MCP 服务器 {name} 授权：").into()
        }
        Msg::CliSavedOauthTokenMcpServerScope { provider, name, scopes } => {
            format!("  已保存 MCP 服务器 {name} 的 {provider} OAuth 令牌，共 {scopes} 项权限").into()
        }
        Msg::CliRemovedSavedOauthTokenMcpServer { name } => {
            format!("  已删除 MCP 服务器 {name} 保存的 OAuth 令牌").into()
        }
        Msg::CliSavedOauthTokenFoundMcpServer { name } => {
            format!("  MCP 服务器 {name} 没有保存过 OAuth 令牌").into()
        }
        Msg::CliNotFound { label, path } => format!("  ✗ {label} {path}  （未找到）").into(),
        Msg::CliCannotReadNoneHooksRun { label, path, error } => {
            format!("  ⚠ {label} {path}  无法读取：{error} · 其中的 hook 都不会运行").into()
        }
        Msg::CliParseErrorNoneHooksRun { label, path, error } => {
            format!("  ⚠ {label} {path}  解析失败：{error} · 其中的 hook 都不会运行").into()
        }
        Msg::CliSkippedUnknownEventNotRun { label, path, counts, names } => {
            format!("  ⚠ {label} {path}  （{counts}；跳过了不认识的事件 {names}，不会运行）").into()
        }
        Msg::CliGlobalNoHomeDirectory => "  ✗ 全局：    （没有用户主目录）".into(),
        Msg::CliProjectHookSAuthorizedLoadedRun { withheld } => {
            format!("    项目里有 {withheld} 个 hook 未授权，因此没有加载 · 运行：atomcode trust").into()
        }
        Msg::CliHooksLoaded => "  （没有加载任何 hook）".into(),
        Msg::CliHookMatchingFound { name } => format!("❌ 没有与「{name}」匹配的 hook。").into(),
        Msg::CliHooksLoadedCheckHooksJsonHooks => {
            "\n  （没有加载任何 hook，请检查 hooks.json 或 .hooks.json。）".into()
        }
        Msg::CliAvailableHooksTestEventNameCommand => "\n可用的 hook（可按事件名或命令中的一段文字测试）：".into(),
        Msg::CliExitCode { c } => format!("退出码 {c}").into(),
        Msg::CliHookCompleteTimedOutMsFailed { timeout_ms } => {
            format!("  ❌ hook 没有完成：超时（超过 {timeout_ms} 毫秒）或无法启动。").into()
        }
        Msg::CliDocsHooksMdHookUsageGuide => "  docs/hooks.md - hook 使用说明".into(),
        Msg::CliPinnedDshRuntimeReady => "固定版本的 DSH 运行环境已就绪。".into(),
        Msg::CliAddMarketplace { error } => format!("添加市场失败：{error}").into(),
        Msg::CliMarketplaceAddFound { url } => format!("确认要用它，请运行：\n  atomcode plugin marketplace add {url}").into(),
        Msg::CliMarketplaceAddedPlugins { name, source, git_commit, plugins } => {
            format!("  已添加市场 `{name}`，来自 {source}，版本 {git_commit}（{plugins} 个插件）").into()
        }
        Msg::CliRemoveMarketplace { error } => format!("删除市场失败：{error}").into(),
        Msg::CliMarketplaceRemoved { name } => format!("  已删除市场 `{name}`").into(),
        Msg::CliUpdateMarketplace { error } => format!("更新市场失败：{error}").into(),
        Msg::CliMarketplaceUpdated { name, git_commit } => {
            format!("  市场 `{name}` 已更新到 {git_commit}").into()
        }
        Msg::CliNoMarketplacesRegistered => "  没有登记任何市场".into(),
        Msg::CliInstalled { plugin, marketplace } => {
            format!("  已安装 `{plugin}@{marketplace}`").into()
        }
        Msg::CliPluginFoundMultipleMarketplacesPleaseSpecify { plugin } => {
            format!("多个市场都有插件 `{plugin}`，请指明是哪一个：\n").into()
        }
        Msg::CliPluginNotFoundAnyMarketplace { plugin } => format!("所有市场里都没有插件 `{plugin}`").into(),
        Msg::CliPluginShipsHookSTheyRun { plugin, hook_count, events } => {
            format!("插件 `{plugin}` 带有 {hook_count} 个 hook，事件：[{events}]。信任之前不会运行：\n  atomcode plugin trust {plugin}").into()
        }
        Msg::CliUninstalled { plugin, mp } => format!("  已卸载 `{plugin}@{mp}`").into(),
        Msg::CliPluginNotInstalled { plugin } => format!("没有安装插件 `{plugin}`").into(),
        Msg::CliPluginInstalledMultipleMarketplacesPleaseSpecify { plugin } => {
            format!("插件 `{plugin}` 从多个市场安装过，请指明是哪一个：\n").into()
        }
        Msg::CliPluginNoHooksNotInstalled { name } => format!("插件 `{name}` 没有 hook（或没有安装）").into(),
        Msg::CliPluginHooksMultipleInstallations { name } => {
            format!("插件 `{name}` 的多个安装都带有 hook：\n").into()
        }
        Msg::CliNoInstalledPlugins => "  没有安装任何插件".into(),
        Msg::CliDigest { digest } => format!("    摘要 {digest}").into(),
        Msg::CliExpectedPluginPluginMarketplaceGotEmpty => {
            "需要 <plugin> 或 <plugin>@<marketplace>，得到的是空内容".into()
        }
        Msg::CliPluginMarketplaceNameNotEmpty { s } => format!("`{s}` 中的插件名和市场名都不能为空").into(),
        Msg::CliDownloadingUpdate => "==> 正在下载更新".into(),
        Msg::CliReplacingBinary => "==> 正在替换程序".into(),
        Msg::CliUpgradedPreviousVersionKept { version, backup } => {
            format!("\n✓ 已升级到 {version}（旧版本保留在 {backup}）").into()
        }
        Msg::CliRunAtomcodeStartNewVersion => "  运行 `atomcode` 启动新版本。".into(),
        Msg::CliUpgradeFailed { msg } => format!("\n升级失败：{msg}").into(),
        Msg::CliRolledBackExeBackup { exe, backup } => {
            format!("\n✓ 已回退。程序={exe}，备份={backup}").into()
        }
        Msg::CliUpgradeTaskPanicked { error } => format!("升级任务异常退出：{error}").into(),
        Msg::CliRolledBackPreviousBinaryNowOther { exe, backup } => {
            format!("✓ 已回退。旧版本现在位于 {exe}，另一个版本保存在 {backup}").into()
        }
        Msg::CliRunAtomcodeStartRolledBackVersion => "  运行 `atomcode` 启动回退后的版本。".into(),
        Msg::CliCodingplanSignRequiresNetworkAccess => "CodingPlan 登录需要联网".into(),
        Msg::CliReAuthenticationFailed { error } => format!("重新登录失败：{error}").into(),
        Msg::CliCodingplanSignModelSetupFailed => "CodingPlan 登录或模型设置失败".into(),
        Msg::CliFailedSaveConfig { path, error } => format!("  ⚠ 无法把配置保存到 {path}：{error}").into(),
        Msg::CliNoPersistentConfigurationEntryModel { selection } => {
            format!("模型 `{selection}` 没有保存在配置里的条目").into()
        }
        Msg::CliCannotResolvePersistentModel { selection } => {
            format!("无法确定模型 `{selection}` 对应的配置").into()
        }
        Msg::CliReasoningEffortNoLongerAllowedModel { effort, selection } => {
            format!("模型 `{selection}` 不再允许思考强度 `{effort}`").into()
        }
        Msg::CliNoModelConfigured { model } => format!("没有配置模型 `{model}`").into(),
        Msg::CliPositionQueriesRequireLineCol => "按位置查询需要 --line 和 --col".into(),
        Msg::CliLocalLspDisabledSetLspEnabled => "本地 LSP 已关闭。请先设置 [lsp] enabled = true 再检测。".into(),
        Msg::CliLocalLspUnavailableBuild => "此版本不支持本地 LSP".into(),
        Msg::CliLspToolRegistrationFailed => "注册 LSP 工具失败".into(),
        Msg::CliLspInitializationProbeFailed => "LSP 初始化检测失败".into(),
        Msg::CliLspQueryFailedSeeProbeOutput => "LSP 查询失败，详见检测输出".into(),
        Msg::CliLspProbeCancelled => "LSP 检测已取消".into(),
        Msg::CliRefusingNonRegularFile { path } => format!("不是普通文件，拒绝处理：{path}").into(),
        Msg::CliChangedRetryWithoutOverwriting { path } => format!("{path} 已被改动；请重试，以免覆盖它").into(),
        Msg::CliMissingConfiguration => "缺少配置".into(),
        Msg::CliInvalidProviderConfiguration => "Provider 配置无效".into(),
        Msg::CliSaveDefaultModelCheckSelectionId => "无法保存默认模型。请检查所选 ID、Provider 配置和文件权限。".into(),
        Msg::CliReadParseModelConfiguration => "无法读取或解析模型配置".into(),
        Msg::CliConfiguredDefaultModelMissingCatalog => "配置的默认模型不在模型列表中".into(),
        Msg::CliReadSettingsCapabilityInspection => "检查能力时无法读取设置".into(),
        Msg::CliUnknownProjectCapability { id } => format!("不认识的项目能力：{id}").into(),
        Msg::CliAstGrepAlreadyAvailable => "ast-grep 已经可用".into(),
        Msg::CliCapabilityRequiresManualConfiguration => "这项能力需要手动配置".into(),
        Msg::CliContext7AlreadyConfiguredNameUseInspect => "Context7 已配置，或名称已被占用；请用 /mcp 查看".into(),
        Msg::CliSetupPlanChangedReviewNewPlan => "安装方案有变化，请先看过新方案再确认。".into(),
        Msg::CliInstallerExitedSuccessfullyAstGrepAvailable => {
            "安装程序已成功结束，但当前进程的 PATH 里没有 ast-grep；请检查安装结果，PATH 有变化时请重启".into()
        }
        Msg::CliInstallationTimedOutInspectPackageManager => "安装超时；重试前请先检查包管理器的状态".into(),
        Msg::CliAstGrepInstallationFailed { status, tail } => {
            format!("ast-grep 安装失败（{status}）：{tail}").into()
        }
        Msg::CliAstGrepExecutableFailedIdentityVersion => "ast-grep 程序未通过身份和版本检查；请先修复再设置".into(),
        Msg::CliSupportedInstallerFoundHomebrewMacosCargo => {
            "没有可用的安装工具（macOS 用 Homebrew，或用 Cargo）。请手动安装：https://ast-grep.github.io/guide/quick-start".into()
        }
        Msg::CliHttpClient { error } => format!("HTTP 客户端：{error}").into(),
        Msg::CliFetchingManifest { error } => format!("获取发布清单失败：{error}").into(),
        Msg::CliFetchingManifestHttp { status } => format!("获取发布清单失败：HTTP {status}").into(),
        Msg::CliReadingManifest { error } => format!("读取发布清单失败：{error}").into(),
        Msg::CliParsingManifest { error } => format!("解析发布清单失败：{error}").into(),
        Msg::CliInvalidRelayReleaseVersion => "relay 的发布版本号无效".into(),
        Msg::CliReleaseNoBinary { version, target } => {
            format!("版本 {version} 没有适用于 {target} 的程序").into()
        }
        Msg::CliCreatingCacheDirectory { error } => format!("创建缓存目录失败：{error}").into(),
        Msg::CliDownloadRequest { error } => format!("发起下载失败：{error}").into(),
        Msg::CliDownloadHttpNoSuchReleaseNo { status } => {
            format!("下载失败：HTTP {status}（没有这个版本，或无权访问）").into()
        }
        Msg::CliCreatingFile { error } => format!("创建文件失败：{error}").into(),
        Msg::CliReadingDownload { error } => format!("读取下载内容失败：{error}").into(),
        Msg::CliWritingFile { error } => format!("写入文件失败：{error}").into(),
        Msg::CliFlushingFile { error } => format!("文件写盘失败：{error}").into(),
        Msg::CliSizeMismatchExpectedBytesGot { expected_size, written } => {
            format!("大小不符：应为 {expected_size} 字节，实际 {written}").into()
        }
        Msg::CliSha256MismatchExpectedGot { expected_sha256, got } => {
            format!("sha256 不符：应为 {expected_sha256}，实际 {got}").into()
        }
        Msg::CliMakingVerifiedDownloadExecutable { error } => {
            format!("无法把校验过的下载设为可执行：{error}").into()
        }
        Msg::CliPublishingVerifiedDownload { error } => format!("无法启用校验过的下载：{error}").into(),
        Msg::CliRepoNotFound { repo } => format!("找不到仓库：{repo}").into(),
        Msg::CliCustomTaskChars { text } => format!("自定义任务（{text} 个字符）").into(),
        Msg::CliChangedLineS { lines } => format!("{lines} 行改动").into(),
        Msg::CliRulesInjectedChangedFileSChars { changed_files, section } => {
            format!("[rules] 已为 {changed_files} 个改动文件加入规则（{section} 个字符）").into()
        }
        Msg::CliRulesLanguageRulesMatchedChangedFiles => "[rules] 没有适用于这些改动文件的语言规则".into(),
        Msg::CliMissingBaseUrlPassBaseUrl => {
            "缺少 Base URL：请传 --base-url、设置 $ATOMCODE_BASE_URL，或在配置的 Provider 里加上 base_url".into()
        }
        Msg::CliMissingModelPassModelSetAtomcode => {
            "缺少模型：请传 --model、设置 $ATOMCODE_MODEL，或在配置的 Provider 里加上 model".into()
        }
        Msg::CliProviderBaseUrlAtomgitGitcodeSigning { base_url } => {
            format!("Provider 的 base_url「{base_url}」是 AtomGit/gitcode 要求签名的网关，atomcodex 无法通过它的验证（需要 AtomCode 专有的请求签名）。请改用有 api_key 的标准 Provider，例如 `--provider openrouter`，或把 ATOMCODE_API_KEY/ATOMCODE_BASE_URL/ATOMCODE_MODEL 指向普通的 OpenAI 兼容接口。").into()
        }
        Msg::CliSkillDirNotFound { d } => format!("找不到 --skill-dir：{d}").into(),
        Msg::CliScopeDroppedFindingSAnchoredOutside { dropped, changed_files } => {
            format!("[scope] 去掉了 {dropped} 条不在 {changed_files} 个改动文件内的意见").into()
        }
        Msg::CliCoverageChangedFileSFindingsRe { uncovered, uncovered2 } => {
            format!("[coverage] {uncovered} 个改动文件没有意见，正在重新评审：{uncovered2}").into()
        }
        Msg::CliCoverageRecoveredFindingSReReview { added } => {
            format!("[coverage] 重新评审补回 {added} 条意见").into()
        }
        Msg::CliCoverageSkippedInitialPassIncomplete { incomplete_reasons } => {
            format!("[coverage] 已跳过：首轮评审没有完成（{incomplete_reasons}）").into()
        }
        Msg::CliRetryApiErrorRetryingS { reason, backoff_secs, attempt, max_attempts } => format!("    [retry] 模型服务出错（{reason}），{backoff_secs} 秒后自动重试（{attempt}/{max_attempts}）").into(),
        Msg::CliFailedParseConfigToml => "解析 config.toml 失败".into(),
        Msg::CliCannotReadConfigFile { path } => format!("无法读取配置文件：{path}").into(),
        Msg::CliMalformedConfigFile { path } => format!("配置文件格式错误：{path}").into(),
        Msg::CliFailedReadTaskStdin => "无法从标准输入读取任务".into(),
        Msg::CliFailedReadTaskFile { f } => format!("无法读取任务文件：{f}").into(),
        Msg::CliTaskFileEmpty { f } => format!("任务文件是空的：{f}").into(),
        Msg::CliFailedReadSystemPromptStdin => "无法从标准输入读取系统提示词".into(),
        Msg::CliFailedReadSystemPromptFile { f } => format!("无法读取系统提示词文件：{f}").into(),
        Msg::CliFailedReadDiffStdin => "无法从标准输入读取 diff".into(),
        Msg::CliFailedReadDiffFile { path } => format!("无法读取 diff 文件：{path}").into(),
        Msg::CliFailedRunGhInstallGithubCli => {
            "无法运行 `gh`；请安装 GitHub CLI，或用 `--diff-file -` 从管道传入 diff（例如 gitcode、GitLab）".into()
        }
        Msg::CliGhPrDiffFailed { pr, stderr } => format!("`gh pr diff {pr}` 失败：{stderr}").into(),
        Msg::CliCoverageCappedReReviewHighestPriority { max_coverage_rereview_files, dropped } => {
            format!("[coverage] 只重新评审优先级最高的 {max_coverage_rereview_files} 个文件，略过 {dropped} 个优先级较低的文件").into()
        }
        Msg::CliDailyExpectsValidHhMmTime => "--daily 需要有效的 HH:MM 时间".into(),
        Msg::CliWeeklyExpectsNHhMmFormat { w } => format!("--weekly 需要 N@HH:MM 格式，得到的是 {w}").into(),
        Msg::CliWeeklyWeekdayGot { n_str } => format!("--weekly 的星期必须是 1..7，得到的是 {n_str}").into(),
        Msg::CliWeeklyWeekdayGot2 { weekday } => {
            format!("--weekly 的星期必须是 1..7，得到的是 {weekday}").into()
        }
        Msg::CliWeeklyExpectsNHhMmValid => "--weekly 需要 N@HH:MM，且时间有效".into(),
        Msg::CliEveryExpectsFormatLikeMGot { error } => {
            format!("--every 需要类似 '30m' 的格式，得到的是 {error}").into()
        }
        Msg::CliEveryMinutesValuePositiveIntegerGot { minutes_str } => {
            format!("--every 的分钟数必须是正整数，得到的是 {minutes_str}").into()
        }
        Msg::CliEveryMinutes => "--every 的分钟数必须大于 0".into(),
        Msg::CliCronSupportedOsAdaptersUseDaily => {
            "系统定时器不支持 --cron；请用 --daily、--weekly、--hourly 或 --every".into()
        }
        Msg::CliOneFrequencyFlagRequiredDailyHh => {
            "需要一个频率参数：--daily HH:MM | --weekly N@HH:MM | --every Nm | --hourly".into()
        }
        Msg::CliCannotDetermineCurrentDirectoryPassCwd => "无法确定当前目录，请传 --cwd".into(),
        Msg::CliAddedTask { id, title } => format!("  已添加任务 {id}（{title}）").into(),
        Msg::CliScheduleSavedRegistrationFailed { error } => {
            format!("[schedule] 已保存，但登记失败：{error}").into()
        }
        Msg::CliUpdatedTask { id, revision } => format!("  已更新任务 {id}（{revision}）").into(),
        Msg::CliScheduledTasksUseAtomcodeScheduleAdd => {
            "  没有定时任务。用 `atomcode schedule add` 创建一个。".into()
        }
        Msg::CliRemovedTask { id } => format!("  已删除任务 {id}").into(),
        Msg::CliScheduleRegistrationFailed { id, error } => {
            format!("[schedule] {id}：登记失败：{error}").into()
        }
        Msg::CliScheduleRegistrationFailed2 { error } => format!("[schedule] 登记失败：{error}").into(),
        Msg::CliOneShotFollowUpRequiresOriginal => "一次性后续任务需要原来的准入 ID 和一致的版本".into(),
        Msg::CliScheduleRunTaskDisabledSkipping { id } => {
            format!("  schedule run：任务 {id} 已停用，跳过").into()
        }
        Msg::CliNotRecordAdmissionRejection => "无法记录准入被拒的结果".into(),
        Msg::CliNotRecordExecutionFailure => "无法记录执行失败的结果".into(),
        Msg::CliCannotLoadScheduledTaskConfiguration => "无法加载定时任务的配置".into(),
        Msg::CliScheduleWorkingDirectoryNotExistTask { cwd, id } => {
            format!("[schedule] 任务 {id} 的工作目录 {cwd} 不存在").into()
        }
        Msg::CliWorkingDirectoryNotExist { cwd } => format!("工作目录不存在：{cwd}").into(),
        Msg::CliOneShotFollowUpAlreadySession => "这个一次性后续任务已经有会话，不会再执行一次".into(),
        Msg::CliCannotResolveAutomationConversationDirectory { previous_cwd } => {
            format!("无法确定自动化对话的目录 {previous_cwd}").into()
        }
        Msg::CliCannotResolveTaskWorkingDirectory { cwd } => format!("无法确定任务的工作目录 {cwd}").into(),
        Msg::CliAutomationConversationBelongsCreateNewTask { previous_cwd } => {
            format!("自动化对话属于 {previous_cwd}；要更换工作目录，请新建任务").into()
        }
        Msg::CliAutomationRuntimeNoPersistentSession => "定时任务没有可以保存的会话".into(),
        Msg::CliResolveSessionWorkingDirectoryFilter => "确定会话的工作目录筛选条件".into(),
        Msg::CliReadSessionCatalog { root, message } => {
            format!("无法读取 {root} 的会话目录：{message}").into()
        }
        Msg::CliSessionCatalogReportedIssueSWhile { diagnostics } => {
            format!("扫描会话目录时发现 {diagnostics} 个问题。").into()
        }
        Msg::CliReadSessionCatalog2 => "无法读取会话目录".into(),
        Msg::CliSavedSessionNotFound => "找不到保存的会话".into(),
        Msg::CliAmbiguousSessionIdAcrossProjects => "多个项目里都有这个会话 ID".into(),
        Msg::CliSessionRequiresNewerVersionAtomcode => "这个会话需要更新版本的 AtomCode".into(),
        Msg::CliSessionNoNativeEventLog => "这个会话没有原生事件日志".into(),
        Msg::CliReadSessionEventHeader => "无法读取会话事件日志的开头".into(),
        Msg::CliSessionHeaderIdentifyRequestedStandaloneSession => "会话日志开头记录的不是所要的独立会话".into(),
        Msg::CliReadSessionEventLog => "无法读取会话事件日志".into(),
        Msg::CliSessionEventLogMissingInheritedRecords => "会话事件日志缺少继承来的记录".into(),
        Msg::CliSkillCheckCannotEncodeReport { error } => format!("技能检查：无法生成报告：{error}").into(),
        Msg::CliCannotReadConfig { error } => format!("无法读取配置：{error}").into(),
        Msg::CliCannotParseConfig { message } => format!("无法解析配置：{message}").into(),
        Msg::CliSkillCheckCheckedLoadedErrorS { checked, loaded, errors, warnings } => {
            format!("技能检查：检查 {checked} 个，加载 {loaded} 个，错误 {errors} 个，警告 {warnings} 个").into()
        }
        Msg::CliInfoTrustShellSnippetsToolGrants { path } => {
            format!("info    {path}：[trust] 其中的 shell 片段和工具授权需要先授权项目").into()
        }
        Msg::CliEstimatedNext { at, time_zone } => format!("预计下次：{at} · {time_zone}").into(),
        Msg::CliHostControlUnavailable => "会话没有响应".into(),
        Msg::CliWorkingDirectoryUnavailable => "工作目录不可用".into(),
        Msg::CliOpenSession { at } => format!("{at} · 打开会话").into(),
        Msg::CliPermissionsDefaultHostModel { permission_mode } => {
            format!("权限：{permission_mode} · 使用默认模型").into()
        }
        Msg::CliTaskEditorOpen => "没有打开任务编辑器".into(),
        Msg::CliTaskEditorReplaced => "任务编辑器已被替换".into(),
        Msg::CliTaskEditorNotConfirmed => "任务编辑器没有确认".into(),
        Msg::CliMissingTaskRevision => "缺少任务版本".into(),
        Msg::CliRepeatRuleMissing => "缺少重复规则".into(),
        Msg::CliDailyTimeRequired => "需要填写每天的时间".into(),
        Msg::CliWeeklyDayTimeRequired => "需要填写每周的星期和时间".into(),
        Msg::CliIntervalRequired => "需要填写间隔".into(),
        Msg::CliUnknownRepeatRule => "不认识的重复规则".into(),
        Msg::CliPermissionModeMissing => "缺少权限模式".into(),
        Msg::CliUnknownWebSearchProvider => "不认识的联网搜索服务".into(),
        Msg::CliModelsSelected => "没有选择模型".into(),
        Msg::CliModelsBelongOneAccount => "所选模型必须属于同一个账号".into(),
        Msg::CliServerReconnectAlreadyBeingManaged => "已有服务器正在重连".into(),
        Msg::CliSetupAlreadyRunningUseSetupCancel => "安装正在进行；请先用 /setup cancel 取消".into(),
        Msg::CliSetupCancelledInspectCapabilityStateBefore => "安装已取消；重试前请先检查能力状态".into(),
        Msg::CliSetupOperationRunning => "没有正在进行的安装".into(),
        Msg::CliCannotReadImage { path } => format!("无法读取图片 {path}").into(),
        Msg::CliCannotReadImageExpectedRegularFile { path } => {
            format!("无法读取图片 {path}：不是普通文件").into()
        }
        Msg::CliImageExceedsMib { path } => format!("图片 {path} 超过 20 MiB").into(),
        Msg::CliInvalidImage { path, reason } => format!("图片 {path} 无效：{reason}").into(),
        Msg::CliVlProviderNotFoundConfig { vl_name } => {
            format!("配置中没有识图 Provider「{vl_name}」").into()
        }
        Msg::CliVlProviderBuildFailed { vl_name } => format!("无法创建识图 Provider「{vl_name}」").into(),
        Msg::CliServiceDirectoryNoParent => "服务目录没有上级目录".into(),
        Msg::CliTimedOut { tool } => format!("{tool} 超时").into(),
        Msg::CliOutputPathUtf => "输出路径必须是 UTF-8 编码".into(),
        Msg::CliRefusingNonDirectoryBrowserArtifactsPath => "浏览器产物路径不是目录，拒绝使用".into(),
        Msg::CliMcpConfigObject => "MCP 配置必须是一个对象".into(),
        Msg::CliMcpServerMapObject => "MCP 服务器列表必须是一个对象".into(),
        Msg::CliMcpServerBrowserUseManagedIntegration => {
            "MCP 服务器 'browser-use' 不由这项集成管理；请用 /mcp 查看，不要覆盖它".into()
        }
        Msg::CliDuplicateManagedBrowserUseEntriesKeep => "有重复的 browser-use 条目；设置前请只保留一个".into(),
        Msg::CliBrowserUseBackendExternalPlaywrightMcp { state, scope, version } => {
            format!("Browser Use：{state}\n{scope}\n后端：外部的 @playwright/mcp {version}，需要 Node 20+。\n首次设置：atomcode browser enable --server <cli.js 的绝对路径>\n用 /mcp 查看实时连接和项目覆盖。浏览器不随附，也不会自动安装。").into()
        }
        Msg::CliBrowserUseConfiguredNativeMcpApprovals { summary } => {
            format!("{summary}\nBrowser Use 已配置，使用原生 MCP 审批和独立的浏览器资料。请重启或运行 /browser reload，然后描述网页任务；使用说明会自动加载，也可以直接写 $browser-use。设置过程没有启动或安装浏览器。配置好不等于已生效；只读提示和「总是允许」都不能代替后端的来源策略。").into()
        }
        Msg::CliNodeBackendContractCheckPassedBrowser { reason, summary } => {
            format!("Node：{reason}\n{summary}\n后端接口检查通过；没有打开浏览器，也没有检查浏览器程序和实时连接。").into()
        }
        Msg::CliNotStartBrowserDiagnostic => "无法启动浏览器检查程序".into(),
        Msg::CliMissingDiagnosticStdout => "浏览器检查没有输出".into(),
        Msg::CliBrowserDiagnosticExceededOutputLimit => "浏览器检查的输出超过上限".into(),
        Msg::CliBrowserDiagnosticFailedConfigurationUnchanged => "浏览器检查失败，配置没有改动".into(),
        Msg::CliBrowserDiagnosticTimedOutConfigurationUnchanged => "浏览器检查超时，配置没有改动".into(),
        Msg::CliNodeLaterRequiredPinnedPlaywrightRuntime => {
            "固定版本的 Playwright 需要 Node 20 或更高版本".into()
        }
        Msg::CliBackendPathUtf => "后端路径必须是 UTF-8 编码".into(),
        Msg::CliUnsupportedBrowserBackendVersionExpectedPlaywright { version } => {
            format!("不支持的浏览器后端版本；需要 @playwright/mcp {version}").into()
        }
        Msg::CliBrowserMcpConfigurationChangedDuringDiagnosis => {
            "检查期间浏览器的 MCP 配置被改动；请重试，以免覆盖它".into()
        }
        Msg::CliExplicitUnrestrictedOriginsRequiredRemoveSaved => {
            "要去掉已保存的范围，必须明确写 --unrestricted-origins".into()
        }
        Msg::CliBrowserUseSkillLocalChangesPreserve => "browser-use 技能有本地改动；启用前请先保存或改名".into(),
        Msg::CliNodePathUtf => "Node 路径必须是 UTF-8 编码".into(),
        Msg::CliDuplicateBrowserToolRestrictions => "浏览器工具限制有重复".into(),
        Msg::CliInvalidSavedBrowserToolRestrictions => "保存的浏览器工具限制无效".into(),
        Msg::CliBrowserEntryObject => "浏览器条目必须是一个对象".into(),
        Msg::CliManagedBrowserConfigurationDisappeared => "由本集成管理的浏览器配置不见了".into(),
        Msg::CliMissingConfiguration2 => "缺少配置".into(),
        Msg::CliControlledUnauthenticatedHttpSDownloadsOrigin { scope, downloads, uploads } => {
            format!("{scope}；受控的免登录 HTTP(S) 下载：{downloads} 个来源；暂存上传：{uploads} 个来源；禁止文件输入和 CDP").into()
        }
        Msg::CliControlledUnauthenticatedHttpSDownloadsOrigin2 { scope, downloads } => {
            format!("{scope}；受控的免登录 HTTP(S) 下载：{downloads} 个来源；禁止上传和 CDP").into()
        }
        Msg::CliMostBrowserOriginsPermitted => "最多允许 256 个浏览器来源".into(),
        Msg::CliUseExactHttpSOriginsWithout => "请填写完整的 HTTP(S) 来源，不带路径、账号密码、查询参数或通配符".into(),
        Msg::CliInvalidBrowserOrigin => "浏览器来源无效".into(),
        Msg::CliBrowserOriginPolicyExceedsKib => "浏览器来源策略超过 64 KiB".into(),
        Msg::CliSavedBrowserOriginPolicyExceedsKib => "保存的浏览器来源策略超过 64 KiB".into(),
        Msg::CliInvalidBrowserOriginPolicy => "浏览器来源策略无效".into(),
        Msg::CliInvalidV1BrowserOrigins => "v1 格式的浏览器来源无效".into(),
        Msg::CliBrowserPermissionValuesAllowDeny => "浏览器权限的值只能是 allow 或 deny".into(),
        Msg::CliInvalidVersionedBrowserPermissions => "带版本的浏览器权限无效".into(),
        Msg::CliUnsupportedInconsistentBrowserOriginPermissions => "浏览器来源权限不受支持或前后矛盾".into(),
        Msg::CliDuplicateCanonicalBrowserOrigin => "浏览器来源重复".into(),
        Msg::CliUnsupportedBrowserOriginPolicyVersion => "不支持的浏览器来源策略版本".into(),
        Msg::CliCannotReadBrowserPolicyFile => "无法读取浏览器策略文件".into(),
        Msg::CliAbsolutePath { label } => format!("{label} 必须是绝对路径").into(),
        Msg::CliNotFound2 { label } => format!("找不到 {label}").into(),
        Msg::CliRegularFile { label } => format!("{label} 必须是普通文件").into(),
        Msg::CliNodeNotInstalledInstallNodeExplicitly => "没有安装 Node；请自行安装 Node 20+".into(),
        Msg::CliDuplicateRequiredCapabilityFieldsBrowserConfiguration => "浏览器配置中有重复的必需能力字段".into(),
        Msg::CliInvalidSavedBrowserCapabilityRequirements => "保存的浏览器能力要求无效".into(),
        Msg::CliUnrecognizedSavedOriginRestrictionInspectConfiguration => {
            "不认识保存的来源限制；请检查配置，不要直接丢弃".into()
        }
        Msg::CliInvalidManagedOriginScopeVersion => "保存的来源范围版本无效".into(),
        Msg::CliUnsupportedManagedOriginScopeVersion => "不支持保存的来源范围版本".into(),
        Msg::CliSavedOriginScopeRequiresExactVersion => "保存的来源范围需要与之版本完全一致的 MCP 连接约定".into(),
        Msg::CliInvalidSavedScopedBrowserArguments => "保存的限定范围浏览器参数无效".into(),
        Msg::CliUnrecognizedSavedScopedBrowserArgumentsInspect => "不认识保存的限定范围浏览器参数；请检查配置".into(),
        Msg::CliSavedScopedBrowserPathsAbsolute => "保存的限定范围浏览器路径必须是绝对路径".into(),
        Msg::CliMissingSavedBrowserOriginPolicy => "缺少保存的浏览器来源策略".into(),
        Msg::CliSavedPolicyManagedScopeVersionsDiffer => "保存的策略与来源范围的版本不一致".into(),
        Msg::CliOriginScopeConfigured { summary } => format!("来源范围（仅为配置）：{summary}").into(),
        Msg::CliBrowserOriginOptionsMutuallyExclusive => "浏览器来源的几个参数不能同时使用".into(),
        Msg::CliServerSelectsStockBackendUseOrigin => {
            "--server 选择的是原版后端；限定范围请用 --origin-backend 和 --backend-root".into()
        }
        Msg::CliFirstScopedSetupRequiresOriginBackend => {
            "首次限定范围需要 --origin-backend <backend.cjs 的绝对路径>".into()
        }
        Msg::CliFirstScopedSetupRequiresBackendRoot => {
            "首次限定范围需要 --backend-root <已安装的 @playwright/mcp 目录的绝对路径>".into()
        }
        Msg::CliFirstScopedSetupNeedsAllowOrigin => {
            "首次限定范围需要 --allow-origin、--deny-all-origins 或 --origin-policy-file".into()
        }
        Msg::CliBackendRootAbsolute => "--backend-root 必须是绝对路径".into(),
        Msg::CliBrowserBackendRootNotFound => "找不到浏览器后端的根目录".into(),
        Msg::CliBrowserBackendRootDirectory => "浏览器后端的根路径必须是目录".into(),
        Msg::CliBackendConfiguredUseServerStockSetup => {
            "后端尚未配置；用 --server 设置原版后端，或用 --origin-backend/--backend-root 并明确给出来源策略".into()
        }
        Msg::CliBackendRootUtf => "后端根路径必须是 UTF-8 编码".into(),
        Msg::CliArtifactPathUtf => "产物路径必须是 UTF-8 编码".into(),
        Msg::CliOriginScope { summary } => format!("来源范围：{summary}").into(),
        Msg::CliUnsupportedScopedBrowserDoctorReport => "不支持的限定范围浏览器检查报告".into(),
        Msg::CliUnsupportedScopedBrowserDoctorContractConfiguration => {
            "不支持的限定范围浏览器检查约定；配置没有改动".into()
        }

        // ── errors and notices of scheduled tasks ──
        Msg::ScheduleInvalidHistoryCursorIncompleteJournalRefresh => {
            "运行记录的翻页位置无效或日志不完整；请刷新或修复运行记录".into()
        }
        Msg::ScheduleRunMetadataEventExceedsOneMib => "单条运行信息超过 1 MiB".into(),
        Msg::ScheduleInvalidTaskId => "任务 ID 无效".into(),
        Msg::ScheduleCannotReadScheduledTask => "无法读取定时任务".into(),
        Msg::ScheduleInvalidScheduledTaskData => "定时任务的数据无效".into(),
        Msg::ScheduleTaskIdentityNotMatchFilename => "任务 ID 与文件名不一致".into(),
        Msg::ScheduleInvalidTaskFilename => "任务文件名无效".into(),
        Msg::ScheduleTaskChangedReloadBeforeEditing => "任务已有改动，请重新加载后再编辑".into(),
        Msg::ScheduleTaskAlreadyExists => "任务已存在".into(),
        Msg::ScheduleTaskChangedReloadBeforeDeleting => "任务已有改动，请重新加载后再删除".into(),
        Msg::ScheduleHistoryLimit => "运行记录的条数必须是 1–100".into(),
        Msg::ScheduleInvalidHistoryCursorRefreshRunHistory => "运行记录的翻页位置无效，请刷新".into(),
        Msg::ScheduleInvalidRequestId => "请求 ID 无效".into(),
        Msg::ScheduleInvalidRunRequestId => "运行请求 ID 无效".into(),
        Msg::ScheduleTaskAlreadyRunning => "任务正在运行".into(),
        Msg::ScheduleTaskChangedBeforeExecutionReloadBefore => "任务在执行前有改动，请重新加载后再运行".into(),
        Msg::ScheduleTaskDisabled => "任务已停用".into(),
        Msg::ScheduleRunRequestAlreadyAcceptedInspectHistory => "这次运行请求已经受理过，请查看它的运行记录".into(),
        Msg::ScheduleInvalidAutomationSessionId => "自动化会话 ID 无效".into(),
        Msg::ScheduleAutomationBindingBelongsAnotherTask => "自动化绑定属于另一个任务".into(),
        Msg::ScheduleAutomationSessionNoMatchingRunAdmission => "自动化会话没有对应的运行准入记录".into(),
        Msg::ScheduleRunMetadataPersistenceUncertain => "无法确认运行信息是否已保存".into(),
        Msg::ScheduleAutomationAlreadyBoundAnotherSession => "自动化已绑定到另一个会话".into(),
        Msg::ScheduleCannotDetermineHomeDirectory => "无法确定用户主目录".into(),
        Msg::ScheduleCannotDetermineConfigDirectory => "无法确定配置目录".into(),
        Msg::ScheduleScheduledTaskRunsAtomcodeCliSeparate => {
            "定时任务要另起进程运行 `atomcode` 命令行，而 Android 不允许应用这样做（agent 改为在应用进程内运行）".into()
        }
        Msg::ScheduleAtomcodeCliExecutableRequiredBesideDaemon => "后台服务旁边必须有 AtomCode 命令行程序".into(),
        Msg::ScheduleSchedulerCommandTimedOut { program } => format!("系统定时器命令 {program} 超时").into(),
        Msg::ScheduleCronTasksRunProcessSchedulerYet => {
            "进程内的定时器还不能运行 cron 任务（只支持按间隔、每天、每周和每小时）；任务已保存，但在此平台上不会触发".into()
        }
        Msg::ScheduleBadTime { s } => format!("时间 {s} 无效").into(),
        Msg::ScheduleManualTasksCannotRegisteredOsScheduler => "手动任务不能登记到系统定时器".into(),
        Msg::ScheduleCronSchedulesSupportedSystemdTimersUse => {
            "systemd 定时器不支持 cron；请改用简单的频率".into()
        }
        Msg::ScheduleBadWeekday { wd } => format!("星期 {wd} 无效").into(),
        Msg::ScheduleBadWeekday2 { weekday } => format!("星期 {weekday} 无效").into(),
        Msg::ScheduleCronSchedulesSupportedMacosLaunchdUse => {
            "macOS launchd 不支持 cron；请改用简单的频率".into()
        }
        Msg::ScheduleCronSchedulesSupportedWindowsTaskScheduler => {
            "Windows 任务计划程序不支持 cron；请改用简单的频率".into()
        }
        Msg::ScheduleLaunchdAvailableMacosUnix => "launchd 只能在 macOS / Unix 上使用".into(),
        Msg::ScheduleTaskRunningRegisteringNewRuleEnd => "任务正在运行，现在登记新的规则会中断它；请等它结束后再修复登记".into(),
        Msg::ScheduleTaskDefinitionDeletedOsRegistrationCleanup { error } => {
            format!("任务已删除，但清理系统登记失败：{error}").into()
        }
        Msg::ScheduleInvalidOperationId => "操作 ID 无效".into(),
        Msg::ScheduleCancelledBeforeAutomationMutation => "已在修改自动化任务之前取消".into(),
        Msg::ScheduleOperationIdAlreadyUsedDifferentRequest => "操作 ID 已用于另一个请求".into(),
        Msg::ScheduleRunRequestIdAlreadyBelongsAnother => "运行请求 ID 已属于另一个任务".into(),
        Msg::ScheduleTaskChangedReloadBeforeRunning => "任务已有改动，请重新加载后再运行".into(),
        Msg::ScheduleSchedulePathValidUnicode => "定时任务的路径必须是有效的 Unicode".into(),
        Msg::ScheduleWorkerExitedBeforeRunInitialization { result } => {
            format!("执行程序在运行初始化之前退出：{result}").into()
        }
        Msg::ScheduleTitleContainCharacters => "标题须为 1–120 个字符".into(),
        Msg::ScheduleInstructionContainBytes => "指令须为 1–65536 字节".into(),
        Msg::ScheduleWorkingDirectoryAbsolute => "工作目录必须是绝对路径".into(),
        Msg::ScheduleInvalidPermissionMode => "权限模式无效".into(),
        Msg::ScheduleInvalidNotificationLevel => "通知级别无效".into(),
        Msg::ScheduleInvalidOneShotFollowUpExecution => "一次性后续任务的执行选项无效".into(),
        Msg::ScheduleWeekday => "星期必须是 1–7".into(),
        Msg::ScheduleIntervalLeastOneMinute => "间隔至少为 1 分钟".into(),
        Msg::ScheduleCronSupportedOsAdaptersChooseDaily => "系统定时器不支持 cron；请选择每天、每周、每小时或按间隔".into(),
        Msg::ScheduleTimeBetween => "时间必须在 00:00 到 23:59 之间".into(),

        // ── errors and notices of upgrades ──
        Msg::UpdaterNotResolveCurrentExecutablePath => "无法确定当前程序的路径".into(),
        Msg::UpdaterExecutableNoParentDirectory { exe } => format!("程序没有上级目录：{exe}").into(),
        Msg::UpdaterWritableCurrentUserReRunElevated { dir, error } => {
            format!("当前用户无法写入 {dir}（{error}）。\n请用更高权限重新运行：  sudo atomcode upgrade\n或重新安装到用户可写的位置（例如 ~/.local/bin）。").into()
        }
        Msg::UpdaterFetchingLatestJsonReturnedHttp { status } => {
            format!("获取 latest.json 返回 HTTP {status}").into()
        }
        Msg::UpdaterReadingLatestJsonBody => "读取 latest.json 内容".into(),
        Msg::UpdaterParsingLatestJsonBody { body } => format!("解析 latest.json（内容：{body}）").into(),
        Msg::UpdaterDownloadingReturnedHttp { url, status } => {
            format!("下载 {url} 返回 HTTP {status}").into()
        }
        Msg::UpdaterReadingResponseChunk => "读取下载内容".into(),
        Msg::UpdaterLargerBinaryShouldHold { url } => format!("{url} 比其中应有的程序还大").into(),
        Msg::UpdaterUnpackingDownload => "解压下载内容".into(),
        Msg::UpdaterReadingArchive => "读取压缩包".into(),
        Msg::UpdaterArchiveHoldsBytesExpected { size, expected_size } => {
            format!("压缩包内有 {size} 字节，应为 {expected_size}").into()
        }
        Msg::UpdaterCreating { dest } => format!("创建 {dest}").into(),
        Msg::UpdaterUnpackingArchive => "解开压缩包".into(),
        Msg::UpdaterWritingDownloadDisk => "把下载内容写入磁盘".into(),
        Msg::UpdaterArchiveChecksumMismatchExpectedGot { expected_sha256, got } => {
            format!("压缩包校验和不符：应为 {expected_sha256}，实际 {got}").into()
        }
        Msg::UpdaterArchiveHoldsNoFile => "压缩包里没有文件".into(),
        Msg::UpdaterDownloadingReturnedHttpReleaseExistPlatform { url, status } => {
            format!("下载 {url} 返回 HTTP {status}，此版本可能不支持当前平台").into()
        }
        Msg::UpdaterFlushingDownloadDisk => "下载内容写盘".into(),
        Msg::UpdaterShortDownloadGotBytesExpected { written, expected_size } => {
            format!("下载不完整：收到 {written} 字节，应为 {expected_size}").into()
        }
        Msg::UpdaterChecksumMismatchPossibleCorruptionTamperingExpected { expected_sha256, got } => {
            format!("校验和不符，文件可能损坏或被篡改。\n  应为：{expected_sha256}\n  实际：{got}").into()
        }
        Msg::UpdaterStat { new_bin } => format!("查看 {new_bin}").into(),
        Msg::UpdaterChmod { new_bin } => format!("设置 {new_bin} 的权限").into(),
        Msg::UpdaterRenamingCurrentBinarySwapStep { exe, rolling } => {
            format!("把当前程序 {exe} 改名为 {rolling}（替换第 1 步）").into()
        }
        Msg::UpdaterMovingNewBinaryPlaceFailedPrevious { error } => {
            format!("无法放入新程序（{error}），已恢复旧版本。").into()
        }
        Msg::UpdaterNotePreservePreviousVersionBackupRollback { error } => {
            format!("提示：未能把旧版本保留为备份（{error}）。下次升级前无法回退。").into()
        }
        Msg::UpdaterNoteRemoveOldBackupRollbackPoint { backup, rolling } => {
            format!("提示：未能删除旧备份 {backup}。回退可能会回到更早的版本。\n  {rolling} 会在下次升级时清理。").into()
        }
        Msg::UpdaterPlatformNoPublishedAtomcodeRelease { os, arch } => {
            format!("没有适用于此平台的 atomcode 版本（{os}/{arch}）").into()
        }
        Msg::UpdaterManifestNoEntryTargetPlatformNot { target } => {
            format!("发布清单里没有 {target}，此版本可能不支持当前平台").into()
        }
        Msg::UpdaterCreating2 { dir } => format!("创建 {dir}").into(),
        Msg::UpdaterClearing { path } => format!("清除 {path}").into(),
        Msg::UpdaterBlocking { path } => format!("停用 {path} 的更新").into(),
        Msg::UpdaterNotBlockUpdatesPointerKeptChanging { path } => {
            format!("无法停用 {path} 的更新：指向一直在变").into()
        }
        Msg::UpdaterUnblocking { path } => format!("恢复 {path} 的更新").into(),
        Msg::UpdaterReading { path } => format!("读取 {path}").into(),
        Msg::UpdaterParsing { path } => format!("解析 {path}").into(),
        Msg::UpdaterSerializingPendingJson => "生成 pending.json".into(),
        Msg::UpdaterWriting { path } => format!("写入 {path}").into(),
        Msg::UpdaterStat2 { staged_path } => format!("查看 {staged_path}").into(),
        Msg::UpdaterStagedBinarySizeChangedBetweenSessions { size, actual_size } => {
            format!("准备好的程序在两次启动之间大小有变（应为 {size}，实际 {actual_size}），已丢弃。").into()
        }
        Msg::UpdaterOpening { staged_path } => format!("打开 {staged_path}").into(),
        Msg::UpdaterHashingStagedBinary => "计算准备好的程序的校验和".into(),
        Msg::UpdaterStagedBinarySha256DriftedBetweenSessions { sha256, got } => {
            format!("准备好的程序在两次启动之间 sha256 有变（应为 {sha256}，实际 {got}），已丢弃。").into()
        }
        Msg::UpdaterReExecFailed { error } => format!("重新启动失败：{error}").into(),
        Msg::UpdaterSpawningNewBinary { exe } => format!("启动新程序 {exe}").into(),
        Msg::UpdaterNoBackupFoundNothingRollBack { backup } => {
            format!("在 {backup} 没有找到备份，无法回退").into()
        }
        Msg::UpdaterRenamingSwapStep { exe, rolling } => {
            format!("把 {exe} 改名为 {rolling}（替换第 1 步）").into()
        }
        Msg::UpdaterRollbackFailedStepStateRestored { error } => {
            format!("回退在第 2 步失败（{error}），已恢复原状").into()
        }
        Msg::UpdaterRollbackSucceededTmpFileMovedDelete { rolling, backup, error } => {
            format!("已回退，但临时文件 {rolling} 未能移到 {backup}（{error}）。\n请手动删除；下次 /upgrade 会覆盖它。").into()
        }

        // ── errors and notices of sign-in, SSH keys and Grape ──
        Msg::AuthSshAgentSocketConfigured => "没有配置 SSH agent 套接字".into(),
        Msg::AuthConnectSshAgent => "无法连接 SSH agent".into(),
        Msg::AuthVerifySshAgentOwnership => "无法核实 SSH agent 的归属".into(),
        Msg::AuthIdentifySshAgentProcess => "无法识别 SSH agent 进程".into(),
        Msg::AuthSshAgentBelongsDifferentOsUser => "SSH agent 属于另一个系统用户".into(),
        Msg::AuthAgentIdentityVerificationUnavailablePlatform => "此平台不支持核实 agent 的身份".into(),
        Msg::AuthSavedCredentialsLoadSystemOpensshAgent => {
            "保存的凭据只能加载到系统自带的 OpenSSH agent；自定义 agent 需要另行设置".into()
        }
        Msg::AuthSshAgentExecutableSystemOwnedProtected => "SSH agent 程序不归系统所有，或没有受到保护".into(),
        Msg::AuthInspectSystemSshAgentJob => "无法检查系统的 SSH agent 任务".into(),
        Msg::AuthAgentSocketMatchProtectedMacosOpenssh => {
            "agent 套接字与受保护的 macOS OpenSSH launchd 任务不符".into()
        }
        Msg::AuthLocateWindowsSystemDirectory => "找不到 Windows 系统目录".into(),
        Msg::AuthWindowsOpensshAgentServiceUnavailable => "Windows OpenSSH agent 服务不可用".into(),
        Msg::AuthIdentifyWindowsSshAgent => "无法识别 Windows SSH agent".into(),
        Msg::AuthInspectWindowsSshAgent => "无法检查 Windows SSH agent".into(),
        Msg::AuthIdentifyWindowsSshAgentExecutable => "无法识别 Windows SSH agent 的程序".into(),
        Msg::AuthSavedCredentialsRequireSystemWindowsOpenssh => {
            "保存的凭据需要系统自带的 Windows OpenSSH agent 服务".into()
        }
        Msg::AuthInspectWindowsOpensshService => "无法检查 Windows OpenSSH 服务".into(),
        Msg::AuthWindowsOpensshAgentServiceNotConfigured => "Windows OpenSSH agent 服务没有配置".into(),
        Msg::AuthAgentPipeBelongRunningWindowsOpenssh => {
            "agent 管道不属于正在运行的 Windows OpenSSH 服务".into()
        }
        Msg::AuthAgentVerificationUnsupported => "不支持核实 agent".into(),
        Msg::AuthSystemOpensshSshAddUnavailable => "系统自带的 OpenSSH ssh-add 不可用".into(),
        Msg::AuthCreatePrivateSshKeyLoadingTerminal => "无法创建用于加载 SSH 密钥的专用终端".into(),
        Msg::AuthInvalidSystemDirectory => "系统目录无效".into(),
        Msg::AuthInvalidSystemPath => "系统路径无效".into(),
        Msg::AuthReadKeyLoadingTerminal => "无法读取加载密钥的终端".into(),
        Msg::AuthWriteKeyLoadingTerminal => "无法写入加载密钥的终端".into(),
        Msg::AuthStartSystemSshAdd => "无法启动系统的 ssh-add".into(),
        Msg::AuthSshAddRejectedKeyReachAgent => "ssh-add 拒绝了密钥，或连不上 agent".into(),
        Msg::AuthInspectSshAddCompletion => "无法确认 ssh-add 是否完成".into(),
        Msg::AuthSupplySshPassphrase => "无法提供 SSH 密钥的密码".into(),
        Msg::AuthSshPassphraseRejectedNoAutomaticRetry => "SSH 密钥的密码不正确，不会自动重试".into(),
        Msg::AuthSshKeyLoadingTimedOut => "加载 SSH 密钥超时".into(),
        Msg::AuthPassphraseNonemptySingleLineMostBytes => "密码必须是非空的单行文字，最多 4096 字节".into(),
        Msg::AuthInspectSshRegistrations => "无法检查 SSH 登记".into(),
        Msg::AuthInvalidSshRegistrationFile => "SSH 登记文件无效".into(),
        Msg::AuthInvalidSshRegistrationMetadata => "SSH 登记信息无效".into(),
        Msg::AuthUnsupportedSshRegistrationMetadata => "不支持的 SSH 登记信息".into(),
        Msg::AuthSshRegistrationDirectoryCannotSymlink => "SSH 登记目录不能是符号链接".into(),
        Msg::AuthInvalidSshRegistrationLock => "SSH 登记锁无效".into(),
        Msg::AuthSshRegistrationsBusy => "SSH 登记正被占用".into(),
        Msg::AuthCommitSshRegistrations => "无法保存 SSH 登记".into(),
        Msg::AuthSshKeyLifetimeSeconds => "SSH 密钥有效期必须是 60..86400 秒".into(),
        Msg::AuthSshKeyRegularFileMostKib => "SSH 密钥必须是不超过 256 KiB 的普通文件".into(),
        Msg::AuthSshKeyTooLarge => "SSH 密钥过大".into(),
        Msg::AuthRegisteredSshKeyChangedForgetRegister => "登记的 SSH 密钥已改动；请先移除登记，再重新登记".into(),
        Msg::AuthSshRegistrationCancelled => "SSH 登记已取消".into(),
        Msg::AuthSshKeyAlreadyRegisteredForgetBefore => "SSH 密钥已登记过；要替换请先移除登记".into(),
        Msg::AuthMostEightSshKeysRegistered => "最多登记 8 个 SSH 密钥".into(),
        Msg::AuthSshRegistrationCancelledAgentKeyRemain => "SSH 登记已取消；agent 中的密钥可能会保留到过期".into(),
        Msg::AuthSshRegistrationCancelledAutomaticLoadingDisabled => {
            "SSH 登记已取消，自动加载已关闭。请检查待清理的记录".into()
        }
        Msg::AuthOsKeyringSaveFailedAutomaticLoading => {
            "保存到系统钥匙串失败，自动加载已关闭。请重试移除来清理；agent 中的密钥可能会保留到移除或过期".into()
        }
        Msg::AuthSshRegistrationCancelledAutomaticLoadingDisabled2 => {
            "SSH 登记已取消，自动加载已关闭。请检查待清理的记录和 agent 中已加载的密钥".into()
        }
        Msg::AuthSshKeyNotRegistered => "SSH 密钥没有登记".into(),
        Msg::AuthSshKeyRegisteredUseAbsoluteRegistered => "SSH 密钥没有登记（如果文件已删除，请用登记时的绝对路径）".into(),
        Msg::AuthAutomaticLoadingDisabledKeyringDeletionFailed => {
            "自动加载已关闭，但未能从钥匙串删除；请重试移除，以删掉保存的条目".into()
        }
        Msg::AuthSshRegistrationNoLongerExists => "SSH 登记已不存在".into(),
        Msg::AuthSshLoadingCancelledAlreadyLoadedIdentities => {
            "加载 SSH 密钥已取消；已加载的身份可能仍在 agent 中".into()
        }
        Msg::AuthStartSshKeyLoadingWorker => "无法启动加载 SSH 密钥的任务".into(),
        Msg::AuthSshKeyLoadingFailedCheckAgent => {
            "加载 SSH 密钥失败：请检查 agent、系统钥匙串是否已解锁、保存的密码，以及密钥有没有改动。没有改为询问密码，也没有自动重试".into()
        }
        Msg::AuthSaveSshPassphraseOsKeyring => "无法把 SSH 密钥的密码存入系统钥匙串".into(),
        Msg::AuthDisableKeyringInteraction => "无法关闭钥匙串的交互提示".into(),
        Msg::AuthOsKeyringLockedUnavailableSavedPassphrase => "系统钥匙串已锁定、不可用，或没有保存密码".into(),
        Msg::AuthDeleteSshPassphraseOsKeyring => "无法从系统钥匙串删除 SSH 密钥的密码".into(),
        Msg::AuthSecretServiceRequiresSystemLibsecretSecret => {
            "Secret Service 需要系统的 libsecret secret-tool 工具".into()
        }
        Msg::AuthStartSystemSecretServiceClient => "无法启动系统的 Secret Service 客户端".into(),
        Msg::AuthProvidePassphraseSecretService => "无法向 Secret Service 提供密码".into(),
        Msg::AuthInvalidSecretServiceResponse => "Secret Service 的响应无效".into(),
        Msg::AuthSecretServiceUnavailableLockedReturnedInvalid => {
            "Secret Service 不可用、已锁定，或返回了无效响应".into()
        }
        Msg::AuthInvalidStoredPassphrase => "保存的密码无效".into(),
        Msg::AuthSecretServiceItemLockedMissing => "Secret Service 中的条目已锁定或不存在".into(),
        Msg::AuthAmbiguousSecretServiceEntries => "Secret Service 中有多个匹配的条目".into(),
        Msg::AuthOsKeyringUnsupportedPlatform => "此平台不支持系统钥匙串".into(),
        Msg::AuthGrapeUrlTooLong => "Grape 地址过长".into(),
        Msg::AuthGrapeRequiresHttpsHttpAllowedLiteral => {
            "Grape 需要 HTTPS（只有本机回环地址可以用 HTTP）；地址中不能带账号密码、查询参数或片段".into()
        }
        Msg::AuthInvalidGrapeCredentialFileReconnect => "Grape 凭据文件无效，请重新连接".into(),
        Msg::AuthGrapeCredentialsPrivateChmod => "Grape 凭据文件必须仅自己可读（chmod 600）".into(),
        Msg::AuthInvalidGrapeCredentialsReconnect => "Grape 凭据无效，请重新连接".into(),
        Msg::AuthAnotherGrapeConnectionOperationAlreadyProgress => "另一个 Grape 连接操作正在进行".into(),
        Msg::AuthGrapeResponseExceedsLimit => "Grape 的响应超过大小上限".into(),
        Msg::AuthInvalidGrapeAuthorizationResponse => "Grape 的授权响应无效".into(),
        Msg::AuthReachGrapeAuthorizationService => "连不上 Grape 授权服务".into(),
        Msg::AuthGrapeAuthorizationAvailableServiceYetServer { cloud_app } => {
            format!("这个服务还不支持 Grape 授权，需要服务端部署 AtomCode 授权功能。云端登录或申请试用：{cloud_app}").into()
        }
        Msg::AuthGrapeAuthorizationUnavailableHttp { status } => {
            format!("Grape 授权不可用（HTTP {status}）").into()
        }
        Msg::AuthGrapeReturnedInvalidAuthorizationGrant => "Grape 返回的授权内容无效".into(),
        Msg::AuthGrapeAuthorizationPollingFailedPreviousConnection => {
            "查询 Grape 授权结果失败；原来的连接没有变化".into()
        }
        Msg::AuthGrapeAuthorizationFailedHttp { status } => {
            format!("Grape 授权失败（HTTP {status}）").into()
        }
        Msg::AuthGrapeAuthorizationDenied => "Grape 授权被拒绝".into(),
        Msg::AuthGrapeAuthorizationExpiredAlreadyConsumed => "Grape 授权已过期或已经用过".into(),
        Msg::AuthGrapeReturnedInvalidCredential => "Grape 返回的凭据无效".into(),
        Msg::AuthGrapeRevocationFailedLocalConnectionRetained => "撤销 Grape 授权失败；本地连接已保留".into(),
        Msg::AuthGrapeRevocationFailedHttpLocalConnection { status } => {
            format!("撤销 Grape 授权失败（HTTP {status}）；本地连接已保留").into()
        }
        Msg::AuthRefreshSystemProxySettingsCheckProxy => "无法刷新系统代理设置，请检查 /proxy".into(),
        Msg::AuthInvalidProxyConfigurationCheckProxy => "代理配置无效，请检查 /proxy".into(),
        Msg::AuthFailedBuildHttpClient => "创建 HTTP 客户端失败".into(),
        Msg::AuthFailedCreateTempAuthFile { tmp_path } => format!("在 {tmp_path} 创建临时登录文件失败").into(),
        Msg::AuthFailedWriteAuthContent => "写入登录信息失败".into(),
        Msg::AuthFailedSyncAuthFile => "登录文件写盘失败".into(),
        Msg::AuthFailedAtomicallyReplaceAuthFile { tmp_path, path } => {
            format!("用 {tmp_path} 替换登录文件 {path} 失败").into()
        }
        Msg::AuthFailedChmod { path } => format!("把 {path} 的权限设为 600 失败").into(),
        Msg::AuthInvalidAuthFilePathPleaseUse => "登录文件路径无效，请重新 /login".into(),
        Msg::AuthFailedCreateTempAuthFileBeside { path } => format!("在 {path} 旁创建临时登录文件失败").into(),
        Msg::AuthFailedAtomicallyReplaceAuthFile2 { path } => format!("替换登录文件 {path} 失败").into(),
        Msg::AuthFailedWriteAuthFile { path } => format!("写入登录文件 {path} 失败").into(),
        Msg::AuthFailedChmod2 { path } => format!("把 {path} 的权限设为 700 失败").into(),
        Msg::AuthFailedCreateParentDirectory { path } => format!("为 {path} 创建上级目录失败").into(),
        Msg::AuthFailedCreateAuthDirectory { path } => format!("创建登录目录 {path} 失败").into(),
        Msg::AuthInvalidAuthCheckResponse => "/auth/check 的响应无效".into(),
        Msg::AuthOauthLoginCheckFailedAfterConsecutive { consecutive_failures } => {
            format!("连续 {consecutive_failures} 次查询 OAuth 登录结果都失败了").into()
        }
        Msg::AuthPollOnceThreadPanicked => "查询登录结果的线程异常退出".into(),
        Msg::AuthFailedParseAuthTokenResponse => "解析 /auth/token 响应失败".into(),
        Msg::AuthFinishThreadPanicked => "完成登录的线程异常退出".into(),
        Msg::AuthTlsFallbackAlsoFailed => "改用 TLS 1.2 后仍然失败".into(),
        Msg::AuthStartLoginThreadPanicked => "发起登录的线程异常退出".into(),
        Msg::AuthFailedParseAuthLoginResponse => "解析 /auth/login 响应失败".into(),
        Msg::AuthBrowserDidnTOpenOpenUrl => "  浏览器没有打开？请在任意浏览器中打开下面的网址登录：".into(),
        Msg::AuthPressEscCancel => "  按 ESC 取消".into(),
        Msg::AuthLoginPollerStoppedUnexpectedly => "登录查询意外停止".into(),
        Msg::AuthLoginCancelledUser => "登录已取消".into(),
        Msg::AuthFailedOpenBrowser => "打开浏览器失败".into(),
        Msg::AuthAndroidOpenAuthorizationUrlShownScreen => "Android：请在浏览器中打开屏幕上显示的授权网址".into(),
        Msg::AuthRefusingOpenNonWebAuthorizationUrl => "授权网址不是网页地址，拒绝打开".into(),
        Msg::AuthNotOpenBrowserShellexecutewReturned { code } => {
            format!("无法打开浏览器：ShellExecuteW 返回 {code}").into()
        }
        Msg::AuthUnsupportedPlatformBrowserAutoOpen => "此平台不支持自动打开浏览器".into(),
        Msg::AuthFailedReadBrokerResponseBody => "读取登录服务的响应失败".into(),
        Msg::AuthRefreshAccessTokenThreadPanicked => "刷新令牌的线程异常退出".into(),
        Msg::AuthInvalidAuthTomlPleaseUseLogin => "auth.toml 无效，请先 /login".into(),
        Msg::AuthLoggedPleaseUseLoginFirst => "未登录，请先 /login".into(),
        Msg::AuthLoginAccountChangedPleaseRetryRequest => "登录账号已变更，请重试".into(),
        Msg::AuthTokenExpiredRefreshFailed => "令牌已过期，刷新失败".into(),
        Msg::AuthFailedRemoveAuthFile => "删除登录文件失败".into(),
        Msg::AuthFailedReadAuthFile { auth_path } => format!("读取登录文件 {auth_path} 失败").into(),
        Msg::AuthFailedParseAuthFile { auth_path } => format!("解析登录文件 {auth_path} 失败").into(),
        Msg::AuthFailedCreateAuthDirectory2 => "创建登录目录失败".into(),
        Msg::AuthFailedOpenAuthRefreshLock => "打开令牌刷新锁失败".into(),
        Msg::AuthFailedAcquireAuthRefreshLock => "获取令牌刷新锁失败".into(),
        Msg::AuthFailedSerializeAuthInfo => "生成登录信息失败".into(),
        Msg::AuthFailedWriteAuthFile2 => "写入登录文件失败".into(),
        Msg::AuthFailedSetAuthFilePermissions => "设置登录文件权限失败".into(),
        Msg::AuthParseAuthKeysResponse => "解析 /auth/keys 响应".into(),
        Msg::AuthAuthKeysResponseMissingKey => "/auth/keys 响应缺少 `key`".into(),
        Msg::AuthParseModelsResponse => "解析 /models 响应".into(),
        Msg::AuthBindLoopbackCallbackPort => "绑定本机回调端口".into(),
        Msg::AuthSetCallbackListenerNonBlocking => "设置回调监听".into(),
        Msg::AuthAcceptCallbackConnection => "接收回调连接".into(),

        // ── errors and notices of the configuration file ──
        Msg::ConfigCannotReadProjectSearchConfig { path, error } => {
            format!("无法读取项目的搜索配置 {path}：{error}").into()
        }
        Msg::ConfigCannotReadProjectSearchConfig2 { path } => format!("无法读取项目的搜索配置 {path}").into(),
        Msg::ConfigProjectSearchConfigTooLarge { path } => format!("项目的搜索配置过大：{path}").into(),
        Msg::ConfigInvalidProjectSearchConfig { path, message } => {
            format!("项目的搜索配置 {path} 无效：{message}").into()
        }
        Msg::ConfigProjectSearchConfigTable => "项目的搜索配置必须是一个表".into(),
        Msg::ConfigUnknownProjectSearchSetting { key } => format!("不认识的项目搜索设置：{key}").into(),
        Msg::ConfigInvalidProjectSearchSettingType { path } => {
            format!("{path} 中项目搜索设置的类型不对").into()
        }
        Msg::ConfigProviderAccountMissingProvider { id } => {
            format!("Provider 账号 `{id}` 缺少 `provider`").into()
        }
        Msg::ConfigProviderAccountUsesWhichDefaultEndpoint { id, provider } => {
            format!("Provider 账号 `{id}` 使用 `{provider}`，它没有默认地址；请设置 `base_url`").into()
        }
        Msg::ConfigModelMissingModel { id } => format!("模型 `{id}` 缺少 `model`").into(),
        Msg::ConfigModelMissingAccount { id } => format!("模型 `{id}` 缺少 `account`").into(),
        Msg::ConfigModelReferencesUnknownAccount { id, account } => {
            format!("模型 `{id}` 引用了不存在的账号 `{account}`").into()
        }
        Msg::ConfigModelContextWindow { id } => format!("模型 `{id}` 的 context_window 为 0").into(),
        Msg::ConfigModelMaxTokens { id } => format!("模型 `{id}` 的 max_tokens 为 0").into(),
        Msg::ConfigDefaultModelMatchAnyModelProfile { sel } => {
            format!("default_model `{sel}` 与任何模型配置都不匹配").into()
        }
        Msg::ConfigProviderAccountCollidesLegacyProviderSame { id } => {
            format!("Provider 账号 `{id}` 与同名的旧格式 Provider 重复，以新格式账号为准").into()
        }
        Msg::ConfigModelCollidesLegacyProviderSameName { id } => {
            format!("模型 `{id}` 与同名的旧格式 Provider 重复，以新格式模型为准").into()
        }
        Msg::ConfigLegacyProviderNotFound { name } => format!("找不到旧格式的 Provider `{name}`").into(),
        Msg::ConfigUpgradeNewSchemaAccountModelAlready { name } => {
            format!("无法升级 `{name}`：新格式的账号或模型已使用这个 ID").into()
        }
        Msg::ConfigModelSelectedSetDefaultModelDefault => {
            "没有选择模型（请设置 `default_model` 或 `default_provider`）".into()
        }
        Msg::ConfigModelNotFound { selection_id } => format!("找不到模型 `{selection_id}`").into(),
        Msg::ConfigModelReferencesUnknownAccount2 { selection_id, account } => {
            format!("模型 `{selection_id}` 引用了不存在的账号 `{account}`").into()
        }
        Msg::ConfigFailedReadConfig { path } => format!("读取配置失败：{path}").into(),
        Msg::ConfigFailedParseConfig { path } => format!("解析配置失败：{path}").into(),
        Msg::ConfigProvidersIgnored { name, error } => {
            format!("已忽略 [providers.{name}]：{error}").into()
        }
        Msg::ConfigCaBundleUnreadable { path, error } => {
            format!("环境变量 ATOMCODE_CA_BUNDLE 已忽略：读不了 {path}（{error}）").into()
        }
        Msg::ConfigCaBundleEmpty { path } => {
            format!("环境变量 ATOMCODE_CA_BUNDLE 已忽略：{path} 里没有可用的 PEM 证书").into()
        }
        Msg::ConfigUnknownLspServerOption { extension, key, meant } => {
            let hint = meant.map(|meant| format!("，是不是想写 {meant}？")).unwrap_or_default();
            format!("[lsp.servers.{extension}] 里没有 {key} 这个选项，已忽略{hint}").into()
        }
        Msg::ConfigDefaultProviderUnavailableUsing { unavailable, fallback } => {
            format!("default_provider「{unavailable}」不可用，改用「{fallback}」").into()
        }
        Msg::ConfigDefaultProviderUnavailableValidProvidersRemain { unavailable } => {
            format!("default_provider「{unavailable}」不可用，而且没有其他有效的 Provider").into()
        }
        Msg::ConfigProvidersConfiguredRunLoginProvider => {
            "没有配置 Provider，请运行 /login 或 /provider".into()
        }
        Msg::ConfigSeedConfigDefaultProviderMatchAny { default_provider } => {
            format!("初始配置的 default_provider「{default_provider}」与任何 [providers.*] 条目都不匹配").into()
        }
        Msg::ConfigQualityConfiguredGatesConfigureQualityGates => {
            "还没有配置质量检查项。请先配置 [[quality.gates]]。".into()
        }
        Msg::ConfigQualitySupportsMostGates => "质量检查最多支持 16 项。".into(),
        Msg::ConfigQualityGatesNeedUniqueNonemptyNames => "质量检查项的名称必须非空且不重复，命令也不能为空。".into(),
        Msg::ConfigQualityTimeoutSecsBetween => "质量检查的 timeout_secs 必须在 1 到 300 之间。".into(),
        Msg::ConfigModelEffectiveWindowIgnored { id } => {
            format!("模型 `{id}` 的 effective_window 为 0，已忽略").into()
        }
        Msg::ConfigModelEffectiveWindowAboveContextWindow { id, budget, context_window } => {
            format!("模型 `{id}` 的 effective_window 为 {budget}，超过它的 context_window {context_window}，已忽略").into()
        }
        Msg::ConfigUnknownColourUseAutoRrggbb { value, roles } => {
            format!("不认识的颜色 `{value}`：可用 auto、{roles}、0-255 或 #rrggbb").into()
        }
        Msg::ConfigUnknownStatusFieldExpected { id, segments } => {
            format!("不认识的状态栏字段 `{id}`：可用 {segments}").into()
        }
        Msg::ConfigStatusFieldListedTwice { id } => format!("状态栏字段 `{id}` 写了两次").into(),
        Msg::ConfigExpectedFieldColourGot { pair } => format!("需要「字段=颜色」，得到的是 `{pair}`").into(),
        Msg::ConfigUnknownStatusFieldExpected2 { id, separator, segments } => {
            format!("不认识的状态栏字段 `{id}`：可用 {separator} 或 {segments}").into()
        }
        Msg::ConfigStatusFieldColouredTwice { id } => format!("状态栏字段 `{id}` 设了两次颜色").into(),
        Msg::ConfigModeModelSelectionCannotEmpty => "模式对应的模型不能为空".into(),
        Msg::ConfigConfigFileNotTable { parent } => format!("配置文件中的 `{parent}` 不是一个表").into(),
        Msg::ConfigConfigFileNotTable2 { parent, id } => {
            format!("配置文件中的 `{parent}.{id}` 不是一个表").into()
        }
        Msg::ConfigCannotPreserveHeaderNotStored => "无法保留一个没有保存过的请求头".into(),
        Msg::ConfigProviderNotFound { provider_name } => {
            format!("找不到 Provider {provider_name}").into()
        }
        Msg::ConfigSerializeProviderConfigurationFailed { error } => {
            format!("无法写出 Provider 配置：{error}").into()
        }
        Msg::ConfigInvalidHttpHeaderName => "HTTP 请求头名称无效".into(),
        Msg::ConfigTransportProxyHeadersCannotOverridden => "传输和代理相关的请求头不能覆盖".into(),
        Msg::ConfigInvalidHttpHeaderValue => "HTTP 请求头的值无效".into(),
        Msg::ConfigDuplicateHttpHeaderName => "HTTP 请求头名称重复".into(),
        Msg::ConfigInvalidScheduledTaskId { id } => format!("定时任务 ID {id} 无效").into(),
        Msg::ConfigExpectedTrueFalse => "需要 true 或 false".into(),
        Msg::ConfigExpectedOneAutoEnabledDisabled => "只能是：auto、enabled、disabled".into(),
        Msg::ConfigExpectedInteger => "需要一个整数".into(),
        Msg::ConfigValueBetween { min, max } => format!("数值必须在 {min} 到 {max} 之间").into(),
        Msg::ConfigExpectedOne { values } => format!("只能是：{values}").into(),
        Msg::ConfigThereProxyPinNoneSetWhen => "没有可固定的代理：程序启动时没有设置代理".into(),
        Msg::ConfigEnterAccountFullShownAddressHides => "请完整填写账号；显示的地址隐藏了它".into(),
        Msg::ConfigActiveModelSelectionTemporaryPersistedConfig { selection } => {
            format!("当前模型 `{selection}` 是临时的，没有保存在 config.toml 里").into()
        }
        Msg::ConfigExpectedIntegerBetween { max } => format!("需要 1 到 {max} 之间的整数").into(),
        Msg::ConfigValueLeastUseDisableAutomaticRetries => "数值至少为 1；填 1 表示不自动重试".into(),
        Msg::ConfigFailedReadConfigDocument { path } => format!("读取配置文件失败：{path}").into(),
        Msg::ConfigFailedParseConfigDocument { path } => format!("解析配置文件失败：{path}").into(),
        Msg::ConfigFailedOpenConfigLock { lock_path } => format!("打开配置锁失败：{lock_path}").into(),
        Msg::ConfigFailedLockConfig { lock_path } => format!("锁定配置失败：{lock_path}").into(),
        Msg::ConfigFailedUnlockConfig { lock_path } => format!("解除配置锁失败：{lock_path}").into(),
        Msg::ConfigFailedCreateConfigDirectory { parent } => format!("创建配置目录失败：{parent}").into(),
        Msg::ConfigConfigNotUtf { path } => format!("配置文件不是 UTF-8 编码：{path}").into(),
        Msg::ConfigFailedCreateTemporaryConfig { parent } => {
            format!("在 {parent} 中创建临时配置文件失败").into()
        }
        Msg::ConfigFailedWriteTemporaryConfig { path } => format!("为 {path} 写入临时配置文件失败").into(),
        Msg::ConfigFailedSyncTemporaryConfig { path } => format!("{path} 的临时配置文件写盘失败").into(),
        Msg::ConfigFailedAtomicallyReplaceConfig { path } => format!("替换配置文件失败：{path}").into(),
        Msg::ConfigFailedSyncConfigDirectory { parent } => format!("配置目录写盘失败：{parent}").into(),
        Msg::ConfigVisionPreprocessingModelNotResolve => "用于识图的模型找不到对应配置".into(),

        // ── errors and notices of CodingPlan ──
        Msg::PlanLoggedRunAtomcodeLoginCodingplanFlow => {
            "未登录，请先运行 `atomcode login`（或 CodingPlan 流程）".into()
        }
        Msg::PlanFailedBuildCodingplanHttpClient => "创建 CodingPlan HTTP 客户端失败".into(),
        Msg::PlanParseClaimV2ResponseBody { body } => format!("解析 claim-v2 响应（内容：{body}）").into(),
        Msg::PlanParseModelsV3ResponseBody { body } => format!("解析 models-v3 响应（内容：{body}）").into(),
        Msg::PlanParseStatusV2ResponseBody { body } => format!("解析 status-v2 响应（内容：{body}）").into(),
        Msg::PlanParseUsageResponseBody { body } => format!("解析用量响应（内容：{body}）").into(),
        Msg::PlanCodingplanReturned { descriptor, status, body } => {
            format!("CodingPlan {descriptor} 返回 {status}：{body}").into()
        }
        Msg::PlanBuildClient { error } => format!("创建客户端：{error}").into(),
        Msg::PlanAlreadyLogged { username } => format!("已登录为 {username}").into(),
        Msg::PlanPlanForce { plan_type } => format!("套餐生效中（{plan_type}）").into(),
        Msg::PlanAlreadyLogged2 { display } => format!("已登录为 {display}").into(),
        Msg::PlanLoginFailed { error } => format!("登录失败：{error}").into(),
        Msg::PlanAlreadyClaimedUnderReviewUsing { tier } => format!("已领取（或审核中），使用 {tier}").into(),
        Msg::PlanClaimed { tier } => format!("已领取 {tier}").into(),
        Msg::PlanClaimRefused { tier } => format!("{tier} 领取被拒绝").into(),
        Msg::PlanClaimRequest { tier, error } => format!("领取 {tier} 的请求：{error}").into(),
        Msg::PlanListModelsV3 { error } => format!("获取 models-v3 列表：{error}").into(),
        Msg::PlanServerReturnedEmptyModelListSet => "服务端返回的模型列表为空，无法设置任何 Provider".into(),
        Msg::PlanModelsAvailablePlanServerReturnedLocked { plan_type, all_models } => {
            format!("套餐 {plan_type} 没有可用的模型，服务端返回了 {all_models} 个锁定的条目").into()
        }
        Msg::PlanCodingplanModelRefreshNotComplete => "CodingPlan 模型刷新没有完成".into(),
        Msg::PlanPreparedProviderMissing { name } => format!("准备好的 Provider {name} 不见了").into(),
        Msg::PlanBuildClient2 => "创建客户端".into(),

        // ── errors and notices of the terminal screen ──
        Msg::TuiBothDefineDisableOne { id, other, name } => {
            format!("`{id}` 和 `{other}` 都定义了 /{name}，请停用其中一个").into()
        }
        Msg::TuiUnexpectedHostReply { value } => format!("没有预料到的回应：{value}").into(),
        Msg::TuiExpectedReadableRegularFile { full } => format!("{full}：需要可读取的普通文件").into(),
        Msg::TuiUnexpectedRewindReply { value } => format!("没有预料到的回退结果：{value}").into(),
        Msg::TuiUnknownStatusField { id } => format!("不认识的状态栏字段 `{id}`").into(),
        Msg::TuiUnknownColour { value } => format!("不认识的颜色 `{value}`").into(),
        Msg::TuiEmptyShortcut => "快捷键是空的".into(),
        Msg::TuiUnknownModifier { modifier } => format!("不认识的修饰键 {modifier}").into(),
        Msg::TuiDuplicateModifier { modifier } => format!("修饰键 {modifier} 重复").into(),
        Msg::TuiUnsupportedShortcut { text } => format!("不支持的快捷键 {text}").into(),
        Msg::TuiTextShortcutNeedsCtrlAltCmd => "文字快捷键需要搭配 Ctrl、Alt 或 Cmd".into(),
        Msg::TuiReservedQuestions { key } => format!("{key} 在提问界面中已有固定用途").into(),
        Msg::TuiDuplicateShortcut { key } => format!("快捷键 {key} 重复").into(),
        Msg::TuiConflictsCustomNewline { press } => format!("{press} 与自定义的换行键冲突").into(),
        Msg::TuiBothBindDisableOne { owner, id, press } => {
            format!("`{owner}` 和 `{id}` 都绑定了 {press}，请停用其中一个").into()
        }
        Msg::TuiReservedNavigationCancellation { key } => format!("{key} 固定用于导航或取消").into(),
        Msg::TuiAlreadyAssignedAnotherAction { key } => format!("{key} 已分配给另一个操作").into(),
        Msg::TuiGoalPausedGoalReport { duration } => {
            format!("目标已暂停 · {duration} · /goal report").into()
        }
        Msg::TuiGoalRetryingS { secs } => format!("目标正在重试 · {secs} 秒").into(),
        Msg::TuiGoalContinuing { duration } => format!("目标继续中 · {duration}").into(),
        Msg::TuiGoalActive { duration } => format!("目标进行中 · {duration}").into(),
        Msg::TuiFullScreenTerminal { describe } => format!("{describe} 上的全屏终端").into(),
        Msg::TuiConnectionAgentLauncherProvidesAgentConnection => {
            "没有连接到 agent：启动程序应提供 `agent-connection`".into()
        }
        Msg::TuiTerminalInputFailed { error } => format!("终端输入失败：{error}").into(),
        Msg::TuiColorsNotNoneTrue { value } => {
            format!("colors `{value}` 不是 none、16、256 或 true").into()
        }
        Msg::TuiCannotTakeTerminal { error } => format!("无法使用终端：{error}").into(),
        Msg::TuiDshIndexUnavailable => "DSH 索引不可用".into(),
        Msg::TuiDshInstallOptionsUnavailable => "DSH 安装选项不可用".into(),
        Msg::TuiBatchModelSavingUnavailable => "不支持批量保存模型".into(),
        Msg::TuiPaletteKeyNotSingleCharacter { key } => format!("调色板的键 `{key}` 不是单个字符").into(),
        Msg::TuiDuplicateShortcut2 { name } => format!("快捷键 {name} 重复").into(),
        Msg::TuiCapabilityInstallationUnavailable => "不支持安装能力".into(),
        Msg::TuiAtomcodeEarlierShellLinesOmitted { omitted } => {
            format!("[atomcode：略去前面 {omitted} 行终端输出]").into()
        }
        Msg::TuiSetWindowsConsoleUtfCodePages { input, output } => format!("AtomCode 没有启动：这个控制台不支持 UTF-8。请改用 Windows Terminal，或运行 cmd.exe /c \"chcp 65001 >nul & atomcode\"。（代码页：输入 {input}，输出 {output}）").into(),
        Msg::TuiThemeNotAutoDarkLight { value } => {
            format!("主题 `{value}` 不是 auto、dark 或 light").into()
        }

        // ── errors and notices of the coding runtime ──
        Msg::RunProjectPolicyChangedProposalStale => "项目或策略已变化，这个方案已过时".into(),
        Msg::RunMissingProjectSettingsDirectory => "缺少项目设置目录".into(),
        Msg::RunProjectSettingsDirectorySymlink => "项目设置目录是符号链接".into(),
        Msg::RunInvalidPermissionWriterLock => "权限写入锁无效".into(),
        Msg::RunSettingsRegularNonSymlinkJsonFile => "设置必须是 2 MiB 以内的普通 JSON 文件，不能是符号链接".into(),
        Msg::RunSettingsContainMalformedPermissionRules => "设置中的权限规则格式错误".into(),
        Msg::RunFileAllowRulesAuthorizedReviewThem => "文件里有未授权的允许规则，请先核对".into(),
        Msg::RunExpectedExactBashRule => "需要完全匹配的 Bash 规则".into(),
        Msg::RunProjectSaveCannotBroadenCommandWildcard => "保存到项目时不能把命令放宽成通配规则".into(),
        Msg::RunEmptyCommand => "命令是空的".into(),
        Msg::RunDenyRuleNowBlocksCommand => "现在有禁止规则拦截这条命令".into(),
        Msg::RunSettingsObject => "设置必须是一个对象".into(),
        Msg::RunPermissionsObject => "permissions 必须是一个对象".into(),
        Msg::RunPermissionsAllowArray => "permissions.allow 必须是一个数组".into(),
        Msg::RunPermissionsAllowContainsNonStringRule => "permissions.allow 中有不是文字的规则".into(),
        Msg::RunCannotReadPermissions { path, error } => format!("无法读取 {path} 中的权限：{error}").into(),
        Msg::RunInvalidPermissionSettingsExpectedRegularFile { path } => {
            format!("{path} 中的权限设置无效：需要普通文件").into()
        }
        Msg::RunInvalidPermissionSettings { path, error } => {
            format!("{path} 中的权限设置无效：{error}").into()
        }
        Msg::RunInvalidPermissionSettingsExpectedJsonObject { path } => {
            format!("{path} 中的权限设置无效：需要一个 JSON 对象").into()
        }
        Msg::RunInvalidPermissionSettingsPermissionsObject { path } => {
            format!("{path} 中的权限设置无效：permissions 必须是一个对象").into()
        }
        Msg::RunInvalidPermissionRuleExpectedToolTool { path } => {
            format!("{path} 中的权限规则无效（需要 Tool 或 Tool(pattern)）").into()
        }
        Msg::RunQualityEvidenceExceedsReadLimit => "质量检查记录超过读取上限。".into(),
        Msg::RunQualityEvidenceBelongsDifferentSession => "质量检查记录属于另一个会话。".into(),
        Msg::RunCompletedQualityAttemptWaive => "没有可以放行的质量检查结果。".into(),
        Msg::RunUnverifiedFailedStaleResultExplicitlyWaived => "只有未验证、失败或过时的结果可以手动放行。".into(),
        Msg::RunUsageQualityOffStatusEvidenceWaive => {
            "用法：/quality on|off|status|evidence|waive <理由>".into()
        }
        Msg::RunQualityRequiresReadableGitWorktreeInitial => "质量检查需要可读取、且至少有一次提交的 Git 工作树。".into(),
        Msg::RunQualitySnapshotExceedsMibLimit => "质量检查快照超过 32 MiB 上限。".into(),
        Msg::RunQualityFileSnapshotExceedsMibTotal => "质量检查的文件快照超过总计 256 MiB 或单个文件 64 MiB。".into(),
        Msg::RunQualityFileGrewBeyondMibWhile => "读取期间，质量检查的文件超过了 64 MiB。".into(),
        Msg::RunQualityCannotSnapshot { path } => format!("质量检查无法为 {path} 做快照").into(),
        Msg::RunQualityEvidencePathUnavailable => "质量检查记录的路径不可用。".into(),
        Msg::RunQualityEvidenceDirectoryUnavailable => "质量检查记录的目录不可用。".into(),
        Msg::RunQualityEvidenceNotSaved { error } => format!("质量检查记录保存失败：{error}").into(),
        Msg::RunEvidencePersistenceFailed { error } => format!("检查记录保存失败：{error}").into(),
        Msg::RunQualityChecking { name } => format!("质量检查：正在检查 {name}。").into(),
        Msg::RunAtomgitToolSetupFailed { error } => format!("AtomGit 工具设置失败：{error}").into(),
        Msg::RunGrapeToolSetupFailed { error } => format!("Grape 工具设置失败：{error}").into(),
        Msg::RunMcpToolDiscoveryStillRunningTry => "仍在查找 MCP 工具，请等它结束后再重连".into(),
        Msg::RunMcpServerNotConfigured { server } => format!("没有配置 MCP 服务器「{server}」").into(),
        Msg::RunMcpServerNoConfigFileEdit { server } => {
            format!("MCP 服务器「{server}」没有可编辑的配置文件").into()
        }
        Msg::RunSessionSnapshotVersionUnsupportedKernelSupports { version, snapshot_version } => {
            format!("不支持版本为 {version} 的会话快照（此版本支持 {snapshot_version}）；为避免把会话接到空对话上，已停止").into()
        }
        Msg::RunFailedReadCustomInitPrompt { path, error } => {
            format!("读取自定义 /init 提示词 {path} 失败：{error}").into()
        }
        Msg::RunFailedInspectCustomInitPrompt { path, error } => {
            format!("检查自定义 /init 提示词 {path} 失败：{error}").into()
        }
        Msg::RunCustomInitPromptUtf { path, error } => {
            format!("自定义 /init 提示词必须是 UTF-8 编码（{path}）：{error}").into()
        }
        Msg::RunCustomInitPromptEmpty { path } => format!("自定义 /init 提示词是空的：{path}").into(),
        Msg::RunCustomInitPromptTooLargeBytes { path, actual, max_custom_init_prompt_bytes } => {
            format!("自定义 /init 提示词过大：{path} 有 {actual} 字节，上限为 {max_custom_init_prompt_bytes} 字节").into()
        }
        Msg::RunSessionChangedWhileAcquiringLease { id } => {
            format!("获取会话 {id} 的使用权时，它发生了变化").into()
        }
        Msg::RunSessionEarlierWriteFailedNothingMore { session_id } => {
            format!("会话 {session_id}：之前写入失败，之后的内容不再保存").into()
        }
        Msg::RunSessionWritingLogFailed { session_id, error } => {
            format!("会话 {session_id}：写入日志失败：{error}").into()
        }
        Msg::RunSessionEarlierWriteFailedNothingMore2 { id } => {
            format!("会话 {id}：之前写入失败，之后的内容不再保存").into()
        }
        Msg::RunSessionWritingLogFailed2 { id, error } => format!("会话 {id}：写入日志失败：{error}").into(),
        Msg::RunSessionRuntimeHoldsNoLease { session_id } => format!("会话 {session_id} 没有在这里打开").into(),
        Msg::RunSessionLogCannotKeptNotRun { session_id, error } => {
            format!("会话 {session_id}：日志无法保存，因此不运行：{error}").into()
        }
        Msg::RunStopping { error } => format!("{error}；正在停止").into(),
        Msg::RunOriginalImagesNotKeptDisplay { error } => format!("无法保存用于显示的原图：{error}").into(),
        Msg::RunPermissionsIgnoringMalformedRuleExpectedTool { raw } => {
            format!("[permissions] 忽略了格式错误的规则 {raw}（应为 `Tool` 或 `Tool(pattern)`，例如 `Bash(git *)`）").into()
        }
        Msg::RunModeModel { selection, error } => format!("模式对应的模型 {selection}：{error}").into(),
        Msg::RunModelNotSupportReasoningEffort { provider_name, effort } => {
            format!("模型 {provider_name} 不支持思考强度 {effort}").into()
        }
        Msg::RunModelNotSupportRestoredReasoningEffort { provider_name, effort } => {
            format!("模型 {provider_name} 不支持恢复出来的思考强度 {effort}").into()
        }
        Msg::RunInvalidQueueCheckpoint => "保存的待发消息无法读取".into(),
        Msg::RunInvalidDuplicateQueueReceipt => "队列回执无效或重复".into(),
        Msg::RunQualityUnavailableHost => "当前环境不支持质量检查。".into(),
        Msg::RunGoalRecheckUnavailable => "不能重新检查目标".into(),
        Msg::RunGoalReportUnavailable => "目标报告不可用".into(),
        Msg::RunGoalQuestionsUnavailable => "不能就目标提问".into(),
        Msg::RunMcpServerDisabledEnableFirst { server } => {
            format!("MCP 服务器「{server}」已停用，请先启用").into()
        }
        Msg::RunChangeMcpServerSavedTurnStarted { server } => {
            format!("MCP 服务器「{server}」的改动已保存，但还没来得及生效就开始了新回合；请在回合结束后运行 /mcp reload").into()
        }
        Msg::RunRewindCompensationFailed { error, compensation } => {
            format!("{error}；撤回回退操作失败：{compensation}").into()
        }
        Msg::RunScheduledS { delay_seconds, reason } => {
            format!("将在 {delay_seconds} 秒后继续：{reason}").into()
        }
        Msg::RunStoppedNewToolEvidenceConsecutiveRounds { no_progress } => format!("已停止：连续 {no_progress} 轮没有新进展。请告诉模型下一步该怎么做。").into(),
        Msg::RunGoal { note } => format!("目标 {note}").into(),
        Msg::RunEndedModelFailed => "模型请求失败".into(),
        Msg::RunEndedModelSilent => "模型长时间没有响应".into(),
        Msg::RunEndedLimited => "请求被模型服务限流".into(),
        Msg::RunEndedRepeating => "模型一直在重复同样的操作".into(),
        Msg::RunEndedAtLimit => "这一轮的步数达到了上限".into(),
        Msg::RunEndedCancelled => "已取消".into(),
        Msg::RunEndedEarly => "这一轮没有正常完成".into(),
        Msg::RunBoundedLoggedEvidenceRemainsInsufficientGoal { detail } => {
            format!("限定范围内的日志证据仍不充分；目标已保留：{detail}").into()
        }
        Msg::RunEvaluationRecoveryBudgetExhaustedGoalRetained { detail } => {
            format!("评估的重试次数已用完；目标已保留：{detail}").into()
        }
        Msg::RunEvaluatorFailedGoalRetained { error } => format!("没能检查目标是否达成，发送消息即可继续。详情：{error}").into(),
        Msg::RunAccountChanged => "账号已变更".into(),
        Msg::RunQuotaAccountChanged => "额度所属的账号已变更".into(),
        Msg::RunMcpReconnectTaskFailed { error } => format!("MCP 重连任务失败：{error}").into(),
        Msg::RunSessionLogReadUndoRuntimeStopped { error, health } => format!("撤销时读不了会话文件，会话已停止（{error}；{health}）。请检查磁盘空间和目录权限，再重新打开。").into(),
        Msg::RunRewindCheckpointUpdateFailed { error } => format!("更新回退检查点失败：{error}").into(),
        Msg::RunRewindCheckpointTaskFailed { error } => format!("回退检查点的任务失败：{error}").into(),
        Msg::RunRewindFailed { recover, error } => format!("回退 {recover} 失败：{error}").into(),
        Msg::RunRewindTaskFailed { recover, error } => format!("回退 {recover} 的任务失败：{error}").into(),
        Msg::RunProviderReconfigureRollbackFailed { rollback_error } => {
            format!("撤回 Provider 设置失败：{rollback_error}").into()
        }
        Msg::RunCandidateCleanupFailed { error, cleanup_error } => {
            format!("{error}；清理新环境失败：{cleanup_error}").into()
        }
        Msg::RunCanonicalNativeSessionHealthCheckFailed { health } => {
            format!("；会话完整性检查失败：{health}").into()
        }
        Msg::RunUndoPersistenceProvenSafeRuntimeStopped { error, detail } => format!("撤销可能没有保存成功，会话已停止（{error}{detail}）。请检查磁盘空间和目录权限，再重新打开。").into(),
        Msg::RunUndoRollbackPersistenceFailed { error } => format!("保存撤销的回滚失败：{error}").into(),
        Msg::RunUndoRollbackPersistenceFailedRuntimeStopped { error } => format!("撤销失败后没能恢复原状，会话已停止（{error}）。请检查磁盘空间和目录权限，再重新打开。").into(),
        Msg::RunUndoRollbackFailed { rollback_error } => format!("撤销的回滚失败：{rollback_error}").into(),
        Msg::RunSnapshotRestoreFailed { error } => format!("；恢复快照失败：{error}").into(),
        Msg::RunConversationRestorePersistenceFailedRuntimeStopped { reason } => format!("恢复的对话没有保存成功，会话已停止（{reason}）。请检查磁盘空间和目录权限，再重新打开。").into(),
        Msg::RunConversationRestoreRollbackFailed { rollback_error } => {
            format!("恢复对话的回滚失败：{rollback_error}").into()
        }
        Msg::RunCompactionPersistenceBecameUncertainRuntimeStopped { error } => format!("压缩后的对话可能没有保存成功，会话已停止（{error}）。请检查磁盘空间和目录权限，再重新打开。").into(),
        Msg::RunSessionPersistenceBecameUncertainRuntimeStopped { error } => format!("会话可能没有保存成功，已停止（{error}）。请检查磁盘空间和目录权限，再重新打开。").into(),
        Msg::RunTurnFailedGoalRetainedSendMessage { reason } => format!("{reason}，发送消息即可继续").into(),
        Msg::RunResumedPromptPreparedReplayStaysPending { error } => format!("上次没有回答的消息没能重发，重新打开会话会再试。详情：{error}").into(),
        Msg::RunCannotForkSession { error } => format!("无法创建会话分支：{error}").into(),
        Msg::RunPreparedSessionLeaseNot { id, other } => {
            format!("准备好的会话使用权属于 {id}，不是 {other}").into()
        }
        Msg::RunSessionWorkingDirectoryNotAbsolute { working_dir } => {
            format!("会话的工作目录不是绝对路径：{working_dir}").into()
        }
        Msg::RunSessionWorkingDirectoryNotDirectory { working_dir } => {
            format!("会话的工作目录不是一个目录：{working_dir}").into()
        }
        Msg::RunCannotChangeDirectory { target, error } => {
            format!("无法切换到目录 {target}：{error}").into()
        }
        Msg::RunWorkingDirectoryNotDirectory { canonical } => {
            format!("工作目录不是一个目录：{canonical}").into()
        }
        Msg::RunFailedDiscardUncommittedSession { id, error } => {
            format!("丢弃未提交的会话 {id} 失败：{error}").into()
        }
        Msg::RunQuotaCheckTimedOut => "查询额度超时".into(),
        Msg::RunSnapshotRollbackPersistenceFailed { error } => format!("保存快照的回滚失败：{error}").into(),
        Msg::RunFollowupNotStartNewTurn => "后续消息没有开始新的回合".into(),
        Msg::RunNotReadSessionLog { error } => format!("无法读取会话日志：{error}").into(),
        Msg::RunSessionPersistenceBecameUncertainWhileStopping { error } => {
            format!("停止当前 agent 时，无法确认会话是否已保存：{error}").into()
        }
        Msg::RunSessionPersistenceBecameUncertainWhileStopping2 { error } => format!("会话可能没有保存成功，已停止（{error}）。请检查磁盘空间和目录权限，再重新打开。").into(),

        // ── errors and notices of the web service ──
        Msg::WebFailedLoadConfig { error } => format!("加载配置失败：{error}").into(),
        Msg::WebProviderNameCannotEmpty => "Provider 名称不能为空".into(),
        Msg::WebProviderNameCannot => "Provider 名称不能是 '.' 或 '..'".into(),
        Msg::WebProviderNameContainNulNewlineCarriage => {
            "Provider 名称不能包含 /、\\、NUL、换行、回车或制表符".into()
        }
        Msg::WebFailedUpdateConfig { error } => format!("更新配置失败：{error}").into(),
        Msg::WebModePreferencesSavedLiveApplicationFailed { error } => format!("模式设置已保存，但当前会话还没有用上：{error}").into(),
        Msg::WebModelSelectionIdEmptyContainsInvalid => "模型 ID 是空的，或含有无效字符".into(),
        Msg::WebSelectBetweenModels => "请选择 1 到 100 个模型".into(),
        Msg::WebProviderAccountNotFound { account_id } => {
            format!("找不到 Provider 账号 `{account_id}`").into()
        }
        Msg::WebRuntimeProviderAccountsCannotModified => "这个账号只在本次运行中有效，不能修改".into(),
        Msg::WebModelCannotEmpty => "模型不能为空".into(),
        Msg::WebContextWindowGreaterZero => "context_window 必须大于 0".into(),
        Msg::WebMaxTokensGreaterZero => "max_tokens 必须大于 0".into(),
        Msg::WebDuplicateModelRequest { model } => format!("请求中有重复的模型 `{model}`").into(),
        Msg::WebModelAlreadyExistsAccount { model, account_id } => {
            format!("账号 `{account_id}` 中已有模型 `{model}`").into()
        }
        Msg::WebDuplicateModelSelectionRequest { selection_id } => {
            format!("请求中有重复的模型 ID `{selection_id}`").into()
        }
        Msg::WebModelSelectionAlreadyExists { selection_id } => {
            format!("模型 ID `{selection_id}` 已存在").into()
        }
        Msg::WebModelEndpointReturnedHttp { status, suffix } => {
            format!("模型接口返回 HTTP {status}{suffix}").into()
        }
        Msg::WebProviderAccountNotFound2 => "找不到 Provider 账号".into(),
        Msg::WebManagedCodingplanProviderAccount => "这是由 CodingPlan 管理的 Provider 账号".into(),
        Msg::WebManagedCodingplanProvider => "这是由 CodingPlan 管理的 Provider".into(),
        Msg::WebModelSelectionAlreadyExists2 { name } => format!("模型 ID {name} 已存在").into(),
        Msg::WebProviderAlreadyExists { name } => format!("Provider「{name}」已存在").into(),
        Msg::WebProviderAlreadyExists2 { final_name } => {
            format!("Provider {final_name} 已存在").into()
        }
        Msg::WebAccountModelNotFound { name } => format!("找不到模型 {name} 的账号").into(),
        Msg::WebProviderNotFound { name } => format!("找不到 Provider {name}").into(),
        Msg::WebProviderNotFound2 { name } => format!("找不到 Provider「{name}」").into(),
        Msg::WebProviderAlreadyExists3 { final_name } => {
            format!("Provider「{final_name}」已存在").into()
        }
        Msg::WebProviderVanishedAfterUpdate { final_name } => {
            format!("更新后 Provider「{final_name}」不见了").into()
        }
        Msg::WebProviderNotFound3 { requested } => format!("找不到 Provider {requested}").into(),
        Msg::WebProviderVanishedAfterUpdate2 { name } => {
            format!("更新后 Provider「{name}」不见了").into()
        }
        Msg::WebManagedLoginCannotChangedHere { id } => {
            format!("「{id}」由 /login 管理，不能在这里修改").into()
        }
        Msg::WebNotConfiguration { id } => format!("配置中没有「{id}」").into(),
        Msg::WebAlreadyConfiguration { id } => format!("配置中已有「{id}」").into(),
        Msg::WebAlreadyUnderAccount { model } => format!("这个账号下已有「{model}」").into(),
        Msg::WebLegacyEntryDisplayNameAddModel { id } => {
            format!("「{id}」是旧格式条目，没有显示名称；添加一个模型即可升级").into()
        }
        Msg::WebUnknownReasoningLevel { level } => format!("不认识的思考强度「{level}」").into(),
        Msg::WebReasoningLevelNotOneModelOffers { error, allowed } => {
            format!("这个模型不提供思考强度「{error}」（可用：{allowed}）").into()
        }
        Msg::WebUnknownProvider { provider } => format!("不认识的 Provider「{provider}」").into(),
        Msg::WebUnknownProvider2 { protocol } => format!("不认识的 Provider「{protocol}」").into(),
        Msg::WebReasoningHistoryNotPreserveExcludeInclude { value } => {
            format!("reasoning_history「{value}」不是 preserve、exclude 或 include").into()
        }
        Msg::WebSwitchTaskSProjectBeforeChanging => "请先切换到任务所在的项目，再修改它的自动化".into(),
        Msg::WebWorkingDirectoryNotDirectory => "工作目录不是一个目录".into(),
        Msg::WebTranscriptionPackageFailed { package, error } => {
            format!("转写插件包 `{package}` 失败：{error}").into()
        }
        Msg::WebRecordingDirectoryNotAvailable { root, error } => {
            format!("录音目录 {root} 不可用：{error}").into()
        }
        Msg::WebCannotReadRecording { path, error } => format!("无法读取录音 {path}：{error}").into(),
        Msg::WebRecordingOutside { root } => format!("录音不在 {root} 之内").into(),
        Msg::WebCannotReadRecording2 { resolved, error } => {
            format!("无法读取录音 {resolved}：{error}").into()
        }
        Msg::WebRecordingBytesTooShortWavFile { size } => {
            format!("录音只有 {size} 字节，不是完整的 WAV 文件").into()
        }
        Msg::WebRecordingBytesLimit { size, max_recording_bytes } => {
            format!("录音有 {size} 字节，上限为 {max_recording_bytes}").into()
        }
        Msg::WebRecordingGrewPastByteLimitWhile { max_recording_bytes } => {
            format!("读取期间录音超过了 {max_recording_bytes} 字节的上限").into()
        }
        Msg::WebRecordingNotWavFile => "录音不是 WAV 文件".into(),
        Msg::WebTranscriptionTaskPanicked { error } => format!("转写任务异常退出：{error}").into(),
        Msg::WebProviderNoLongerConfigured { provider } => {
            format!("Provider `{provider}` 已不在配置中").into()
        }
        Msg::WebProviderNoBaseUrl { provider } => {
            format!("Provider `{provider}` 没有 Base URL").into()
        }
        Msg::WebProviderNoUsableCredential { provider } => {
            format!("Provider `{provider}` 没有可用的凭据").into()
        }
        Msg::WebCannotBuildHttpClient { error } => format!("无法创建 HTTP 客户端：{error}").into(),
        Msg::WebCannotReach { url, error } => format!("连不上 {url}：{error}").into(),
        Msg::WebAnswered { url, status, detail } => format!("{url} 返回 {status}：{detail}").into(),
        Msg::WebTranscriptionEndpointReturnedUnreadableJson { error } => {
            format!("转写接口返回的 JSON 无法读取：{error}").into()
        }
        Msg::WebInvalidProjectSessionBucket => "项目的会话目录无效".into(),
        Msg::WebProviderNotFound4 { resolved } => format!("找不到 Provider「{resolved}」").into(),
        Msg::WebProviderBuildTaskPanicked { error } => {
            format!("创建 Provider 的任务异常退出：{error}").into()
        }
        Msg::WebProviderConstructionFailed { error } => format!("创建 Provider 失败：{error}").into(),
        Msg::WebSessionIdRequiredUndo => "撤销需要 session_id".into(),
        Msg::WebSessionNotFound { sid } => format!("找不到会话 {sid}").into(),
        Msg::WebSessionIdRequiredContext => "查看上下文需要 session_id".into(),
        Msg::WebMemoryDeletionFailedAfterEntriesRemoved { removed, path, error } => {
            format!("记忆：删除 {removed} 条后失败：{path}：{error}").into()
        }
        Msg::WebSessionIdRequiredCompact => "压缩需要 session_id".into(),
        Msg::WebModelProxy { mode } => format!("  模型代理：    {mode}\n").into(),
        Msg::WebSessionIdRequiredCost => "查看费用需要 session_id".into(),
        Msg::WebSessionIdRequiredTodo => "查看清单需要 session_id".into(),
        Msg::WebQualityCommandRequiresCurrentLiveSession { error } => format!("质量检查命令只能在当前打开的会话里使用：{error}").into(),
        Msg::WebSessionIdRequiredQuality => "质量检查需要 session_id".into(),
        Msg::WebUnknownCommand { value } => format!("不认识的命令：{value}").into(),
        Msg::WebHomeSetGitSCredentialStore => {
            "没有设置 HOME，git 凭据没有地方保存。请把 HOME 指向产品目录后再启动后台服务。".into()
        }
        Msg::WebUnsupportedSchemeGiveHttpsDefaultHttp { value } => {
            format!("不支持的协议 {value}：请用 `https`（默认）或 `http`").into()
        }
        Msg::WebCannotReadLeftUntouched { path } => format!("无法读取 {path}，未作改动").into(),
        Msg::WebLinkFileCannotReachedLeftUntouched { path } => {
            format!("{path} 是一个链接，指向的文件无法访问，未作改动").into()
        }
        Msg::WebHostNameGiveAtomgitComRepository { host } => {
            format!("不是主机名：{host}（请填 `atomgit.com` 这样的主机名，不要填仓库地址）").into()
        }
        Msg::WebEmpty { what } => format!("{what} 是空的").into(),
        Msg::WebOneLine { what } => format!("{what} 只能是一行").into(),
        Msg::WebCloneDestinationRelativePathInsideProject { dir } => {
            format!("克隆的目标必须是项目内的相对路径：{dir}").into()
        }
        Msg::WebDeriveDestinationDirectoryPassOneExplicitly { url } => {
            format!("无法从 {url} 推断目标目录，请明确指定").into()
        }
        Msg::WebCloneDestinationAlreadyExists { dir } => format!("克隆的目标已存在：{dir}").into(),
        Msg::WebGitStatusFailed { error } => format!("git status 失败：{error}").into(),
        Msg::WebPathRelativeInsideRepository { path } => format!("路径必须是仓库内的相对路径：{path}").into(),
        Msg::WebCannotInspectUntrackedFile { relative, error } => {
            format!("无法检查未跟踪的文件 {relative}：{error}").into()
        }
        Msg::WebUntrackedDiffRequiresRegularFileInside => "查看未跟踪文件的 diff，需要仓库内的普通文件".into(),
        Msg::WebCannotResolveRepositoryRoot { error } => format!("无法确定仓库根目录：{error}").into(),
        Msg::WebCannotResolveUntrackedFile { relative, error } => {
            format!("无法确定未跟踪文件 {relative} 的位置：{error}").into()
        }
        Msg::WebUntrackedFileResolvesOutsideRepository => "未跟踪的文件实际位于仓库之外".into(),
        Msg::WebGitDiffExited { status } => format!("git diff 退出，状态 {status}").into(),
        Msg::WebFailedRunGit { error } => format!("无法运行 git：{error}").into(),
        Msg::WebGitTimedOutAfterS { what, seconds } => {
            format!("git {what} 超过 {seconds} 秒未完成").into()
        }
        Msg::WebGitExited { status } => format!("git 退出，状态 {status}").into(),
        Msg::WebFailedWaitGit { error } => format!("等待 git 失败：{error}").into(),
        Msg::WebFailedReadGitDiff { error } => format!("读取 git diff 失败：{error}").into(),
        Msg::WebFailedStopOversizedGitDiff { error } => format!("停止过大的 git diff 失败：{error}").into(),
        Msg::WebFailedReadGitDiffError { error } => format!("读取 git diff 的错误信息失败：{error}").into(),
        Msg::WebGitDiffTimedOutAfterS { seconds } => format!("git diff 超过 {seconds} 秒未完成").into(),
        Msg::WebNoPathsGiven => "没有给出路径".into(),
        Msg::WebPathRelativeInsideRepository2 { raw } => format!("路径必须是仓库内的相对路径：{raw}").into(),
        Msg::WebAutoModeNotSavedStartupDefault => "自动模式不会保存为启动默认值".into(),
        Msg::WebModelSwitchedSavingDefaultFailed { error } => {
            format!("模型已切换，但保存为默认失败：{error}").into()
        }
        Msg::WebCompactCompletedWithoutResumableSessionSnapshot => "压缩完成，但没有可恢复的会话快照".into(),
        Msg::WebCompactFailed { error } => format!("压缩失败：{error}").into(),
        Msg::WebProviderReloadFailed { error } => format!("没能切换模型：{error}").into(),
        Msg::WebProviderDeactivationFailed { error } => format!("没能停用当前模型：{error}").into(),
        Msg::WebSnapshotRestoreFailed { error } => format!("没能恢复对话：{error}").into(),
        Msg::WebUndoFailed { error } => format!("撤销失败：{error}").into(),
        Msg::WebProviderLongerConfiguredSelectAvailableModel { provider } => {
            format!("Provider {provider} 已不在配置中。请先在对话中选择可用的模型。").into()
        }
        Msg::WebConfigSavedLiveProviderSynchronizationFailed { error } => format!("配置已保存，但当前会话还没有用上：{error}").into(),
        Msg::WebConfigSavedLiveProviderReloadFailed { error } => format!("配置已保存，但当前会话还没有用上：{error}").into(),
        Msg::WebLiveEventSerializationFailed { error } => format!("无法写出实时事件：{error}").into(),
        Msg::WebLiveStreamLaggedEventsReconnect { skipped } => {
            format!("实时事件流落后了 {skipped} 条，请重新连接").into()
        }
        Msg::WebUnknownQueueAction { value } => format!("不认识的队列操作：{value}").into(),
        Msg::WebVlProviderNotFoundConfig { vl_name } => {
            format!("配置中找不到识图 Provider「{vl_name}」").into()
        }
        Msg::WebNoVisionModelConfigured { image_rejected } => {
            format!("{image_rejected}没有配置识图模型").into()
        }
        Msg::WebVisionModelNotFound { image_rejected } => format!("{image_rejected}找不到识图模型").into(),
        Msg::WebSelectedVisionModelNotAcceptImages { image_rejected } => {
            format!("{image_rejected}所选的识图模型不接受图片").into()
        }
        Msg::WebCannotReadConfiguration { image_rejected } => {
            format!("{image_rejected}无法读取配置").into()
        }
        Msg::WebModelNotFound { image_rejected } => format!("{image_rejected}找不到模型").into(),
        Msg::WebLoadProviderConfigFailed { error } => format!("加载 Provider 配置失败：{error}").into(),
        Msg::WebProviderReloadRejected { error } => format!("没能切换模型：{error}").into(),
        Msg::WebDetermineImageInputModel { error } => format!("无法确定用哪个模型处理图片：{error}").into(),
        Msg::WebLiveSubmitRejected { error } => format!("消息没有发出：{error}").into(),
        Msg::WebRequestBodyNotRead { error } => format!("无法读取请求内容：{error}").into(),
        Msg::WebSessionIdNot { field, named } => format!("`{field}` 必须是会话 ID，不能是{named}").into(),
        Msg::WebSessionSwitchRejected { error } => format!("没能切换到这个会话：{error}").into(),
        Msg::WebProviderNotFound5 { provider } => format!("找不到 Provider {provider}").into(),
        Msg::WebProviderSessionRejected { error } => format!("没能为这个会话切换模型：{error}").into(),
        Msg::WebStopCurrentTaskBeforeChangingMode => "请先停止当前任务，再更换模式对应的模型".into(),
        Msg::WebInvalidReasoningEffort { value } => format!("reasoning_effort 无效：{value}").into(),
        Msg::WebReasoningEffortNotSupported { level, target } => {
            format!("{target} 不支持 reasoning_effort {level}").into()
        }
        Msg::WebProviderNotFound6 { target } => format!("找不到 Provider {target}").into(),
        Msg::WebReasoningEffortNotSupported2 { target } => {
            format!("{target} 不支持 reasoning_effort").into()
        }
        Msg::WebSaveProviderConfigFailed { error } => format!("保存 Provider 配置失败：{error}").into(),
        Msg::WebProviderReloadRejectedConfigRollbackFailed { error, rollback } => format!("没能切换模型（{error}），配置也没能恢复（{rollback}）").into(),
        Msg::WebUserInputRequestNotAccepted { error } => format!("回答没有送达：{error}").into(),
        Msg::WebPolicyInterventionResolutionNotAccepted { error } => format!("选择没有送达：{error}").into(),
        Msg::WebCannotBuildHttpClient2 { error } => format!("无法创建 HTTP 客户端：{error}").into(),
        Msg::WebCannotFetch { url, error } => format!("无法获取 {url}：{error}").into(),
        Msg::WebReturned { url, status } => format!("{url} 返回 {status}").into(),
        Msg::WebCannotRead { url, error } => format!("无法读取 {url}：{error}").into(),
        Msg::WebMarketDocumentOverByteLimit { max_document_bytes } => {
            format!("市场清单超过 {max_document_bytes} 字节的上限").into()
        }
        Msg::WebCannotReadNotValidUtf { url } => format!("无法读取 {url}：不是有效的 UTF-8").into(),
        Msg::WebCannotRead2 { file, error } => format!("无法读取 {file}：{error}").into(),
        Msg::WebCannotRead3 { path, error } => format!("无法读取 {path}：{error}").into(),
        Msg::WebCannotWrite { path, error } => format!("无法写入 {path}：{error}").into(),
        Msg::WebMarketNotPublishProviderCalled { name } => format!("市场里没有名为 `{name}` 的提供者").into(),
        Msg::WebMarketEntryNoDownloadLocation => "市场条目没有下载地址".into(),
        Msg::WebDownloadFailed { error } => format!("下载失败：{error}").into(),
        Msg::WebDownloadFailedHttp { status } => format!("下载失败：HTTP {status}").into(),
        Msg::WebArtifactOverByteLimit { max_artifact_bytes } => {
            format!("文件超过 {max_artifact_bytes} 字节的上限").into()
        }
        Msg::WebFileOverByteLimit { cap } => format!("文件超过 {cap} 字节的上限").into(),
        Msg::WebCannotCreate { dir, error } => format!("无法创建 {dir}：{error}").into(),
        Msg::WebMarketPublishesNoSha256 { name } => format!("市场没有公布 {name} 的 sha256").into(),
        Msg::WebSha256MismatchExpectedGot { expected, actual } => {
            format!("sha256 不符：应为 {expected}，实际 {actual}").into()
        }
        Msg::WebInstallTaskFailed { error } => format!("安装任务失败：{error}").into(),
        Msg::WebCannotCreate2 { parent, error } => format!("无法创建 {parent}：{error}").into(),
        Msg::WebCannotEncodeDataDirRegistry { error } => format!("无法写出数据目录登记：{error}").into(),
        Msg::WebInvalidPackageName { package } => format!("插件包名称无效：{package}").into(),
        Msg::WebNoCommandBuildPluginhostInstalled { package } => {
            format!("此版本没有 `{package}` 的命令（是否安装了 pluginhost？）").into()
        }
        Msg::WebCannotRun { package, error } => format!("无法运行 `{package}`：{error}").into(),
        Msg::WebPrintedNoTranscript => "没有输出转写结果".into(),
        Msg::WebExited { status } => format!("已退出，状态 {status}").into(),
        Msg::WebCannotRemove { name, error } => format!("无法删除 `{name}`：{error}").into(),
        Msg::WebProbeTaskFailed { error } => format!("检测任务失败：{error}").into(),
        Msg::WebPluginhostNotInstalledBuild => "此版本没有安装 pluginhost".into(),
        Msg::WebCannotRunPluginhost { error } => format!("无法运行 pluginhost：{error}").into(),
        Msg::WebPluginhostExited { status } => format!("pluginhost 退出，状态 {status}").into(),
        Msg::WebInvalidPackageName2 { name } => format!("插件包名称无效：{name}").into(),
        Msg::WebNotInstalled { name } => format!("没有安装 `{name}`").into(),
        Msg::WebNoPreviousVersionRollBack { name } => format!("`{name}` 没有可回退的旧版本").into(),
        Msg::WebCannotMoveAside { current, error } => format!("无法移开 {current}：{error}").into(),
        Msg::WebCannotRestorePreviousVersion { error } => format!("无法恢复旧版本：{error}").into(),
        Msg::WebCannotKeepCurrentVersion { error } => format!("无法保留当前版本：{error}").into(),
        Msg::WebRollbackTaskFailed { error } => format!("回退任务失败：{error}").into(),
        Msg::WebRemoveTaskFailed { error } => format!("删除任务失败：{error}").into(),
        Msg::WebCannotReadBundle { path, error } => format!("无法读取安装包 {path}：{error}").into(),
        Msg::WebBundleOverSizeLimit => "安装包超过大小上限".into(),
        Msg::WebBundlePathLinkNameFilePoints { path } => {
            format!("安装包路径 {path} 是一个链接：请填写它指向的文件，以保证校验的和安装的是同一份内容").into()
        }
        Msg::WebBundlePathNotRegularFile { path } => format!("安装包路径 {path} 不是普通文件").into(),
        Msg::WebBundleBytesOverByteLimit { size, max_bundle_bytes } => {
            format!("安装包有 {size} 字节，超过 {max_bundle_bytes} 字节的上限").into()
        }
        Msg::WebBundleUrlHttpsDigestTravelsPlaintext { url } => {
            format!("安装包地址必须是 https：{url}（校验值随地址一起给出，所以只有明确设置才允许明文：在 config.toml 的 `[market]` 中写 `allow_http = true`）").into()
        }
        Msg::WebBundleUrlHttps { url } => format!("安装包地址必须是 https：{url}").into(),
        Msg::WebEitherUrlPathRequired => "需要提供 `url` 或 `path`".into(),
        Msg::WebBundleBytesOverByteLimit2 { length, max_bundle_bytes } => {
            format!("安装包有 {length} 字节，超过 {max_bundle_bytes} 字节的上限").into()
        }
        Msg::WebCannotCreate3 { root, error } => format!("无法创建 {root}：{error}").into(),
        Msg::WebCannotCreateStagingDir { error } => format!("无法创建暂存目录：{error}").into(),
        Msg::WebCannotReplace { destination, error } => {
            format!("无法替换 {destination}：{error}").into()
        }
        Msg::WebCannotInstall { destination, error } => {
            format!("无法安装到 {destination}：{error}").into()
        }
        Msg::WebCannotEncodePythonLinkRegistry { error } => {
            format!("无法写出 python 链接登记：{error}").into()
        }
        Msg::WebPythonPackagesDirectoryMissingBundle { python_packages } => {
            format!("安装包中没有 python_packages 目录：{python_packages}").into()
        }
        Msg::WebCannotCreate4 { target_root, error } => {
            format!("无法创建 {target_root}：{error}").into()
        }
        Msg::WebCannotRead4 { source, error } => format!("无法读取 {source}：{error}").into(),
        Msg::WebAlreadyProvidedPackage { name, owner } => {
            format!("`{name}` 已由插件包 `{owner}` 提供").into()
        }
        Msg::WebAlreadyExistsPythonPackages { name } => {
            format!("python-packages 中已有 `{name}`").into()
        }
        Msg::WebCannotLink { name, error } => format!("无法链接 `{name}`：{error}").into(),
        Msg::WebCannotEncodeDataLinkRegistry { error } => format!("无法写出数据链接登记：{error}").into(),
        Msg::WebInvalidLinkName { name } => format!("链接名称无效：{name}").into(),
        Msg::WebLinkTargetMissingBundle { relative, name } => {
            format!("安装包中没有链接的目标：{relative}（用于 `{name}`）").into()
        }
        Msg::WebAlreadyLinkedPackage { name, owner } => {
            format!("`{name}` 已由插件包 `{owner}` 链接").into()
        }
        Msg::WebAlreadyExistsProductDirectory { name } => format!("产品目录中已有 `{name}`").into(),
        Msg::WebBundleBytesOverByteLimit3 { total, max_bundle_bytes } => {
            format!("安装包有 {total} 字节，超过 {max_bundle_bytes} 字节的上限").into()
        }
        Msg::WebReadTaskFailed { error } => format!("读取任务失败：{error}").into(),
        Msg::WebBundleNotValidTarGz { error } => format!("安装包不是有效的 .tar.gz：{error}").into(),
        Msg::WebCorruptBundleEntry { error } => format!("安装包中的条目损坏：{error}").into(),
        Msg::WebBundleMoreEntriesOverLimit { max_entries } => {
            format!("安装包的条目超过 {max_entries} 个的上限").into()
        }
        Msg::WebCorruptBundlePath { error } => format!("安装包中的路径损坏：{error}").into(),
        Msg::WebBundleEntryEscapesPackageRoot { path } => format!("安装包中的条目超出了包的根目录：{path}").into(),
        Msg::WebCannotCreate5 { target, error } => format!("无法创建 {target}：{error}").into(),
        Msg::WebCorruptBundleLink { error } => format!("安装包中的链接损坏：{error}").into(),
        Msg::WebBundleLinkNoTarget { path } => format!("安装包中的链接 {path} 没有目标").into(),
        Msg::WebBundleEntryRegularFileDirectorySymlink { path } => {
            format!("安装包中的条目 {path} 不是普通文件、目录、符号链接或硬链接").into()
        }
        Msg::WebBundleEntryBytesOverByteLimit { path, declared, max_entry_bytes } => {
            format!("安装包中的条目 {path} 有 {declared} 字节，超过 {max_entry_bytes} 字节的上限").into()
        }
        Msg::WebBundleUnpacksMoreBytes { max_unpacked_bytes } => {
            format!("安装包解压后超过 {max_unpacked_bytes} 字节").into()
        }
        Msg::WebCannotReadBundleEntry { error } => format!("无法读取安装包中的条目：{error}").into(),
        Msg::WebBundleEntryUnpacksPastByteLimit { path, cap } => {
            format!("安装包中的条目 {path} 解压后超过 {cap} 字节的上限").into()
        }
        Msg::WebCannotWrite2 { target, error } => format!("无法写入 {target}：{error}").into(),
        Msg::WebBundleLinkNoTargetCopy { relative, link } => {
            format!("安装包中的链接 {relative} -> {link} 没有可复制的目标").into()
        }
        Msg::WebBundleSymlinkEscapesPackageRoot { relative, link } => {
            format!("安装包中的符号链接超出了包的根目录：{relative} -> {link}").into()
        }
        Msg::WebCannotCreateSymlink { target, error } => {
            format!("无法创建符号链接 {target}：{error}").into()
        }
        Msg::WebCannotResolveSymlinkWithoutSymlinkSupport { relative, link } => {
            format!("不支持符号链接，无法处理 {relative} -> {link}").into()
        }
        Msg::WebCannotResolveSymlinkWithoutSymlinkSupport2 { relative, link, copy_error } => {
            format!("不支持符号链接，无法处理 {relative} -> {link}：{copy_error}").into()
        }
        Msg::WebBundleHardLinkNoSourcePath { relative } => {
            format!("安装包中的硬链接 {relative} 没有来源路径").into()
        }
        Msg::WebBundleHardLinkEscapesPackageRoot { relative, link } => {
            format!("安装包中的硬链接超出了包的根目录：{relative} -> {link}").into()
        }
        Msg::WebCannotLink2 { target, source, error } => {
            format!("无法把 {target} 链接到 {source}：{error}").into()
        }
        Msg::WebCannotLink3 { target, source, copy_error } => {
            format!("无法把 {target} 链接到 {source}：{copy_error}").into()
        }
        Msg::WebBundleNoReadablePackageJson { error } => {
            format!("安装包中没有可读取的 package.json：{error}").into()
        }
        Msg::WebPackageJsonInvalid { error } => format!("package.json 无效：{error}").into(),
        Msg::WebCannotSerializePackageJson { error } => format!("无法写出 package.json：{error}").into(),
        Msg::WebPackageNameZaZ0ZaZ0 { name } => {
            format!("插件包名称须符合 [A-Za-z0-9][A-Za-z0-9._-]*，不能以点结尾，也不能是 Windows 保留名称（CON、PRN、AUX、NUL、COM1-9、LPT1-9），得到的是 {name}").into()
        }
        Msg::WebPackageVersionEmpty => "插件包版本是空的".into(),
        Msg::WebInvalidSymbolName { symbol } => format!("符号名称无效：{symbol}").into(),
        Msg::WebAliasZaZ0ZaZ0End { alias } => {
            format!("别名须符合 [A-Za-z0-9][A-Za-z0-9._-]*，不能以点结尾，也不能是 Windows 保留名称（CON、PRN、AUX、NUL、COM1-9、LPT1-9），得到的是 {alias}").into()
        }
        Msg::WebDataDirSingleDirectoryNameGot { directory } => {
            format!("数据目录必须是单个目录名，得到的是 {directory}").into()
        }
        Msg::WebPythonPackagesRelativePathInsidePackage { python_packages } => {
            format!("python_packages 必须是包内的相对路径：{python_packages}").into()
        }
        Msg::WebLinkTargetRelativePathInsidePackage { relative, name } => {
            format!("链接目标必须是包内的相对路径：{relative}（用于 `{name}`）").into()
        }
        Msg::WebRequiresPackageNameGot { required } => {
            format!("requires 必须是插件包名称，得到的是 {required}").into()
        }
        Msg::WebPackageRequiresItself { name } => format!("插件包 {name} 依赖了自己").into(),
        Msg::WebRequiresListsTwice { required } => format!("requires 中 {required} 写了两次").into(),
        Msg::WebDigestLowercaseHexCharactersGot { path, digest } => {
            format!("{path} 的校验值必须是 64 个小写十六进制字符，得到的是 {digest}").into()
        }
        Msg::WebDigestPathRelativePackage { path } => format!("校验值的路径必须是包内的相对路径：{path}").into(),
        Msg::WebPackagePublishesDigestWhichNotLoad { name, path } => {
            format!("插件包 {name} 公布了 {path} 的校验值，但并不加载它").into()
        }
        Msg::WebEntryRelativePathInsidePackage { entry } => format!("入口必须是包内的相对路径：{entry}").into(),
        Msg::WebEntryNotExistBundle { entry } => format!("安装包中没有入口文件：{entry}").into(),
        Msg::WebLibraryRelativePathInsidePackage { library } => {
            format!("库文件必须是包内的相对路径：{library}").into()
        }
        Msg::WebCannotRead5 { library, error } => format!("无法读取 {library}：{error}").into(),
        Msg::WebDigestMismatchExpectedGot { library, expected, actual } => {
            format!("{library}：校验值不符（应为 {expected}，实际 {actual}）").into()
        }
        Msg::WebCommandHostItselfProvidesTakenOver { name } => {
            format!("`{name}` 是程序自带的命令，插件包不能接管").into()
        }
        Msg::WebAlreadyProvidedPackage2 { name, holder } => {
            format!("`{name}` 已由插件包 `{holder}` 提供").into()
        }
        Msg::WebAlreadyExistsNotLinkCannotTaken { name, bin } => {
            format!("{bin} 中已有 `{name}`，而且不是链接，因此不能接管").into()
        }
        Msg::WebCannotRemove2 { dir, error } => format!("无法删除 {dir}：{error}").into(),
        Msg::WebNoProviderConfiguredTaskCannotStart => "没有配置 Provider，任务无法开始".into(),
        Msg::WebWorkingDirectoryNotExist { working_dir } => format!("工作目录不存在：{working_dir}").into(),
        Msg::WebCannotStartRuntime { error } => format!("没能启动会话：{error}").into(),
        Msg::WebMcpNotBecomeReady { error } => format!("MCP 没有就绪：{error}").into(),
        Msg::WebCannotSubmitTaskPrompt { error } => format!("无法提交任务的提示词：{error}").into(),
        Msg::WebSnapshotUnavailable { message } => format!("快照不可用：{message}").into(),
        Msg::WebTurnEnded { reason } => format!("回合已结束：{reason}").into(),
        Msg::WebApprovalRequestSDeniedOnePresent { denied } => {
            format!("拒绝了 {denied} 个审批请求：定时运行时没有人可以批准").into()
        }
        Msg::WebSelectSessionFirst => "请先选择一个会话".into(),
        Msg::WebSessionNotFound2 => "找不到会话".into(),
        Msg::WebDirectoryExceedsEntries => "目录中的条目超过 1000 个".into(),
        Msg::WebRegularFilesPreviewed => "只能预览普通文件".into(),
        Msg::WebPreviewLimitedMib => "预览上限为 2 MiB".into(),
        Msg::WebBinaryFileCannotPreviewed => "这个二进制文件不能预览".into(),
        Msg::WebFileTooLargeDownloadBytesLimit { size, download_max_bytes } => {
            format!("文件过大，无法下载（{size} 字节，上限 {download_max_bytes}）").into()
        }
        Msg::WebRegularFilesDownloaded => "只能下载普通文件".into(),
        Msg::WebTerminalLimitReachedPerSessionPer => "终端数量已达上限（每个会话 4 个，每个后台服务 16 个）".into(),
        Msg::WebTerminalNotFound => "找不到终端".into(),
        Msg::WebExistingRegularTextFilesEdited => "只能编辑已存在的普通文本文件".into(),
        Msg::WebRegularFile => "不是普通文件".into(),
        Msg::WebEditingLimitedMib => "编辑上限为 2 MiB".into(),
        Msg::WebBinaryFilesCannotEdited => "不能编辑二进制文件".into(),
        Msg::WebGitStdoutUnavailable => "无法读取 Git 的输出".into(),
        Msg::WebGitStderrUnavailable => "无法读取 Git 的错误输出".into(),
        Msg::WebWorkspaceNotGitRepository => "这个工作区不是 Git 仓库".into(),
        Msg::WebTooManyGitFiltersDisableSafely => "Git 过滤器过多，无法安全停用".into(),
        Msg::WebMissingAdditions => "缺少新增行数".into(),
        Msg::WebMissingDeletions => "缺少删除行数".into(),
        Msg::WebMissingNumstatPath => "numstat 缺少路径".into(),
        Msg::WebMissingRenameSource => "缺少改名前的路径".into(),
        Msg::WebMissingRenameDestination => "缺少改名后的路径".into(),
        Msg::WebInvalidNumstatCount => "numstat 的行数无效".into(),
        Msg::WebUnableReadGitLineStatistics => "无法读取 Git 行数统计".into(),
        Msg::WebInvalidWorkspaceRelativeGitPath => "工作区内的 Git 路径无效".into(),
        Msg::WebInvalidGitStatusOutput => "Git 状态的输出无效".into(),
        Msg::WebGitStatusExceedsFiles => "Git 状态超过 1000 个文件".into(),
        Msg::WebUnableReadGitStatus => "无法读取 Git 状态".into(),
        Msg::WebUntrackedDiffExceedsSizeLimit => "未跟踪文件的 diff 超过大小上限".into(),
        Msg::WebUnableReadGitDiff => "无法读取 Git diff".into(),
        Msg::WebGitActionPathsStayInsideWorkspace => "Git 操作的路径必须在工作区内".into(),
        Msg::WebSelectLeastOneChangedFile => "请至少选择一个有改动的文件".into(),
        Msg::WebTooManyFilesOneGitAction => "一次 Git 操作的文件过多".into(),
        Msg::WebFilesDiscarded => "只能丢弃文件的改动".into(),
        Msg::WebDiscardingCannotLeaveWorkspace => "丢弃改动不能超出工作区".into(),
        Msg::WebUntrackedSymbolicLinkNotRemovedDiscard => "丢弃改动不会删除未跟踪的符号链接".into(),
        Msg::WebExistingFilesDiscarded => "只能丢弃已存在的文件".into(),
        Msg::WebGitChangesChangedDiscardedRefreshPanel => "Git 改动已有变化或无法丢弃，请刷新面板".into(),
        Msg::WebUnableCheckStagedFiles => "无法检查已暂存的文件".into(),
        Msg::WebRepositoryStagedFilesOutsideWorkspaceOpen => "仓库中有工作区之外的已暂存文件；请打开仓库根目录再提交".into(),
        Msg::WebMissingGitStatusPath => "Git 状态缺少路径".into(),
        Msg::WebCommitExceedsFiles => "这个提交超过 1000 个文件".into(),
        Msg::WebUnableReadCommit => "无法读取这个提交".into(),
        Msg::WebLiveRuntimeOwnedProcessTuiForce => "实时会话由终端界面持有，不会强制释放".into(),
        Msg::WebSessionNavigationFailed { error } => format!("切换会话失败：{error}").into(),
        Msg::WebSessionNotFoundCatalog { session_id } => format!("会话目录中没有会话 {session_id}").into(),
        Msg::WebSessionNotHandedTerminal { session } => format!("会话 {session} 无法交给终端").into(),
        Msg::WebSessionNotFoundCatalog2 { session } => format!("会话目录中没有会话 {session}").into(),
        Msg::WebSessionNotFound3 { session_id } => format!("找不到会话 {session_id}").into(),
        Msg::WebMcpReadinessWaitFailed { error } => format!("等待 MCP 就绪失败：{error}").into(),
        Msg::WebLiveHubJoinFailed { error } => format!("加入实时会话失败：{error}").into(),
        Msg::WebFailedUnbindPreviousLiveRuntime { error } => format!("解除原来的实时会话失败：{error}").into(),
        Msg::WebFailedSetLiveMode { error } => format!("设置实时模式失败：{error}").into(),
        Msg::WebLiveHubBindFailed { error } => format!("绑定实时会话失败：{error}").into(),
        Msg::WebHistoryChangedReopenSessionRefreshHistory => "历史已变化，请重新打开会话以刷新".into(),
        Msg::WebSessionBusy => "会话正忙".into(),
        Msg::WebLogoutFailed { error } => format!("退出登录失败：{error}").into(),
        Msg::WebCodingplanSetupFailed { error } => format!("设置 CodingPlan 失败：{error}").into(),
        Msg::WebCodingplanSetupTaskFailed { error } => {
            format!("设置 CodingPlan 的任务失败：{error}").into()
        }
        Msg::WebFailedWriteCodingplanSyncMarker { error } => {
            format!("写入 CodingPlan 同步标记失败：{error}").into()
        }
        Msg::WebCodingplanAutoSyncFailed { error } => format!("CodingPlan 自动同步失败：{error}").into(),
        Msg::WebInvalidMcpServerList => "MCP 服务器列表无效".into(),
        Msg::WebLiveSessionRequired => "需要实时会话".into(),
        Msg::WebRuntimeUnavailable { message } => format!("会话没有响应：{message}").into(),
        Msg::WebChatSessionBecameActiveWhileTurn { session_id } => {
            format!("本回合启动期间，对话会话 {session_id} 已在别处使用").into()
        }
        Msg::WebChatOperationNoLongerActive => "对话操作已不在进行".into(),
        Msg::WebSecurityStartingUnauthenticatedAuthFullAgent { bound, allow_remote_no_auth_env } => {
            format!("⚠ 安全警告：正在 {bound} 上以无身份验证方式启动（--no-auth），agent 控制、文件系统和配置的全部 API 都不需要验证身份。因为设置了 {allow_remote_no_auth_env}，所以允许这样做；请确保网络确实隔离（K8s NetworkPolicy 或专用网络），否则任何能访问此端口的人都可以读写文件、窃取 API key，并以你的身份运行任务。").into()
        }
        Msg::WebSessionCatalogCoordinatorClosed { error } => format!("会话目录服务已关闭：{error}").into(),
        Msg::WebSessionCatalogTaskFailed { error } => format!("会话目录任务失败：{error}").into(),
        Msg::WebDirectoryNotExist { resolved } => format!("目录不存在：{resolved}").into(),
        Msg::WebChanged { new_path } => format!("已切换到 {new_path}").into(),
        Msg::WebFailedListProjects { error } => format!("列出项目失败：{error}").into(),
        Msg::WebFailedUpdateWorkspace { error } => format!("更新工作区失败：{error}").into(),
        Msg::WebFailedListSessions { error } => format!("列出会话失败：{error}").into(),
        Msg::WebSessionQueryAmbiguousAcrossLocations { query, count, places } => {
            format!("会话 {query} 不明确，在 {count} 个位置都有：{places}").into()
        }
        Msg::WebFailedResolveSession { error } => format!("查找会话失败：{error}").into(),
        Msg::WebFailedReadSessionActivity { error } => format!("读取会话活动失败：{error}").into(),
        Msg::WebFailedLoadSession { error } => format!("加载会话失败：{error}").into(),
        Msg::WebSelectOneNonemptyCallIdSelect => "请选择一个非空的调用 ID，或选择回合".into(),
        Msg::WebUseTurnIdTurnIdsBoth => "turn_id 和 turn_ids 只能用一个".into(),
        Msg::WebSelectBetweenOneSixTurns => "请选择 1 到 6 个回合".into(),
        Msg::WebTranscriptUnavailable { error } => format!("会话记录不可用：{error}").into(),
        Msg::WebTranscriptTaskFailed { error } => format!("读取会话记录的任务失败：{error}").into(),
        Msg::WebSessionDisplayTranscriptTimestampsUnavailable { session_id, error } => {
            format!("[session-display] 无法读取 {session_id} 的会话时间：{error}").into()
        }
        Msg::WebPresentationReferencesMissingTurnId { turn_id } => {
            format!("显示记录引用了不存在的回合 ID {turn_id}").into()
        }
        Msg::WebFailedCreateWorkingDirectory { working_dir, error } => {
            format!("创建工作目录 {working_dir} 失败：{error}").into()
        }
        Msg::WebFailedCreateSession { error } => format!("创建会话失败：{error}").into(),
        Msg::WebFailedSaveSession { error } => format!("保存会话失败：{error}").into(),
        Msg::WebSessionCreatedLiveSwitchFailed { error } => format!("会话已创建，但没能打开：{error}").into(),
        Msg::WebUnsupportedMessageRole { role } => format!("不支持的消息角色：{role}").into(),
        Msg::WebFailedSearchSessions { error } => format!("搜索会话失败：{error}").into(),
        Msg::WebSessionDeletedSuccessfully { id } => format!("会话 {id} 已删除").into(),
        Msg::WebSessionRenamed { id, name } => format!("会话 {id} 已改名为「{name}」").into(),
        Msg::WebFailedRenameSession { error } => format!("会话改名失败：{error}").into(),
        Msg::WebNoModelSelected => "还没有可用的模型。请先登录或添加服务商。".into(),
        Msg::WebProviderNotFound7 { selection } => format!("找不到 Provider「{selection}」").into(),
        Msg::WebFailedCreateIsolatedWorkspaceDir { error } => format!("创建独立工作目录失败：{error}").into(),
        Msg::WebFailedCreateSession2 { error } => format!("创建会话失败：{error}").into(),
        Msg::WebFailedSaveSession2 { error } => format!("保存会话失败：{error}").into(),
        Msg::WebSessionNotResolved { session_id_str, error } => {
            format!("无法确定会话 {session_id_str}：{error}").into()
        }
        Msg::WebSessionNotFoundProjectBucket { session_id_str, project_bucket } => {
            format!("项目目录 {project_bucket} 中找不到会话 {session_id_str}").into()
        }
        Msg::WebSessionResolvedBucketNotLoaded { id, project_hash } => {
            format!("会话 {id} 位于 {project_hash}，但无法加载").into()
        }
        Msg::WebWarningFailedSaveNativeSessionAfter { error } => {
            format!("警告：提前停止后保存会话失败：{error}").into()
        }
        Msg::WebChatSessionStopped { session_id } => format!("对话会话 {session_id} 已停止").into(),
        Msg::WebChatSessionNotRunning { session_id } => format!("对话会话 {session_id} 没有在运行").into(),
        Msg::WebNoPortsAttempted => "没有尝试任何端口".into(),
        Msg::WebNoFreePortAfterMostAttempts { max_tries, host, start_port } => {
            format!("从 {host}:{start_port} 开始最多尝试了 {max_tries} 次，没有可用的端口").into()
        }
        Msg::WebFailedBindSystemAssignedPort { error } => format!("绑定系统分配的端口失败：{error}").into(),
        Msg::WebWebuiServerError { error } => format!("网页服务出错：{error}").into(),
        Msg::WebAppServerError { error } => format!("应用服务出错：{error}").into(),
        Msg::WebRefusingBrowseFolderPickerWorksYour { what } => {
            format!("不能浏览 {what}：文件夹选择器只用于你自己的文件").into()
        }
        Msg::WebCannotResolveSessionWorkingDirectory { error } => {
            format!("无法确定会话的工作目录：{error}").into()
        }
        Msg::WebCannotOpenFile { error } => format!("无法打开文件：{error}").into(),
        Msg::WebFileResolutionTaskFailed { error } => format!("查找文件的任务失败：{error}").into(),
        Msg::WebRefusingCreateFolderUnder { what } => format!("不能在 {what} 下创建文件夹").into(),
        Msg::WebCannotCreateParentFolderNotExist { dir } => format!("无法创建 {dir}：上级文件夹不存在").into(),
        Msg::WebFatalFailedBind { addr, error } => format!("致命错误：无法绑定 {addr}：{error}").into(),
        Msg::WebSshAutomaticKeyLoadingFailedUse => {
            "自动加载 SSH 密钥失败。请在后台服务的环境中运行 `atomcode git-auth unlock` 检查原因；没有改为交互式询问。".into()
        }
        Msg::WebWarningBindingNonLoopbackAddressDaemon { host } => {
            format!("警告：正在绑定非本机地址「{host}」。后台服务会开放敏感接口（对话、修改文件、运行工具），请确认网络可信，或使用带身份验证的反向代理。").into()
        }
        Msg::WebGetHealthHealthCheck => "  GET    /health                        - 健康检查".into(),
        Msg::WebGetProjectGetCurrentWorkingDirectory => {
            "  GET    /project                        - 查看当前工作目录".into()
        }
        Msg::WebPostCdChangeWorkingDirectoryLike => {
            "  POST   /cd                             - 切换工作目录（同 /cd 命令）".into()
        }
        Msg::WebGetProjectsListHistoricalProjects => {
            "  GET    /projects                       - 列出用过的项目".into()
        }
        Msg::WebGetProjectsHashSessionsListSessions => {
            "  GET    /projects/:hash/sessions        - 列出项目中的会话".into()
        }
        Msg::WebGetProjectsHashSessionsIdGet => {
            "  GET    /projects/:hash/sessions/:id    - 查看会话详情".into()
        }
        Msg::WebPostProjectsHashSessionsIdRepair => {
            "  POST   /projects/:hash/sessions/:id/repair - 检查或修复会话".into()
        }
        Msg::WebGetSessionsListAllSessionsCross => {
            "  GET    /sessions                       - 列出全部会话（跨项目）".into()
        }
        Msg::WebGetSessionsSearchQKeywordSearch => {
            "  GET    /sessions/search?q=<keyword>    - 按名称搜索会话".into()
        }
        Msg::WebGetModelsListAvailableModels => {
            "  GET    /models                         - 列出可用的模型".into()
        }
        Msg::WebPostChatStreamChatResponseSse => {
            "  POST   /chat                           - 流式返回对话回复（SSE）".into()
        }
        Msg::WebGetConfigGetSanitizedConfig => {
            "  GET    /config                         - 查看隐去密钥的配置".into()
        }
        Msg::WebPostConfigReloadReloadConfigDisk => {
            "  POST   /config/reload                  - 从磁盘重新加载配置".into()
        }
        Msg::WebGetProvidersListProviders => {
            "  GET    /providers                      - 列出 Provider".into()
        }
        Msg::WebPostProvidersCreateReplaceProvider => {
            "  POST   /providers                      - 新建或替换 Provider".into()
        }
        Msg::WebPatchProvidersNamePartiallyUpdateProvider => {
            "  PATCH  /providers/:name                - 更新 Provider 的部分设置".into()
        }
        Msg::WebDeleteProvidersNameDeleteProvider => {
            "  DELETE /providers/:name                - 删除 Provider".into()
        }
        Msg::WebPostProvidersNameDefaultSetDefault => {
            "  POST   /providers/:name/default        - 设置默认 Provider".into()
        }
        Msg::WebPatchProvidersNameThinkingUpdateThinking => {
            "  PATCH  /providers/:name/thinking       - 更新思考设置".into()
        }
        Msg::WebGetSkillsListUserInvocableSkills => {
            "  GET    /skills                         - 列出用户可调用的技能".into()
        }
        Msg::WebGetAuthStatusAuthStatus => "  GET    /auth/status                    - 登录状态".into(),
        Msg::WebPostAuthLoginStartStartOauth => {
            "  POST   /auth/login/start               - 开始 OAuth 登录".into()
        }
        Msg::WebPostAuthLoginLoginIdPoll => {
            "  POST   /auth/login/:login_id/poll      - 查询登录结果".into()
        }
        Msg::WebDeleteAuthLoginLoginIdCancel => {
            "  DELETE /auth/login/:login_id           - 取消登录".into()
        }
        Msg::WebPostCodingplanSetupRunCodingplanSetup => {
            "  POST   /codingplan/setup               - 设置 CodingPlan".into()
        }
        Msg::WebGetCodingplanUsageSummaryCodingplanQuota => {
            "  GET    /codingplan/usage/summary       - CodingPlan 额度概况".into()
        }
        Msg::WebGetCodingplanUsageDailyCodingplanDaily => {
            "  GET    /codingplan/usage/daily         - CodingPlan 每日用量".into()
        }
        Msg::WebChangeDirectoryBody => "\n切换目录的请求内容：".into(),
        Msg::WebPathPathProjectPathGoBack => {
            "  {\"path\": \"/path/to/project\"}  或 {\"path\": \"-\"} 返回上一个目录".into()
        }
        Msg::WebChatRequestBody => "\n对话的请求内容：".into(),
        Msg::WebMessageYourQuestionProviderOptional => {
            "  {\"message\": \"你的问题\", \"provider\": \"可选\"}".into()
        }
        Msg::WebFailedPublishPrivateDaemonTokenIde { path } => {
            format!("无法把后台服务的私有令牌写到 {path}。IDE 客户端需要这个文件。请检查目录权限，并使用支持 Windows ACL 的文件系统").into()
        }
        Msg::WebDiscoveryRootNotDirectory { root } => format!("查找的起点不是一个目录：{root}").into(),
        Msg::WebMissingSkillhubData => "缺少 SkillHub 数据".into(),
        Msg::WebInvalidSkillhubCatalog => "SkillHub 目录无效".into(),
        Msg::WebInvalidName => "名称无效".into(),
        Msg::WebPluginHome => "没有插件目录".into(),
        Msg::WebIndexHtmlAtomcodeWebuiDistBuild { dir } => {
            format!("{dir}（ATOMCODE_WEBUI_DIST）中没有 index.html。\n请把前端构建到这个目录，或取消这个变量以使用内置页面。\n").into()
        }

        // ── errors and notices of MCP, plugins, hooks, skills and saved sessions ──
        Msg::CapHooksInspectionFailed { error } => format!("检查钩子失败：{error}").into(),
        Msg::CapHookConfigurationChangedSelectionFoundReopen => {
            "钩子配置已变化，或找不到所选的钩子；请重新打开 /hooks".into()
        }
        Msg::CapUnknownHooksAction => "不认识的钩子操作".into(),
        Msg::CapDisabledUnknownEventUnauthorizedProjectHooks => "已停用、事件不认识或未授权的项目钩子不能测试".into(),
        Msg::CapPluginHookNeedsBashInstallGit => {
            "这个插件钩子需要 bash；请安装 Git for Windows（WSL 无法运行它）".into()
        }
        Msg::CapPluginInterpreterFoundAbsolutePathDirectory => "在 PATH 的绝对路径目录中找不到插件的解释器".into(),
        Msg::CapPluginContentCannotVerified { error } => format!("无法核实插件内容：{error}").into(),
        Msg::CapPluginContentChangedSinceAuthorizationReload => "授权之后插件内容有变化；请重新加载并再次信任这个插件".into(),
        Msg::CapPluginHooksRequireScriptEntryPoint => "插件钩子必须以脚本为入口，不能使用 shell 表达式".into(),
        Msg::CapUnclosedQuotePluginHook => "插件钩子中的引号没有闭合".into(),
        Msg::CapEmptyPluginHookCommand => "插件钩子的命令是空的".into(),
        Msg::CapPluginHookArgumentsCannotContainNul => "插件钩子的参数不能包含 NUL".into(),
        Msg::CapPluginHookInterpreterRequiresScript => "插件钩子的解释器后面需要写脚本".into(),
        Msg::CapPluginHookScriptRelativePluginDirectory => "插件钩子的脚本必须是插件目录内的相对路径".into(),
        Msg::CapPluginHookScriptEscapesPluginDirectory => "插件钩子的脚本超出了插件目录，或者不是文件".into(),
        Msg::CapPluginHookEntryPointsResideGit => "插件钩子的入口不能放在受信任内容之外的 Git 元数据中".into(),
        Msg::CapPluginBatchHooksRequireSupportedScript => "插件的批处理钩子需要受支持的脚本解释器".into(),
        Msg::CapPluginVerificationFailed { error } => format!("核实插件失败：{error}").into(),
        Msg::CapPluginVerificationTimedOutHookExecuted => "核实插件超时；没有运行钩子".into(),
        Msg::CapPluginHookRejected { reason } => format!("插件钩子被拒绝：{reason}").into(),
        Msg::CapRequireApprovalHookRequiresEnabledCatch { path, status } => {
            format!("--require-approval-hook 要求 {path} 中启用一个匹配全部工具、且 required_approval 的 PreToolUse 钩子（{status}）").into()
        }
        Msg::CapFailedRead { hosted_user_config } => format!("读取 {hosted_user_config} 失败").into(),
        Msg::CapMcpServerNameNotEmpty => "MCP 服务器名称不能为空".into(),
        Msg::CapMcpServerNotDefined { server_key, hosted_user_config } => {
            format!("{hosted_user_config} 中没有定义 MCP 服务器「{server_key}」").into()
        }
        Msg::CapDriverSuppliedMcpServerConfigFile => "由启动程序提供的 MCP 服务器没有可编辑的配置文件".into(),
        Msg::CapFailedWriteMcpConfig { path } => format!("把 MCP 配置写入 {path} 失败").into(),
        Msg::CapMcpConfigRootJsonObject => "MCP 配置的最外层必须是 JSON 对象".into(),
        Msg::CapMcpServerNotDefined2 { server_key, origin } => {
            format!("{origin} 中没有定义 MCP 服务器「{server_key}」").into()
        }
        Msg::CapMcpServerEntryNotObject { server_key } => {
            format!("MCP 服务器「{server_key}」的条目不是一个对象").into()
        }
        Msg::CapFailedSerializeMcpConfig => "生成 MCP 配置失败".into(),
        Msg::CapFailedReadMcpConfig { path } => format!("从 {path} 读取 MCP 配置失败").into(),
        Msg::CapContainsCommentsRewritingDeleteThemEdit { origin } => {
            format!("{origin} 中有注释，重写会把它们删掉。请手动编辑这个文件，或删除注释后重试。").into()
        }
        Msg::CapFailedParseMcpConfigJson { origin } => {
            format!("解析 {origin} 中的 MCP 配置 JSON 失败").into()
        }
        Msg::CapFailedParseMcpConfig { origin } => format!("解析 {origin} 中的 MCP 配置失败").into(),
        Msg::CapMcpServerEitherCommandStdioUrl { name } => {
            format!("MCP 服务器「{name}」必须有 'command'（stdio）或 'url'（http）").into()
        }
        Msg::CapMcpServerUnsupportedAuthType { name, value } => {
            format!("MCP 服务器「{name}」的 auth.type「{value}」不受支持").into()
        }
        Msg::CapServerNameHttpsUrlRequired => "需要服务器名称和 HTTPS 地址".into(),
        Msg::CapJsonObject { key } => format!("{key} 必须是一个 JSON 对象").into(),
        Msg::CapMcpServerAlreadyExistsConfigurationPreserved { name } => {
            format!("MCP 服务器「{name}」已存在；原来的配置没有改动").into()
        }
        Msg::CapCommandNotEmpty => "命令不能为空".into(),
        Msg::CapExpectedHttpSMcpUrl => "需要 HTTP(S) 的 MCP 地址".into(),
        Msg::CapExpectedHttpSMcpUrlWithout => "需要不带账号密码的 HTTP(S) MCP 地址".into(),
        Msg::CapRefusingReplaceSymlinkedMcpConfig => "MCP 配置是符号链接，不能替换".into(),
        Msg::CapFailedConfigureHttpMcpServer { path } => {
            format!("在 {path} 中设置 HTTP MCP 服务器失败").into()
        }
        Msg::CapUrlNotEmpty => "url 不能为空".into(),
        Msg::CapProviderNotEmpty => "provider 不能为空".into(),
        Msg::CapNotObject { key } => format!("{key} 不是一个对象").into(),
        Msg::CapMcpServerNotDefined3 { server, origin } => {
            format!("{origin} 中没有定义 MCP 服务器「{server}」").into()
        }
        Msg::CapServerEntryNotObject { server } => format!("服务器「{server}」的条目不是一个对象").into(),
        Msg::CapAutoapproveNotArray => "autoApprove 不是一个数组".into(),
        Msg::CapFailedBuildMcpOauthHttpClient => "创建 MCP OAuth HTTP 客户端失败".into(),
        Msg::CapFailedRead2 { hosted_tokens } => format!("读取 {hosted_tokens} 失败").into(),
        Msg::CapFailedRead3 { path } => format!("读取 {path} 失败").into(),
        Msg::CapInvalid { path } => format!("{path} 无效").into(),
        Msg::CapFailedOpenLock { path } => format!("打开 {path} 的锁失败").into(),
        Msg::CapFailedLock { path } => format!("锁定 {path} 失败").into(),
        Msg::CapFailedWrite { path } => format!("写入 {path} 失败").into(),
        Msg::CapFailedSerializeMcpAuth => "生成 MCP 登录信息失败".into(),
        Msg::CapMcpServerOauthTokenExpiredRefresh { server_name } => {
            format!("MCP 服务器 {server_name} 的 OAuth 令牌已过期，而且没有刷新令牌").into()
        }
        Msg::CapMcpServerOauthTokenExpiredSaved { server_name } => {
            format!("MCP 服务器 {server_name} 的 OAuth 令牌已过期，而且没有保存令牌接口地址").into()
        }
        Msg::CapMcpServerOauthTokenExpiredSaved2 { server_name } => {
            format!("MCP 服务器 {server_name} 的 OAuth 令牌已过期，而且没有保存 client id").into()
        }
        Msg::CapFailedRefreshMcpOauthToken => "刷新 MCP OAuth 令牌失败".into(),
        Msg::CapMcpOauthRefreshFailedHttp { status } => {
            format!("刷新 MCP OAuth 失败：HTTP {status}").into()
        }
        Msg::CapFailedParseMcpOauthRefreshResponse => "解析 MCP OAuth 的刷新响应失败".into(),
        Msg::CapMcpServerHttpUseOauthAuth { name } => {
            format!("MCP 服务器「{name}」使用 HTTP，但不需要 OAuth 登录").into()
        }
        Msg::CapMcpServerUsesStdioOauthLogin { name } => {
            format!("MCP 服务器「{name}」使用 stdio；OAuth 登录只适用于 HTTP 的 MCP 服务器").into()
        }
        Msg::CapInvalidOauthAuthorizationEndpoint => "OAuth 授权地址无效".into(),
        Msg::CapOauthStateMismatch => "OAuth 的 state 不一致".into(),
        Msg::CapFailedExchangeMcpOauthCode => "换取 MCP OAuth 令牌失败".into(),
        Msg::CapMcpOauthTokenExchangeFailedHttp { status } => {
            format!("换取 MCP OAuth 令牌失败：HTTP {status}").into()
        }
        Msg::CapFailedParseMcpOauthTokenResponse => "解析 MCP OAuth 的令牌响应失败".into(),
        Msg::CapGithubOauthClientIdRequired => "需要 GitHub OAuth 的 client id".into(),
        Msg::CapGithubMcpOauthBringYourOwn { server_name } => {
            format!("GitHub MCP OAuth（使用你自己的 GitHub OAuth App）需要 --client-secret-env，或 mcp.json 中的 auth.client_secret_env。\n如果「{server_name}」是标准的远程 MCP 服务器（大多数都是），一般不需要走这个流程：去掉 --provider/--client-id（以及 mcp.json 中的 `provider`/`client_id` 字段），运行 `atomcode mcp login {server_name}` 即可。它会自动发现 OAuth（RFC 9728/8414）并动态注册客户端（RFC 7591），不需要客户端密钥。").into()
        }
        Msg::CapGithubMcpOauthClientSecretEnvironment { client_secret_env } => {
            format!("GitHub MCP OAuth 密钥所用的环境变量 {client_secret_env} 没有设置").into()
        }
        Msg::CapFailedExchangeGithubOauthCode => "换取 GitHub OAuth 令牌失败".into(),
        Msg::CapGithubOauthTokenExchangeFailedHttp { status } => {
            format!("换取 GitHub OAuth 令牌失败：HTTP {status}").into()
        }
        Msg::CapFailedParseGithubOauthTokenResponse => "解析 GitHub OAuth 的令牌响应失败".into(),
        Msg::CapMcpOauthRequestFailed { what, url } => {
            format!("MCP OAuth 的 {what} 请求失败，地址为 {url}").into()
        }
        Msg::CapReachNetworkLooksUnreachableHereHost { host } => {
            format!("连不上 {host}：当前网络似乎无法访问它，或者访问它需要代理（设置 HTTPS_PROXY；要停用代理则设置 ATOMCODE_PROXY_MODE=no_proxy）").into()
        }
        Msg::CapMcpOauthNoUrlCandidateTry { what } => format!("MCP OAuth：没有可以尝试的 {what} 地址").into(),
        Msg::CapMcpOauthResourceMetadataAuthorizationServers => {
            "MCP OAuth 的资源信息中没有 authorization_servers".into()
        }
        Msg::CapAddClientId { register, name, user_dir, entry } => {
            format!("{register}\n然后把它的 client id 写到 {user_dir} 中的 \"{name}\"：\n{entry}").into()
        }
        Msg::CapAddClientIdMcpJsonProject { register, name, entry } => {
            format!("{register}\n然后把它的 client id 写到项目根目录 .mcp.json 中的 \"{name}\"：\n{entry}").into()
        }
        Msg::CapSuppliedClientStartedSessionReadFile { name } => {
            format!("「{name}」由启动这个会话的客户端提供，不是从文件读取的：需要由那个客户端为它提供预先注册的 auth.client_id。").into()
        }
        Msg::CapMcpOauthNeedsPreRegisteredClient { name, user_dir } => {
            format!("「{name}」的 MCP OAuth 需要预先注册的 client_id：它的授权服务器不支持动态注册客户端（RFC 7591）。\n{user_dir}").into()
        }
        Msg::CapFailedDynamicallyRegisterMcpOauthClient => "动态注册 MCP OAuth 客户端失败".into(),
        Msg::CapMcpOauthDynamicClientRegistrationFailed { name, status, user_dir, body } => {
            format!("为「{name}」动态注册 MCP OAuth 客户端失败：HTTP {status}，授权服务器拒绝了请求。\n{user_dir}\n响应：{body}").into()
        }
        Msg::CapMcpOauthDynamicClientRegistrationFailed2 { status, body } => {
            format!("动态注册 MCP OAuth 客户端失败：HTTP {status}\n响应：{body}").into()
        }
        Msg::CapFailedParseMcpOauthDynamicClient => "解析 MCP OAuth 动态注册的响应失败".into(),
        Msg::CapFailedBindLocalOauthCallbackListener => "绑定本机 OAuth 回调端口失败".into(),
        Msg::CapFailedAcceptOauthCallback => "接收 OAuth 回调失败".into(),
        Msg::CapFailedPollOauthCallbackListener => "检查 OAuth 回调端口失败".into(),
        Msg::CapFailedReadOauthCallback => "读取 OAuth 回调失败".into(),
        Msg::CapMcpOauthLoginCancelledBeforeBrowser => "MCP OAuth 登录在浏览器返回之前已取消".into(),
        Msg::CapMcpOauthLoginTimedOutAfter { seconds } => {
            format!("等待浏览器 {seconds} 秒后，MCP OAuth 登录超时").into()
        }
        Msg::CapInvalidOauthCallbackRequest => "OAuth 回调请求无效".into(),
        Msg::CapInvalidOauthCallbackUrl => "OAuth 回调地址无效".into(),
        Msg::CapOauthCallbackNotIncludeCode => "OAuth 回调中没有 code".into(),
        Msg::CapOauthCallbackNotIncludeState => "OAuth 回调中没有 state".into(),
        Msg::CapAndroidOpenAuthorizationUrlShownAbove => "Android：请在浏览器中打开上面显示的授权网址".into(),
        Msg::CapNotOpenBrowserShellexecutewReturned { result } => {
            format!("无法打开浏览器：ShellExecuteW 返回 {result}").into()
        }
        Msg::CapMcpFailedLoadConfig { error } => format!("[mcp] 加载配置失败：{error}").into(),
        Msg::CapMcpWithheldUntrustedProjectServer { name } => {
            format!("[mcp] 已搁置未受信任的项目服务器：{name}").into()
        }
        Msg::CapMcpFailedConnectServer { error } => format!("[mcp] 连接服务器失败：{error}").into(),
        Msg::CapMcpRegistryShutDown => "MCP 已关闭".into(),
        Msg::CapMcpServerInitializeTimedOut { name } => format!("MCP 服务器「{name}」初始化超时").into(),
        Msg::CapChangedToolListNotRead { error } => format!("无法读取变化后的工具列表：{error}").into(),
        Msg::CapToolsListFailed { error } => format!("读取工具列表（tools/list）失败：{error}").into(),
        Msg::CapMcpFailedListTools { server_name, error } => {
            format!("[mcp] 从 {server_name} 列出工具失败：{error}").into()
        }
        Msg::CapMcpServerRequiresOauthRunAtomcode { server_name } => {
            format!("MCP 服务器 {server_name} 需要 OAuth 登录；请运行 `atomcode mcp login {server_name}` 或 `/mcp login {server_name}`").into()
        }
        Msg::CapNotRefreshLoginMcpServer { server, error } => {
            format!("无法刷新 MCP 服务器 {server} 的登录：{error}").into()
        }
        Msg::CapMcpServerOauthTokenExpiredRun { server, error } => {
            format!("MCP 服务器 {server} 的 OAuth 令牌已过期；请运行 `atomcode mcp login {server}`（{error}）").into()
        }
        Msg::CapFailedSpawnMcpServer { command } => format!("无法启动 MCP 服务器：{command}").into(),
        Msg::CapMcpServerExitedWhileStarting { status } => {
            format!("MCP 服务器在启动时退出（{status}）").into()
        }
        Msg::CapAutoInstalledPluginMarketplaceCommit { mp_name, git_commit } => {
            format!("✓ 已自动安装插件市场 `{mp_name}`（提交 {git_commit}）。").into()
        }
        Msg::CapMarketplaceInstalledYetRunPluginMarketplace { url, error } => {
            format!("插件市场 `{url}` 还没有安装；需要时请运行 `/plugin marketplace add {url}`。原因：{error}").into()
        }
        Msg::CapInstalledPluginMarketplace { plugin, marketplace, mp_name } => {
            format!("  ✓ 已从市场 `{mp_name}` 安装插件 `{plugin}@{marketplace}`。").into()
        }
        Msg::CapAutoInstallPluginFailed { plugin, mp_name, error } => {
            format!("自动安装插件 `{plugin}@{mp_name}` 失败：{error}").into()
        }
        Msg::CapNotEnumerateMarketplacesAutoUpdate { error } => {
            format!("无法列出要自动更新的市场：{error}").into()
        }
        Msg::CapUpdatedMarketplace { name, git_commit, git_commit2 } => {
            format!("✓ 已更新市场 `{name}`（{git_commit} → {git_commit2}）。").into()
        }
        Msg::CapAutoUpdateMarketplaceFailed { name, error } => {
            format!("⚠ 自动更新市场 `{name}` 失败：{error}").into()
        }
        Msg::CapAutoUpdateMarketplaceFailed2 { name, reason } => {
            format!("自动更新市场 `{name}` 失败：{reason}").into()
        }
        Msg::CapAutoUpdateSkippedMarketplacesSeeLog { failures, names, first_reason } => {
            format!("{failures} 个市场没有自动更新（{names}）：{first_reason}（详情见日志）").into()
        }
        Msg::CapUsePluginRelativeScriptPythonPython { event, command, error } => {
            format!("{event}：{command}：{error}；请改为用 python/python3/node/sh/bash 运行插件目录内的脚本").into()
        }
        Msg::CapPluginPathsUtf => "插件路径必须是 UTF-8 编码".into(),
        Msg::CapPluginDirectoryCannotRead => "无法读取插件目录".into(),
        Msg::CapPluginHomeNotConfigured => "没有配置插件目录".into(),
        Msg::CapSerializeTrustMap => "生成信任记录失败".into(),
        Msg::CapWriteTrustStore => "写入信任记录失败".into(),
        Msg::CapNoPluginHome => "没有插件目录".into(),
        Msg::CapPluginInstallDirAlreadyExistsRegistered { target_abs } => {
            format!("插件安装目录已存在，而且已登记：{target_abs}").into()
        }
        Msg::CapFailedRemoveStaleInstallDir { target_abs } => {
            format!("删除残留的安装目录 {target_abs} 失败").into()
        }
        Msg::CapClone { url } => format!("克隆 {url}").into(),
        Msg::CapGitSubdirClone { url, path } => format!("git-subdir 克隆 {url}（{path}）").into(),
        Msg::CapCopy { src } => format!("复制 {src}").into(),
        Msg::CapGitSubdirSourceEmptyPath => "git-subdir 来源的路径是空的".into(),
        Msg::CapGitSubdirClone2 => "git-subdir 克隆".into(),
        Msg::CapSpawnGitSparseCheckout => "启动 git sparse-checkout".into(),
        Msg::CapGitSparseCheckoutFailed { stderr } => {
            format!("git sparse-checkout 失败：{stderr}").into()
        }
        Msg::CapSpawnGitCheckoutGitSubdir => "启动 git checkout（git-subdir）".into(),
        Msg::CapGitCheckoutFailed { stderr } => format!("git checkout 失败：{stderr}").into(),
        Msg::CapGitSubdirPathNotFoundRepo { sub, clone_url } => {
            format!("仓库 {clone_url} 中找不到 git-subdir 路径 `{sub}`").into()
        }
        Msg::CapGithubRepoOwnerNameFormGot { repo } => {
            format!("GitHub 仓库必须写成 `owner/name`，得到的是 `{repo}`").into()
        }
        Msg::CapGithubRepoContainsDisallowedCharacters { repo } => {
            format!("GitHub 仓库 `{repo}` 中有不允许的字符").into()
        }
        Msg::CapGithubRepoSegmentNotStart { repo } => {
            format!("GitHub 仓库 `{repo}` 的各段都不能以 '-' 开头").into()
        }
        Msg::CapNoHomeDirExpand => "找不到用户主目录，无法展开 `~`".into(),
        Msg::CapLocalPluginSourceNotExist { expanded } => format!("本地插件来源不存在：{expanded}").into(),
        Msg::CapInvalidPluginCopyDestination => "插件复制的目标无效".into(),
        Msg::CapSymbolicLinksNotSupportedPluginCopies { src } => {
            format!("复制插件时不支持符号链接：{src}").into()
        }
        Msg::CapPluginCopySourceNotDirectory { src } => format!("复制插件的来源不是一个目录：{src}").into(),
        Msg::CapPluginCopySourceDestinationOverlap { src, dst } => {
            format!("复制插件的来源和目标重叠：{src} -> {dst}").into()
        }
        Msg::CapPluginCopyDestinationAlreadyExists { dst } => format!("复制插件的目标已存在：{dst}").into(),
        Msg::CapPluginCopyDestinationNoParent => "复制插件的目标没有上级目录".into(),
        Msg::CapSymbolicLinksNotSupportedPluginCopies2 { from } => {
            format!("复制插件时不支持符号链接：{from}").into()
        }
        Msg::CapUnsupportedFileTypePluginCopy { from } => format!("复制插件时遇到不支持的文件类型：{from}").into(),
        Msg::CapActivatePluginCopy { dst } => format!("启用复制好的插件 {dst}").into(),
        Msg::CapSpawnGitCheckout => "启动 git checkout".into(),
        Msg::CapGitCheckoutFailed2 { rev, stderr } => {
            format!("git checkout {rev} 失败：{stderr}").into()
        }
        Msg::CapPluginSourcePathContainsDisallowedComponents { source } => {
            format!("插件来源路径「{source}」中有不允许的部分").into()
        }
        Msg::CapMarketplaceNotRegistered { marketplace } => {
            format!("市场 `{marketplace}` 没有登记").into()
        }
        Msg::CapPluginNotFoundMarketplace { plugin, marketplace } => {
            format!("市场 `{marketplace}` 中找不到插件 `{plugin}`").into()
        }
        Msg::CapMarketplaceCloneMissingRunPluginUpdate { marketplace } => {
            format!("市场 `{marketplace}` 的本地副本不见了；请运行 `/plugin update {marketplace}` 恢复").into()
        }
        Msg::CapPluginMissingManifest { plugin } => format!("清单中没有插件 `{plugin}`").into(),
        Msg::CapPluginNameSanitizedEmptyString { plugin } => {
            format!("插件名称 `{plugin}` 去掉无效字符后是空的").into()
        }
        Msg::CapPluginUsesUnsupportedSourceTypeInstalled { plugin, raw } => {
            format!("插件 `{plugin}` 的来源类型不受支持，此版本无法安装：{raw}").into()
        }
        Msg::CapCannotDetermineCurrentWorkingDirectory => "无法确定当前工作目录".into(),
        Msg::CapNoProjectPluginsRootScope { scope } => format!("作用域 {scope} 没有项目插件目录").into(),
        Msg::CapPluginSourceDirectoryNotExist { source_abs } => {
            format!("插件的来源目录不存在：{source_abs}").into()
        }
        Msg::CapNoProjectStateFileScope { scope } => format!("作用域 {scope} 没有项目状态文件").into(),
        Msg::CapPluginAlreadyInstalledProject { dest_abs } => {
            format!("插件已安装在项目的 {dest_abs}").into()
        }
        Msg::CapFailedRemoveStaleProjectInstallDir { dest_abs } => {
            format!("删除项目中残留的安装目录 {dest_abs} 失败").into()
        }
        Msg::CapCopyPluginProjectDir { dest_abs } => format!("把插件复制到项目目录 {dest_abs}").into(),
        Msg::CapPluginAlreadyInstalledProjectScope { id, scope } => {
            format!("插件 `{id}` 已安装在项目作用域 {scope}").into()
        }
        Msg::CapInvalidPluginMarketplaceKey => "插件或市场的名称无效".into(),
        Msg::CapNoPluginState => "没有插件记录".into(),
        Msg::CapPluginNotInstalled => "插件没有安装".into(),
        Msg::CapUnknownMarketplace => "不认识的市场".into(),
        Msg::CapPluginMissingMarketplace => "市场中没有这个插件".into(),
        Msg::CapInstallationChangedDuringRefresh => "刷新期间安装内容有变化".into(),
        Msg::CapPluginFilesMissingMarketplace => "市场中缺少插件文件".into(),
        Msg::CapMissingPluginParent => "插件没有上级目录".into(),
        Msg::CapPluginFilesMissingDownload => "下载的内容中缺少插件文件".into(),
        Msg::CapNotRestorePreviousPlugin { saved, error } => {
            format!("无法从 {saved} 恢复之前的插件：{error}").into()
        }
        Msg::CapUnsupportedPluginSource => "不支持的插件来源".into(),
        Msg::CapReCloneMarketplace { marketplace } => format!("重新克隆市场 `{marketplace}`").into(),
        Msg::CapPluginNotInstalled2 { id } => format!("插件 `{id}` 没有安装").into(),
        Msg::CapPluginNotInstalledProjectScope { id, scope } => {
            format!("插件 `{id}` 没有安装在项目作用域 {scope}").into()
        }
        Msg::CapRead { path } => format!("读取 {path}").into(),
        Msg::CapParse { path } => format!("解析 {path}").into(),
        Msg::CapSpawnGit => "启动 git".into(),
        Msg::CapVersionExitedError { name } => format!("`{name} --version` 执行出错").into(),
        Msg::CapMarketplaceNameSanitizedEmptyString { raw_mp_name } => {
            format!("市场名称 `{raw_mp_name}` 去掉无效字符后是空的").into()
        }
        Msg::CapMarketplaceAlreadyExistsRemoveFirst { mp_name } => {
            format!("市场 `{mp_name}` 已存在，请先移除").into()
        }
        Msg::CapDirectoryAlreadyExistsRegisteredRemoveManually { target } => {
            format!("目录 {target} 已存在但没有登记，请手动删除").into()
        }
        Msg::CapRename { tmp_dir, target, error } => {
            format!("把 {tmp_dir} 改名为 {target}：{error}").into()
        }
        Msg::CapSpawnGitClone => "启动 git clone".into(),
        Msg::CapGitCloneFailed { stderr } => format!("git clone 失败：{stderr}").into(),
        Msg::CapMarketplaceFoundOnPlatform { given, url } => {
            format!("GitHub 上找不到 `{given}`，或者没有权限查看。{url} 有同名仓库，作者不一定相同，所以没有自动添加。").into()
        }
        Msg::CapMarketplaceNotOnGithub { given, host } => {
            format!("GitHub 上找不到 `{given}`，或者没有权限查看；{host} 上也没有找到。请检查名称；私有仓库请用 SSH 地址（git@…），其他平台请写出域名，例如 `gitee.com/{given}`。").into()
        }
        Msg::CapMarketplaceLookedUpOnGithub { error, given, host } => {
            format!("{error}\n`{given}` 是按 GitHub 仓库查找的；{host} 上的仓库请写成 `{host}/{given}`。").into()
        }
        Msg::CapSpawnGitPull => "启动 git pull".into(),
        Msg::CapGitPullFailed { stderr } => format!("git pull 失败：{stderr}").into(),
        Msg::CapSpawnGitRevParse => "启动 git rev-parse".into(),
        Msg::CapGitRevParseFailed { stderr } => format!("git rev-parse 失败：{stderr}").into(),
        Msg::CapSpawnGitLsRemote => "启动 git ls-remote".into(),
        Msg::CapGitLsRemoteFailed { stderr } => format!("git ls-remote 失败：{stderr}").into(),
        Msg::CapGitLsRemoteReturnedHeadSha => "git ls-remote 没有返回 HEAD 的 sha".into(),
        Msg::CapMarketplaceNotFound { name } => format!("找不到市场 `{name}`").into(),
        Msg::CapMarketplaceInstalledPluginsUninstallThemFirst { name } => {
            format!("市场 `{name}` 中有已安装的插件，请先卸载它们").into()
        }
        Msg::CapReCloneMarketplace2 { name } => format!("重新克隆市场 `{name}`").into(),
        Msg::CapMalformedGitUrl { url } => format!("Git 地址格式错误：{url}").into(),
        Msg::CapUnsupportedMalformedGitUrl { url } => format!("Git 地址不受支持或格式错误：{url}").into(),
        Msg::CapGitUrlMissingHost { url } => format!("Git 地址缺少主机名：{url}").into(),
        Msg::CapGitUrlMissingRepositoryPath { url } => format!("Git 地址缺少仓库路径：{url}").into(),
        Msg::CapUnsupportedGitUrlScheme { scheme } => format!("不支持的 Git 地址协议：{scheme}").into(),
        Msg::CapCannotInferNameUrl { url } => format!("无法从地址推断名称：{url}").into(),
        Msg::CapCannotAuthorize { what } => format!("无法授权 {what}").into(),
        Msg::CapModelUsageNotPersistedCostIncomplete { error } => {
            format!("模型用量没能保存，/cost 可能不完整：{error}").into()
        }
        Msg::CapUnsupportedVersionExpected { version, inflight_snapshot_version } => {
            format!("不支持的版本 {version}（应为 {inflight_snapshot_version}）").into()
        }
        Msg::CapPromptSessionAnsweringWhenStoppedRead { id, error } => {
            format!("会话 {id} 停止时正在回答的提示词无法读取，已丢弃：{error}").into()
        }
        Msg::CapStaleUnsafeCheckpointSessionReplayedCommitted { id } => {
            format!("会话 {id} 有一个过时或不安全的检查点，没有重发；已提交的对话都还在").into()
        }
        Msg::CapPendingReplaySessionReadRetractionAny { id, error } => {
            format!("会话 {id} 等待重发的内容无法读取；如果其中有撤回操作，也不会重发：{error}").into()
        }
        Msg::CapPreviousRunSessionStoppedMidTurn { id, turn } => {
            format!("会话 {id} 上次运行在回合中途停止：没有回合 {turn} 结束的记录，因此继续时这个回合是未完成的").into()
        }
        Msg::CapPromptSessionAcceptedBeforeTurnAnswered { id, error } => {
            format!("会话 {id} 停止前收到、还没有回答的提示词，无法标记为待重发：{error}").into()
        }
        Msg::CapFileIdNotMatchStoredId { id, other } => {
            format!("文件 ID {id} 与保存的 ID {other} 不一致").into()
        }
        Msg::CapLeaseIdMatchImportedMetaId { id, other } => {
            format!("使用权 ID {id} 与导入的会话 ID {other} 不一致").into()
        }
        Msg::CapHeaderBelongsDifferentSession { path } => format!("{path}：文件头属于另一个会话").into(),
        Msg::CapNativeSessionSidecarsNoMetadata { key } => format!("会话 {key} 有附属文件，但没有会话信息").into(),
        Msg::CapFileIdNotMatchStoredId2 { expected_id, id } => {
            format!("文件 ID {expected_id} 与保存的 ID {id} 不一致").into()
        }
        Msg::CapTimestampSecondsNotFitEpochMilliseconds { seconds } => {
            format!("时间戳 {seconds} 秒超出了毫秒时间的范围").into()
        }
        Msg::CapMutationChangedSessionId { expected, id } => {
            format!("修改把会话 ID 从 {expected} 变成了 {id}").into()
        }
        Msg::CapBelongsUidUidRunsTakeBack { at, owner, me, group } => {
            format!("{at} 属于 uid {owner}，不属于当前运行的 uid {me}；要取回请运行：sudo chown -R {me}:{group} {at}").into()
        }
        Msg::CapBelongsUidNotUidRuns { at, owner, me } => {
            format!("{at} 属于 uid {owner}，不属于当前运行的 uid {me}").into()
        }
        Msg::CapNotWritableModeFixChmod { at, mode, bits } => {
            format!("{at} 不可写（权限 {mode}）；要修复请运行：chmod {bits} {at}").into()
        }
        Msg::CapWorkspaceBaselineTurnMissing { turn_id } => format!("缺少回合 {turn_id} 的工作区基准").into(),
        Msg::CapCodeRewindTurnUnavailableWorkspaceSnapshot { turn_id } => {
            format!("回合 {turn_id} 的代码无法回退：缺少工作区快照").into()
        }
        Msg::CapRewindPointNoLongerAvailable { turn_id } => format!("回退点 {turn_id} 已不可用").into(),
        Msg::CapNotClearRecoveryJournal { clear } => format!("无法清除恢复记录：{clear}").into(),
        Msg::CapRewindReceiptBelongsSessionNot { session_id, session_id2 } => {
            format!("回退记录属于会话 {session_id}，不是 {session_id2}").into()
        }
        Msg::CapPendingRewindTransactionUnreadable { error } => {
            format!("未完成的回退记录无法读取：{error}").into()
        }
        Msg::CapPendingRewindRecoveryFailed { error } => format!("恢复未完成的回退失败：{error}").into(),
        Msg::CapTurnSavedLastSavedStateIntact { error } => {
            format!("这个回合没能保存（{error}）；上次保存的状态完好，请解决问题后重试").into()
        }
        Msg::CapCompactionSavedLastSavedStateIntact { error } => {
            format!("压缩结果没能保存（{error}）；上次保存的状态完好，请解决问题后重新压缩").into()
        }
        Msg::CapTurnSPromptCheckpointedCrashNow { error } => {
            format!("这个回合的提示词没能写入检查点（{error}）；如果现在崩溃，它会丢失").into()
        }
        Msg::CapTurnSCheckpointUpdatedResumeAfter { error } => {
            format!("这个回合的检查点没能更新（{error}）；崩溃后恢复时，可能会再次提供这条提示词").into()
        }
        Msg::CapTurnSRewindPointSavedRewind { error } => {
            format!("这个回合的回退点没能保存（{error}）；`/rewind` 中不会出现它").into()
        }
        Msg::CapUnsupportedVersionMaximum { version, ledger_version } => {
            format!("不支持的版本 {version}（最高 {ledger_version}）").into()
        }
        Msg::CapMoreRewindPoints => "回退点超过 100 个".into(),
        Msg::CapInvalidRewindFileTotals => "回退的文件总数无效".into(),
        Msg::CapRewindPointOneWorkspaceTree => "回退点只有一个工作区快照".into(),
        Msg::CapRewindTurnIdsNotStrictlyIncreasing => "回退的回合 ID 没有严格递增".into(),
        Msg::CapUnsupportedVersionMaximum2 { version, transaction_version } => {
            format!("不支持的版本 {version}（最高 {transaction_version}）").into()
        }
        Msg::CapRetainedRewindPointsPrefixPreviousPoints => "保留的回退点不是原有回退点的开头部分".into(),
        Msg::CapRestoredFilesRequireRecoveryTree => "恢复的文件需要有恢复快照".into(),
        Msg::CapLegacyRewindStoreUnavailable { git_dir } => format!("{git_dir} 的旧版回退存储不可用").into(),
        Msg::CapLegacyRewindStoreMarkerUnsafe { marker } => format!("{marker} 的旧版回退存储标记不安全").into(),
        Msg::CapUnsupportedLegacyRewindStoreVersion { version } => {
            format!("不支持版本为 {version} 的旧版回退存储").into()
        }
        Msg::CapLegacyRewindOperationLockUnsafe { process_lock_path } => {
            format!("{process_lock_path} 的旧版回退操作锁不安全").into()
        }
        Msg::CapWorkspaceSnapshotObjectsMissingTurn { turn_id } => {
            format!("缺少回合 {turn_id} 的工作区快照").into()
        }
        Msg::CapSnapshotContainsMissingUnreadableObjectsWorkspace { tree } => {
            format!("快照 {tree} 中有缺失或无法读取的内容；没有恢复工作区").into()
        }
        Msg::CapLegacyMemberOccupies { session } => format!("{session} 被旧版成员占用").into(),
        Msg::CapStoredIdentityNotMatch { session } => format!("保存的身份与 {session} 不一致").into(),
        Msg::CapCreatingHeaderMeta { id, other, id3 } => {
            format!("创建 {id} 时，文件头为 {other}，会话信息为 {id3}").into()
        }
        Msg::CapAlreadyExists { existing } => format!("{existing} 已存在").into(),
        Msg::CapUnreadableLastRecord { path } => format!("{path}：最后一条记录无法读取").into(),
        Msg::CapInvalidPreviewRecord { path, index } => format!("{path}:{index}：预览记录无效").into(),
        Msg::CapSeq { path, index, seq, message } => {
            format!("{path}:{index}（seq {seq}）：{message}").into()
        }
        Msg::CapCannotCutByteLogBackBytes { path, size, mark } => {
            format!("{path}：无法把 {size} 字节的日志截回到 {mark} 字节").into()
        }
        Msg::CapMissingHeader { id } => format!("{id}：缺少文件头").into(),
        Msg::CapNoHeader { path } => format!("{path}：没有文件头").into(),
        Msg::CapEventLineExceedsSizeLimit { path } => format!("{path}：有一条事件超过大小上限").into(),
        Msg::CapCannotReadConfiguredSkillDirectory { error } => {
            format!("无法读取设置的技能目录：{error}").into()
        }
        Msg::CapSymlinkTargetMissing { reason } => format!("符号链接的目标不存在：{reason}").into(),
        Msg::CapNotRegularFile { reason } => format!("不是普通文件：{reason}").into(),
        Msg::CapUnknownToolAllowedToolsMcpPlugin { name } => {
            format!("allowed-tools 中有不认识的工具 `{name}`；这里不检查 MCP 和插件的工具").into()
        }
        Msg::CapReferencedFileNotExist { relative } => format!("引用的文件不存在：{relative}").into(),
        Msg::CapOverridden { source } => format!("被 {source} 覆盖").into(),
        Msg::CapSkillScanDepthLimitExceededMaximum { max_depth } => {
            format!("技能目录的层数超过上限（最多 {max_depth} 层）").into()
        }
        Msg::CapCannotReadSkillDirectory { error } => format!("无法读取技能目录：{error}").into(),
        Msg::CapCannotResolveSkillDirectory { error } => format!("无法确定技能目录的位置：{error}").into(),
        Msg::CapCannotReadDirectoryEntry { error } => format!("无法读取目录中的条目：{error}").into(),
        Msg::CapUnclosedAllowedToolsList => "allowed-tools 列表没有闭合".into(),
        Msg::CapUnbalancedAllowedToolsPattern => "allowed-tools 中的括号不成对".into(),
        Msg::CapEmptyAllowedToolsListEntry => "allowed-tools 列表中有空的条目".into(),
        Msg::CapUnclosedAllowedToolsPatternQuote => "allowed-tools 的规则或引号没有闭合".into(),
        Msg::CapAllowedToolsListEntriesEachName => "allowed-tools 列表的每一项只能是一个工具或一条规则".into(),
        Msg::CapInvalidAllowedToolsPattern => "allowed-tools 中的规则无效".into(),
        Msg::CapInvalidArgsValueExpectedRequiredOptional { value } => {
            format!("args 的值 `{value}` 无效（应为 `required`、`optional` 或 `none`）").into()
        }
        Msg::CapSkillNameCharacters => "技能名称须为 1–64 个字符".into(),
        Msg::CapSkillNameInvalidCharacters => "技能名称中有无效字符".into(),
        Msg::CapSkillNameBadSlashHyphenPosition => "技能名称中的斜杠或连字符位置不对".into(),
        Msg::CapSomeFilesRestoredBackupRemainsRestore { backup_dir } => {
            format!("有些文件没有恢复。备份仍在 {backup_dir}，请用 `cp -r` 手动恢复").into()
        }
        Msg::RunFollowUpPromptContainUtfBytes => "后续任务的提示词须为 1..16384 个 UTF-8 字节".into(),
        Msg::RunNewSessionFollowUpModePlan => "在新会话中运行的后续任务，模式必须是 plan 或 accept_edits".into(),
        Msg::RunExplicitFollowUpContextExceedsUtf => "附带的内容超过 65536 个 UTF-8 字节；没有截断".into(),
        Msg::RunFollowUpCwdValidUnicodeRefusing => "后续任务的工作目录必须是有效的 Unicode，不能使用会丢失内容的路径".into(),
        Msg::RunFollowUpCwdExistingAbsoluteDirectory => "后续任务的工作目录必须是已存在的绝对路径".into(),
        Msg::RunFollowUpRequiresConfiguredModelSelection => "后续任务需要先配置好模型".into(),
        Msg::RunHostSupportNewSessionFollowUps => "当前环境不支持在新会话中运行后续任务".into(),
        Msg::RunInvalidFollowUpAdmissionResponse => "后续任务的准入回应无效".into(),
        Msg::RunHostNotSupportFollowUpHistory => "当前环境不支持后续任务的历史".into(),
        Msg::CliSwitchRejectedUnexpectedReasonTryAgain => "切换因未知原因被拒绝。请重试；如果一直这样，请打开一个新会话。".into(),
        Msg::CliUndoHistoryExtendFarRequestedAvailable { requested, available } => format!("撤销记录没有那么多：要求 {requested} 步，可用 {available} 步。请减少步数后重试。").into(),
        Msg::CliModelProviderUnavailableCheckProviderSetup => "模型 Provider 不可用。请检查 Provider 设置后重试。".into(),
        Msg::CliConfiguredModelProviderNotSupportedBuild => "此版本不支持所配置的模型 Provider。".into(),
        Msg::CliModelProviderNeedsAuthenticationSignSet => "模型 Provider 需要身份验证。请先登录或设置凭据，再重试。".into(),
        Msg::CliModelProviderConfiguredConfigureOneTry => "没有配置模型 Provider。请先配置，再尝试切换。".into(),
        Msg::CliSessionSwitchCancelledBeforeFinished => "切换会话在完成之前已取消。".into(),
        Msg::CliSessionAlreadyOpenAnotherAtomcodeWindow { id } => format!("会话 {id} 已在另一个 AtomCode 窗口中打开；请先在那边关闭，再切换。").into(),
        Msg::CliSessionFoundOneSessionsInvolvedSwitch => "找不到会话：这次切换涉及的某个会话已不可用。请刷新会话列表后重试。".into(),
        Msg::CliSessionSProjectDirectoryUnavailableBelongs => "会话的项目目录不可用，或属于另一个存储位置。".into(),
        Msg::CliNewRuntimeNoSession => "没能打开新会话".into(),
        Msg::CliOriginScopeDenyAllOrigins => "来源范围：禁止全部来源。".into(),
        Msg::CliOriginScopeNotEnforcedStockBackend => "来源范围：自带的后端不做限制。".into(),
        Msg::CliOriginScopeDenyAllOriginsConfigured => "来源范围：禁止全部来源（仅为配置）。".into(),
        Msg::CliDenyAllOrigins => "禁止全部来源".into(),
        Msg::CliBrowserUseDisabledConfigurationReloadBrowser => "已在配置中停用浏览器操作。请用 /browser reload 重新加载。停用不会中断或撤回已经发出的浏览器操作。".into(),
        Msg::CliEnabledConfigurationLiveConnectionNotQueried => "已在配置中启用（没有查询实时连接）".into(),
        Msg::CliDisabledConfiguration => "已在配置中停用".into(),
        Msg::CliNotConfigured => "未配置".into(),
        Msg::CliCannotReadAnswer { error } => format!("无法读取回答：{error}").into(),
        Msg::CliAccountIdAlreadyExistsNotOverwritten { name } => format!("{name}：已有这个 ID 的账号，没有覆盖").into(),
        Msg::CliEndpointSpeaksProtocolWeSupportImported { id, protocol } => format!("{id}：这个接口使用的协议 {protocol} 不受支持，没有导入").into(),
        Msg::CliNoEndpointFoundImport { id } => format!("{id}：没有找到可以导入的接口地址").into(),
        Msg::CliConfirmAccountBeforeWriting => "写入前请先确认这个账号".into(),
        Msg::CliLoadLspConfiguration => "加载 LSP 配置".into(),
        Msg::CliRequiresTrust => "需要先信任".into(),
        Msg::CliUnavailable { reason } => format!("不可用（{reason}）").into(),
        Msg::CliUsePluginInspectInstallationScopes => "请用 /plugin 查看各个安装作用域。\n".into(),
        Msg::CliDigestAppliesDshPackagesDshNpm => "--digest 只适用于 DSH 软件包（dsh:<npm 名称>）".into(),
        Msg::CliUsePluginSelectInstallationScopeRemove => "请用 /plugin 选择要移除的安装作用域。\n".into(),
        Msg::CliUninstalled2 { plugin, marketplace } => format!("  已卸载 `{plugin}@{marketplace}`").into(),
        Msg::CliApproveBuildRequiresDshInstallation => "--approve-build 需要先安装 DSH".into(),
        Msg::CliTerminatedSignal => "被信号终止".into(),
        Msg::CliExitCodeHookRequestedBlockCc => "退出码 2：钩子要求拦截（CC 约定）".into(),
        Msg::CliExitCode2 => "退出码 0".into(),
        Msg::CliTestingHook { event } => format!("\n🔧 正在测试钩子（{event}）").into(),
        Msg::CliAddedGithubOauthMcpServer { name, path } => format!("  已添加 GitHub OAuth 的 MCP 服务器 {name} → {path}").into(),
        Msg::CliAddedMcpServerHttpHeaderS { name, path, headers } => format!("  已添加 MCP 服务器 {name} → {path}（http，{headers} 个请求头）").into(),
        Msg::CliAddedMcpServerStdioArgS { name, path, target, args } => format!("  已添加 MCP 服务器 {name} → {path}（stdio：{target}，{args} 个参数）").into(),
        Msg::CliSetup { error } => format!("设置：{error}").into(),
        Msg::CliImport { error } => format!("导入：{error}").into(),
        Msg::CliRunFailedSeeExecutionSessionDetails => "运行失败，详情见执行会话".into(),
        Msg::CliRuntimeStoppedBeforeTurnTerminal => "会话在回合完成之前停止".into(),
        Msg::CliWarning { notice } => format!("警告：{notice}").into(),
        Msg::CliDefaultModel => "没有默认模型。".into(),
        Msg::CliConfiguredModels => "没有已配置的模型。".into(),
        Msg::CliUtcScheduleZone { at, time_zone } => format!("~{at}（UTC；任务时区：{time_zone}）").into(),
        Msg::CliRegistration { error } => format!("  登记：{error}").into(),
        Msg::CliSessionUsageRecordsPromptCompletionCached { reason, records, prompt, completion, cached, completion2 } => format!("会话 {reason}（{records} 条用量记录）\n输入：{prompt}  输出：{completion}  缓存：{cached}  合计：{completion2}").into(),
        Msg::CliWorkingDirectoryUnavailable2 => " [工作目录不可用]".into(),
        Msg::CliRequiresNewerAtomcode => " [需要更新版本的 AtomCode]".into(),
        Msg::CliSavedSessions => "没有保存的会话。".into(),
        Msg::CliQuotaWindowsReported => "没有返回额度窗口。".into(),
        Msg::CliUnknownCommand { name } => format!("不认识的命令：{name}").into(),
        Msg::CliMissingInstalledPackageDigest => "缺少已安装软件包的校验值".into(),
        Msg::CliCancellingSetup => "正在取消设置…".into(),
        Msg::CliSetupAlreadyFinished => "设置已经完成".into(),
        Msg::CliFailedStopSessionSharing { error } => format!("\n停止分享会话失败：{error}").into(),
        Msg::CliNoParentDir => "没有上级目录".into(),
        Msg::CliWritePath { error } => format!("写入 Path：{error}").into(),
        Msg::CliOpenEnvironmentKey { error } => format!("打开 Environment 注册表项：{error}").into(),
        Msg::CliSudoNotSupportedPlatform => "此平台不支持 sudo".into(),
        Msg::CliSudoRmFailed => "sudo rm 执行失败".into(),
        Msg::CliNotKillPid { pid } => format!("无法结束进程 {pid}").into(),
        Msg::CliNoticeMarker => "提示标记".into(),
        Msg::CliSelfUpdateRenameSlot => "自动更新改名用的临时文件".into(),
        Msg::CliSelfUpdateProbeLeftover => "自动更新检测的残留文件".into(),
        Msg::CliSelfUpdatePartialDownload => "自动更新没下载完的文件".into(),
        Msg::CliSelfUpdateBackup => "自动更新的备份".into(),
        Msg::CliVisionModelAcceptImagesVisionPreprocessor => "无法识图：模型不接受图片，也没有配置 vision_preprocessor_provider".into(),
        Msg::CliVisionModelAcceptImagesConfigurationRead => "无法识图：模型不接受图片，而且无法读取配置来查找 vision_preprocessor_provider".into(),
        Msg::ScheduleExecutionEndedBeforeTerminalResultRecorded => "执行在记录结果之前就结束了".into(),
        Msg::SchedulePreviousWorkerExitedWithoutTerminalRecord => "之前的执行程序退出时没有留下结束记录".into(),
        Msg::ScheduleAndroidSystemSchedulerAppRegisterThere => "Android 没有可供这个应用登记的系统定时器，因此没有登记可安装。任务由应用在打开期间自己运行：应用被结束时任务会停止，也不会被唤醒启动。".into(),
        Msg::ScheduleFailed { prog, stderr } => format!("{prog} 失败：{stderr}").into(),
        Msg::ScheduleLaunchAdmittedInspectTaskHistoryBefore => "任务已受理启动；请先查看任务记录，再决定是否重新运行".into(),
        Msg::ScheduleOsSchedulerUnavailable => "系统定时器不可用".into(),
        Msg::ScheduleHostLocal { offset } => format!("本机时间（{offset}）").into(),
        Msg::UpdaterSettingsCatalogueNoAutoUpdate => "设置目录中没有 `auto_update`".into(),
        Msg::UpdaterWaitingSpawnedBinaryExit => "等待新程序退出".into(),
        Msg::UpdaterFailedFetchLatestJson => "获取 latest.json 失败".into(),
        Msg::UpdaterFileHeldGuardedSecuritySoftwareAntivirus => "文件被占用或受保护：可能是安全软件（杀毒软件、受控文件夹访问），或另一个 atomcode 同时在升级。请在安全软件中允许 atomcode，关闭其他 atomcode 窗口，然后重试".into(),
        Msg::AuthTermuxDnsConfigurationNoValidNameservers => "Termux DNS 配置中没有有效的服务器".into(),
        Msg::AuthTermuxDnsConfigurationExceedsKib => "Termux DNS 配置超过 64 KiB".into(),
        Msg::AuthTermuxDnsConfigurationUnreadableCheckPrefix => "无法读取 Termux DNS 配置；请检查 PREFIX/etc/resolv.conf".into(),
        Msg::AuthInvalidTermuxDnsSearchDomain => "Termux DNS 搜索域无效".into(),
        Msg::AuthTermuxDnsNameservers => "没有 Termux DNS 服务器".into(),
        Msg::AuthInvalidTermuxDnsConfiguration => "Termux DNS 配置无效".into(),
        Msg::AuthConfirmSshAgentSystemSOpenssh => "无法确认 SSH agent 是系统的 OpenSSH agent，因此没有加载密钥，也没有保存密码。请改用 ssh-add 加载密钥".into(),
        Msg::AuthSshRegistrationCommitFailedAutomaticLoading => "保存 SSH 登记失败；自动加载仍为关闭。请重试移除，以清理钥匙串".into(),
        Msg::AuthSshRegistrationCommitFailedSavedPassphrase => "保存 SSH 登记失败；已删除保存的密码（agent 中的密钥可能会保留到移除或过期）".into(),
        Msg::AuthUseCompleteGrapeHttpsUrl => "请填写完整的 Grape HTTPS 地址".into(),
        Msg::AuthProxyAuthenticationRequiredCheckProxy => "代理需要身份验证，请检查 /proxy".into(),
        Msg::AuthFailedSendRefreshTokenRequestBroker => "向登录服务发送刷新令牌的请求失败".into(),
        Msg::AuthFailedCallAuthLogin => "请求 /auth/login 失败".into(),
        Msg::AuthFailedCallAuthToken => "请求 /auth/token 失败".into(),
        Msg::AuthOauthLoginCheckFailedHttp { status } => format!("查询 OAuth 登录结果失败（HTTP {status}）").into(),
        Msg::AuthFailedCallAuthCheck => "请求 /auth/check 失败".into(),
        Msg::ConfigProxyAddressLookLikeHttpHost => "代理地址应写成 http://host:port 或 https://host:port".into(),
        Msg::ConfigModelProxyAddressSetNetworkModel => "模型代理没有地址；请设置 network.model_proxy.all（/config）".into(),
        Msg::ConfigDefaultProxyPinnedVars { count } => format!("default_proxy（固定了 {count} 个变量）").into(),
        Msg::ConfigDefaultProxyNoPinnedEnvCaptured => "default_proxy（没有记录到环境变量中的代理）".into(),
        Msg::ConfigNotRegularFile => "不是普通文件".into(),
        Msg::ConfigVisionPreprocessingModelSupportImageInput => "用于识图的模型必须支持图片输入".into(),
        Msg::ConfigWindowsNotApplyOwnerCredentialAcl => "Windows 没能把凭据文件设为仅本人可访问".into(),
        Msg::ConfigInvalidWindowsFilePath => "Windows 文件路径无效".into(),
        Msg::PlanAuthenticationFailedRunAtomcodeLoginAgain { status } => format!("身份验证失败（{status}）；请重新运行 `atomcode login`").into(),
        Msg::PlanConfigurationUnchanged => "配置没有变化".into(),
        Msg::PlanCodingplanAccountChangedDuringRefresh => "刷新期间 CodingPlan 账号发生了变化".into(),
        Msg::PlanAlreadyLogged3 => "已经登录".into(),
        Msg::PlanListModelsV32 => "获取 models-v3 列表".into(),
        Msg::PlanFailedFetchModelList => "获取模型列表失败".into(),
        Msg::PlanLogged => "未登录".into(),
        Msg::TuiBrowserReload => "重新加载浏览器".into(),
        Msg::TuiGoalActive2 => "目标进行中".into(),
        Msg::TuiGoalPaused => "目标已暂停".into(),
        Msg::TuiGoalRecovering => "正在恢复目标".into(),
        Msg::TuiGoalContinuing2 => "目标继续中".into(),
        Msg::TuiGoalEvaluating => "正在评估目标".into(),
        Msg::TuiGoalPausedGoalReport2 => "目标已暂停 · /goal report".into(),
        Msg::TuiAbout { member } => format!("关于 {member}").into(),
        Msg::TuiCompactionSummary => "压缩摘要".into(),
        Msg::TuiBytesWentStderrKept { n, path } => format!("有 {n} 字节写到了 stderr，保存在 {path}").into(),
        Msg::TuiConsoleDrawEscapeSequencesUseAnsi => "这个控制台不能显示控制序列；请使用支持 ANSI 的终端（例如 Windows Terminal），或运行 `atomcode webui`".into(),
        Msg::TuiWindowsInteractiveModeRequiresConsoleInput => "Windows 的交互模式需要控制台输入和输出，但这个终端提供的是管道。在 MobaXterm 中请用 `winpty atomcode.exe` 启动（本地构建：`winpty ./target/release/atomcode.exe`），或使用 Windows Terminal。".into(),
        Msg::RunMcpNotEnabled => "MCP 没有启用".into(),
        Msg::RunNoModelSignedDelegatedWork => "没有登录可用于委派任务的模型".into(),
        Msg::RunTodoEagerAlwaysUnsupportedProviderType => "[todo] ollama 类型的 Provider 不支持 eager=always，按 preferred 处理".into(),
        Msg::RunExternalSnapshotSessionMatchCanonicalNative { id } => format!("会话 {id} 的外部快照与保存的快照不一致").into(),
        Msg::RunSkillsExtraDirsEntriesNonemptyPaths => "[skills] extra_dirs 中的路径不能为空，也不支持 ~user 写法".into(),
        Msg::RunSkillsExpandExtraDirsUserHome => "[skills] 无法展开 extra_dirs 中的 ~：找不到用户主目录".into(),
        Msg::RunSubagentRequestedBypassWithoutAllowanceContext { name } => format!("子 agent `{name}` 要求免审批，这里不允许，只能读取文件。").into(),
        Msg::RunSubagentUnknownPermissionUsingRead { name, p } => format!("子 agent `{name}`：config.toml 里的权限 `{p}` 无法识别，只能读取文件。").into(),
        Msg::RunSubagentSkipping { name, reason } => format!("子 agent `{name}` 不可用：{reason}").into(),
        Msg::RunSubagentSkippingTimeoutSecsPositive { name } => format!("子 agent `{name}` 不可用：config.toml 里的 timeout_secs 必须大于 0。").into(),
        Msg::RunSubagentSkippingExternalAgentUnknownKind { name, kind } => format!("子 agent `{name}` 不可用：config.toml 里的类型 `{kind}` 无法识别。").into(),
        Msg::RunToolRequiresApprovalUnderOrdinarySafety => "按照普通安全策略，这个工具需要批准。".into(),
        Msg::RunProjectChangedApprovalStale => "项目已变化，这次批准已过时。".into(),
        Msg::RunWorkingDirectoryUnavailableApprovalRequired => "工作目录不可用，需要批准。".into(),
        Msg::RunInvalidRetryMaxAttemptsExpectedLeast => "retry_max_attempts 无效：至少为 1（1 表示不自动重试）".into(),
        Msg::RunManagedSignedAccountsSupportCustomHttp => "使用签名验证的托管账号不支持自定义 HTTP 请求头".into(),
        Msg::RunGatewayAuthenticationUnavailableBuild { base_url } => format!("此版本不支持网关身份验证：{base_url}").into(),
        Msg::RunEvidenceWriteFailed { error } => format!("；写入检查记录失败：{error}").into(),
        Msg::RunTurnEndedBeforeQualityVerificationCompleted { stop } => format!("回合在质量检查完成之前就结束了：{stop}").into(),
        Msg::RunQualityCurrentlySupportsForegroundOrdinaryTasks => "质量检查目前只支持前台的普通任务。要使用委派或后台执行，请在空闲时先停用质量检查。".into(),
        Msg::RunAllConfiguredChecksPassedRecordedWorkspace => "所记录的工作区版本通过了全部检查。".into(),
        Msg::RunFilesChangedWhileChecksRunningVerification => "检查期间文件有变化，这次检查无效；文件都已保留。".into(),
        Msg::RunConfiguredCheckFailedDeniedExecutionReceipt => "有一项检查失败、被拒绝或没有执行记录。文件都已保留。".into(),
        Msg::RunContinuingUpdatedUserInputChecksRun => "按更新后的用户输入继续，需要重新检查。".into(),
        Msg::RunNewUserInputSupersededVerificationAttempt => "有新的用户输入，这次检查已作废。".into(),
        Msg::RunCompletedToolResult => "没有已完成的工具结果。".into(),
        Msg::RunChecksCompletedTask => "这个任务还没有完成过检查。".into(),
        Msg::RunQualityEvidenceStorageOutsideGitWorktree => "质量检查记录必须存放在 Git 工作树之外。".into(),
        Msg::RunNewTaskStartedNotVerified => "已开始新任务，还没有检查。".into(),
        Msg::RunStopDelegatedAgentsBeforeStartingOrdinary => "请先停止委派的 agent，再开始带质量检查的普通任务。".into(),
        Msg::RunUserSExecutionLimitsProhibitVerification => "用户限制了可执行的操作，因此不能检查。没有运行任何检查，不能认定质量合格。".into(),
        Msg::RunWorkspaceChangesSinceTaskStartedChecks => "任务开始以来工作区没有改动，没有运行检查。".into(),
        Msg::RunQualityRunMissing => "缺少质量检查的运行记录。".into(),
        Msg::RunQualityRequiresUtfGitPaths => "质量检查要求 Git 路径为 UTF-8 编码。".into(),
        Msg::RunQualityRequiresUtfGitConfigKeys => "质量检查要求 Git 配置的键为 UTF-8 编码。".into(),
        Msg::RunQualityGitSnapshotTimedOut => "质量检查的 Git 快照超时。".into(),
        Msg::RunEvidenceNotSaved => "检查记录没有保存。".into(),
        Msg::RunQualityConfiguredGates { state, gates, detail } => format!("质量检查：{state}\n配置的检查项：{gates}\n{detail}").into(),
        Msg::RunWorkspaceConfiguredGatesChangedWorkspaceRead => "检查之后，工作区或配置的检查项有变化，或者无法读取工作区。".into(),
        Msg::RunQualityDisabledExistingEvidenceRetainedDisabling => "已停用质量检查。现有的检查记录都保留；停用不等于检查通过。".into(),
        Msg::RunQualityEnabledOrdinaryTasksConfiguredChecks => "已为普通任务启用质量检查。配置的检查按正常的工具审批执行；检查失败会保留你的文件。".into(),
        Msg::RunHumanWaiverPreviousResult { reason, reason2 } => format!("人工放行：{reason}。之前的结果：{reason2}").into(),
        Msg::RunPreviousProcessEndedWithoutCompletedVerification => "上一个进程结束时没有完成检查。".into(),
        Msg::RunAnswerDeclined => "没有回答（已拒绝）。".into(),
        Msg::RunCodingRuntimeUnavailable => "会话没有在运行，请重新打开它".into(),
        Msg::RunEndedActiveAgentNotStopSafely => "已结束：当前 agent 没能安全停止".into(),
        Msg::RunEndedSessionPersistenceBecameUncertain => "已结束：无法确认会话是否已保存".into(),
        Msg::RunRuntimeStoppedBeforeCanonicalSnapshotAvailable => "会话在读取对话之前已停止".into(),
        Msg::RunNativeSessionHealthProbePanicked => "检查会话完整性的任务异常退出".into(),
        Msg::RunCanonicalSnapshotChangedBeforeUndoRollback => "撤销回滚之前，保存的快照发生了变化".into(),
        Msg::RunNativeUndoRollbackLostSessionBinding => "撤销的回滚失去了会话绑定".into(),
        Msg::RunCanonicalSnapshotChangedBeforeUndoCommit => "提交撤销之前，保存的快照发生了变化".into(),
        Msg::RunRuntimeUnavailable => "会话没有在运行，请重新打开它".into(),
        Msg::RunRuntimeReplaced => "会话已被另一个替换".into(),
        Msg::RunRuntimeClosed => "会话已关闭".into(),
        Msg::RunEvaluatorTaskFailed => "评估任务失败".into(),
        Msg::RunNotBuildEvaluatorProvider => "无法创建用于评估的 Provider".into(),
        Msg::RunForkSourceNoLongerCurrentSession => "分支的来源已不是当前会话".into(),
        Msg::RunForkRequiresPersistedSession => "创建分支需要已保存的会话".into(),
        Msg::RunChangeProductDataDirectoriesWhileKeeping => "会话进行中不能更改产品数据目录；请用新的数据目录重新启动，再打开这个会话".into(),
        Msg::RunMcpUnavailableRuntime => "当前会话不能使用 MCP".into(),
        Msg::RunStopDelegatedAgentsBeforePausingResuming => "请先停止委派的 agent，再暂停或恢复全部 MCP 服务器".into(),
        Msg::RunResumedPromptHandedAgentReplayedWhen => "上次没有回答的消息没能重发，重新打开会话会再试。".into(),
        Msg::RunResumedPromptReplayedBecauseConversationMoved => "上次没有回答的那条消息没有重发，因为对话已经往下进行了。".into(),
        Msg::RunRuntimeExited => "会话已结束".into(),
        Msg::RunEndedKernelEventStreamClosed => "已结束：agent 的事件流已关闭".into(),
        Msg::RunKernelEventStreamClosedBeforeSnapshot => "agent 的事件流在返回快照之前已关闭".into(),
        Msg::RunContinuingAfterAutonomousWakeup => "自动唤醒后正在继续".into(),
        Msg::RunFollowUpRequiresPersistentSourceSession => "后续任务需要已保存的来源会话".into(),
        Msg::RunLoopQuotaRecoveryScheduledAccountBinding => "循环已停止：额度已用完。额度恢复后用 /loop 重新开始。".into(),
        Msg::RunQuotaAccountUnavailableAutomaticRecoveryPaused => "额度账号不可用，自动恢复已暂停；目标已保留".into(),
        Msg::RunProviderRecoveryBudgetExhaustedGoalRetained => "Provider 的重试次数已用完，目标已保留；请检查 Provider 和网络，然后发送一条消息继续".into(),
        Msg::RunQuotaResetExceedsRecoveryBudgetGoal => "额度重置的时间超出了恢复时限；目标已保留".into(),
        Msg::RunWaitingQuotaRecoveryAllowanceCheckedBefore => "正在等待额度恢复；继续之前会先检查额度".into(),
        Msg::RunRoundLimit => "达到轮数上限".into(),
        Msg::RunKernelSnapshotCommandDeliveryFailed => "向 agent 请求快照失败".into(),
        Msg::RunEndedKernelSnapshotCommandDeliveryFailed => "已结束：向 agent 请求快照失败".into(),
        Msg::RunEndedCompactionPersistenceBecameUncertain => "已结束：无法确认压缩结果是否已保存".into(),
        Msg::RunClearedUser => "已由用户清除".into(),
        Msg::RunSupersededLoop => "已被 /loop 取代".into(),
        Msg::RunClearPendingFollowUpBeforeStarting => "开始目标或循环之前，请先清除等待执行的后续任务".into(),
        Msg::RunQualityCurrentlySupportsOrdinaryTasksDisable => "质量检查目前只支持普通任务；开始目标或循环之前请先停用它。".into(),
        Msg::RunGoalChanged => "目标已变化".into(),
        Msg::RunSupersededGoal => "已被 /goal 取代".into(),
        Msg::RunRuntimeReconfigured => "会话设置已变更".into(),
        Msg::RunSessionResumePreflightTimedOutAfter => "打开会话之前的检查在 30 秒后超时".into(),
        Msg::RunInstructionsFilesDiskChangedSkillReload => "项目说明文件（如 AGENTS.md）已改动，重新打开会话后生效。".into(),
        Msg::RunProviderDeactivated => "Provider 已停用".into(),
        Msg::RunProviderReconfigurationTimedOutWhileStopping => "停止当前 agent 时，重新设置 Provider 超时；无法确认最新的对话快照".into(),
        Msg::RunMcpPausedSessionResumeMcpFirst => "这个会话的 MCP 已暂停；请先恢复 MCP".into(),
        Msg::RunChangeQualityPolicyWhileIdleGoal => "请在空闲且目标和循环都已停止时，再修改质量检查的设置。".into(),
        Msg::RunPauseFailedCancelDeliveryFailed => "暂停失败：取消命令没有送达".into(),
        Msg::RunPausedUserContinueConversationResume => "已由用户暂停；继续对话即可恢复".into(),
        Msg::RunActiveGoalChanged => "当前目标已变化".into(),
        Msg::RunCancelledUser => "已由用户取消".into(),
        Msg::RunTurnNoLongerCurrent => "这个回合已不是当前回合".into(),
        Msg::RunRewindFinalizationLostSessionCheckpoint => "完成回退时找不到会话的检查点".into(),
        Msg::RunRewindRequiresPersistentSession => "回退需要已保存的会话".into(),
        Msg::RunPatchImportTimedOutWorkspaceFiles => "导入补丁超时，没有写入任何工作区文件".into(),
        Msg::RunPatchBelongsDifferentSession => "补丁属于另一个会话".into(),
        Msg::RunFollowUpRequiresAvailableOrdinaryTask => "后续任务需要有可用的普通任务；请先清除目标或循环".into(),
        Msg::RunUsageFollowupSetPromptNewJson => "用法：/followup set <提示词> | new <JSON> | show | clear | history [id]".into(),
        Msg::RunNewSessionFollowUpRequiresPersistent => "在新会话中运行后续任务，需要已保存的来源会话和支持派发的环境".into(),
        Msg::RunFollowUpBelongsDifferentSession => "后续任务属于另一个会话".into(),
        Msg::RunCheckingRefreshedQuotaBeforeContinuing => "继续之前正在检查更新后的额度".into(),
        Msg::RunStoppedBeforePictureRead => "在读取图片之前已停止".into(),
        Msg::RunQuotaWaitSupersededUserInput => "有新的用户输入，不再等待额度".into(),
        Msg::RunStopPausedGoalBeforeUsingQuality => "请先停止已暂停的目标，再对普通任务使用质量检查。".into(),
        Msg::RunReadingSourceTimedOutFailed => "读取来源超时或失败".into(),
        Msg::RunCommandNotAcceptImages => "这个命令不接受图片".into(),
        Msg::RunCatalogUnavailable => "模型目录不可用".into(),
        Msg::RunLoopStoppedContinuationDispatchFailed => "循环已停止：没能自动继续。请用 /loop 重新开始。".into(),
        Msg::RunContinuationDispatchFailed => "没能自动继续".into(),
        Msg::RunAutomaticGoalRecoveryProgress => "正在自动恢复目标".into(),
        Msg::RunQuotaStillUnavailableUnknownRecoveryBudget => "额度仍不可用或无法确定，重试次数已用完；目标已保留".into(),
        Msg::RunQuotaAccountChangedSignedOutAutomatic => "额度账号已变更或已退出登录；自动恢复已暂停，目标已保留".into(),
        Msg::RunRecoveryTimeBudgetExhaustedGoalRetained => "恢复时间已用完；目标已保留".into(),
        Msg::RunAutomaticRecoveryBlockedResolveRuntimePending => "没能自动继续：还有一个安全确认在等你回答".into(),
        Msg::RunLoopQuotaAccountChangedSignedOut => "循环已停止：账号已更换或已退出登录。请用 /loop 重新开始。".into(),
        Msg::RunLoopQuotaUnavailableUnknownRecoveryBudget => "循环已停止：额度没有恢复。稍后用 /loop 重新开始。".into(),
        Msg::RunLoopQuotaContinuationDispatchFailed => "循环已停止：额度恢复后没能继续。请用 /loop 重新开始。".into(),
        Msg::RunQuotaRestoredContinuingInterruptedIteration => "额度已恢复，正在继续中断的这一轮".into(),
        Msg::RunLoopQuotaRecoveryBlockedBudgetExhausted => "循环已停止：额度没有恢复。稍后用 /loop 重新开始。".into(),
        Msg::RunGoalStoppedContinuationDispatchFailed => "目标已停止：没能自动继续。请用 /goal 重新设定。".into(),
        Msg::RunWaitingTeamMembersStillWorking => "正在等待仍在工作的团队成员".into(),
        Msg::RunWaitingExplicitlyRequestedBackgroundCompletion => "正在等待指定的后台任务完成".into(),
        Msg::RunRuntimeShutdown => "会话已关闭".into(),
        Msg::RunPatchExceedsMibImportLimit => "补丁超过 8 MiB 的导入上限".into(),
        Msg::RunPluginCommandChangedUnavailable => "插件命令已变化或不可用".into(),
        Msg::RunCodingRuntimeAssembleFailed { error } => format!("没能启动会话：{error}").into(),
        Msg::RunCodingRuntimeProviderFailed { error } => format!("没能使用模型服务：{error}").into(),
        Msg::RunSessionAlreadyUseAnotherRuntime { id } => format!("会话 {id} 已在另一个窗口或编辑器中打开，请先在那边关闭它").into(),
        Msg::RunCodingRuntimePrepareFailed { error } => format!("没能启动会话：{error}").into(),
        Msg::RunBuildAccessAtomgitGatewayUseOfficial => "此版本不能访问 AtomGit 网关；请使用官方版本，或更换 Provider".into(),
        Msg::RunProviderAuthenticationRequiredRunLogin => "Provider 需要登录，请运行 /login".into(),
        Msg::RunSignedOutRunLoginProvider => "已退出登录，请运行 /login 或 /provider".into(),
        Msg::RunNoProviderConfiguredRunLoginProvider => "没有配置 Provider，请运行 /login 或 /provider".into(),
        Msg::RunTheseFilesHoldChangesMadeTurn { files } => format!("这些文件可能包含回合之外的改动，回退会把它们一起撤销：{files}").into(),
        Msg::RunRewindConfirmationExpiredRequestNewPreview => "回退确认已过期，请重新预览".into(),
        Msg::RunCodeRewindUnavailable { reason } => format!("代码回退不可用：{reason}").into(),
        Msg::RunRewindPointTurnUnavailable { turn_id } => format!("回合 {turn_id} 的回退点不可用").into(),
        Msg::RunCannotUndoPromptUserPromptsAvailable { requested, available } => format!("无法撤销第 {requested} 条提示词；只有 {available} 条用户提示词可用").into(),
        Msg::RunRuntimeReconfigurationFailed { message } => format!("没能应用新的设置：{message}").into(),
        Msg::RunSessionReferenceUnavailable { message } => format!("会话引用不可用：{message}").into(),
        Msg::RunProviderUnavailable { reason } => format!("Provider 不可用：{reason}").into(),
        Msg::RunKernelCommandDeliveryFailed => "向 agent 发送命令失败".into(),
        Msg::RunSecurityPolicyRecoveryActionNotAvailable => "这个安全策略恢复操作不可用".into(),
        Msg::RunNoSecurityPolicyInterventionPending => "没有等待处理的安全策略干预".into(),
        Msg::RunRuntimeRequestStale { id } => format!("运行请求 {id} 已过时").into(),
        Msg::RunCodingRuntimeOperationCancelled => "操作已取消".into(),
        Msg::RunPreviousTurnStillStopping => "上一个回合还在停止".into(),
        Msg::RunCodingRuntimeBusy => "会话正忙，请等当前操作完成后再试".into(),
        Msg::RunEmptyResponse => "返回内容为空".into(),
        Msg::RunNoProgressS => "30 秒没有进展".into(),
        Msg::RunRequestFailed => "请求失败".into(),
        Msg::WebLoginSessionCancelled => "登录会话已取消".into(),
        Msg::WebLoginSessionExpiredStartNewLogin => "登录会话已过期，请重新登录".into(),
        Msg::WebLoginTaskFailed => "登录任务失败".into(),
        Msg::WebFailedSaveLoginCredentials => "保存登录凭据失败".into(),
        Msg::WebLoginAuthorizationExchangeFailed => "换取登录授权失败".into(),
        Msg::WebLoginServiceTemporarilyUnavailable => "登录服务暂时不可用".into(),
        Msg::WebLoginSessionLongerExistsStartNew => "登录会话已不存在，请重新登录".into(),
        Msg::WebInvalidLoginSessionId => "登录会话 ID 无效".into(),
        Msg::WebFailedStartLogin => "启动登录失败".into(),
        Msg::WebTooManyLoginSessionsActiveCancel => "正在进行的登录过多；请取消或等待已有的登录".into(),
        Msg::WebLoginSessionExpired => "登录会话已过期".into(),
        Msg::WebLoginStillPendingPollLoginEndpoint => "登录还没完成。请继续查询登录接口，直到授权完成。".into(),
        Msg::WebLoggedCallAuthLoginStartFirst => "未登录。请先调用 /auth/login/start。".into(),
        Msg::WebUnableLoadCodingplanUsage => "无法加载 CodingPlan 用量".into(),
        Msg::WebCodingplanAccountNotLogged => "CodingPlan 账号未登录".into(),
        Msg::WebModelConfiguredCompletion => "没有配置用于补全的模型".into(),
        Msg::WebCompletionRequestTooLarge => "补全请求过大".into(),
        Msg::WebCodingplanProvidersManagedLoginCannotEdited => "CodingPlan 的 Provider 由 /login 管理，不能编辑".into(),
        Msg::WebThinkingBudget => "thinking_budget 必须 >= 1024".into(),
        Msg::WebCodingplanProvidersManagedLoginCannotDeleted => "CodingPlan 的 Provider 由 /login 管理，不能删除".into(),
        Msg::WebModelCannotEmpty2 => "模型不能为空".into(),
        Msg::WebProviderTypeCannotEmpty => "Provider 类型不能为空".into(),
        Msg::WebCodingplanProvidersManagedLoginCannotReplaced => "CodingPlan 的 Provider 由 /login 管理，不能替换".into(),
        Msg::WebCodingplanProviderAccountsManagedLoginModified => "CodingPlan 的 Provider 账号由 /login 管理，不能修改".into(),
        Msg::WebProviderAccountNotFound3 => "找不到 Provider 账号".into(),
        Msg::WebModelListingValidDataArrayEnter => "模型列表中没有有效的 data 数组，请手动填写模型".into(),
        Msg::WebOllamaModelListingValidModelsArray => "Ollama 的模型列表中没有有效的 models 数组".into(),
        Msg::WebProviderProtocolSupportedModelListingEnter => "这个 Provider 协议不支持获取模型列表，请手动填写模型".into(),
        Msg::WebNotReachModelEndpoint => "连不上模型接口".into(),
        Msg::WebCheckApiKey => "；请检查 API key".into(),
        Msg::WebModelListingExceedsMibResponseLimit => "模型列表的响应超过 4 MiB 上限".into(),
        Msg::WebModelDiscoveryTimedOut => "获取模型列表超时".into(),
        Msg::WebModelNameContainControlCharactersBackslash => "模型名称不能包含控制字符或反斜杠".into(),
        Msg::WebContextWindowMaxTokensGreaterZero => "context_window 和 max_tokens 必须大于 0".into(),
        Msg::WebSavedProviderConnectionChangedReloadBefore => "保存的 Provider 连接已变化，请重新加载后再编辑。".into(),
        Msg::WebCustomAccountNeedsId => "自定义账号需要填写 ID".into(),
        Msg::WebAccountIdUseLettersDigits => "账号 ID 只能使用字母、数字、'-'、'_' 和 '.'".into(),
        Msg::WebProviderNotOfferSelectedProtocol => "这个 Provider 不提供所选的协议".into(),
        Msg::WebSelectionIdEmptyContainsInvalidCharacter => "模型 ID 是空的，或含有无效字符".into(),
        Msg::WebSelectBetweenModels2 => "请选择 1 到 100 个模型".into(),
        Msg::WebLeastOneModelNameRequired => "至少需要一个有名称的模型".into(),
        Msg::WebProtocolDefaultEndpointBaseUrlRequired => "这个协议没有默认地址，需要填写 Base URL".into(),
        Msg::WebAccountIdNeedsLeastOneLetter => "账号 ID 至少要有一个字母或数字".into(),
        Msg::WebAutomationChangeDetectionFailed => "检测自动化变化失败".into(),
        Msg::WebAutomationServiceFailed => "自动化服务出错".into(),
        Msg::WebTranscriptionEndpointReturnedNoText => "转写接口没有返回文字".into(),
        Msg::WebRecordingEmpty => "录音是空的".into(),
        Msg::WebNotFile { resolved } => format!("不是文件：{resolved}").into(),
        Msg::WebTranscriptionEngineInstallLocalTranscriptionPackage => "没有转写引擎：请在插件页安装本地转写软件包，或配置一个提供 /audio/transcriptions 的模型 Provider".into(),
        Msg::WebRecordingPathAbsolute => "录音路径必须是绝对路径".into(),
        Msg::WebNoRecordingPathGiven => "没有给出录音路径".into(),
        Msg::WebInvalidMcpConfiguration => "MCP 配置无效".into(),
        Msg::WebExpectedCanonicalSessionId => "需要规范的会话 ID".into(),
        Msg::WebWorkingDirRequired => "需要 working_dir".into(),
        Msg::WebSessionLogChangedWhilePreparingCompaction => "准备压缩时，会话日志发生了变化".into(),
        Msg::WebSessionSnapshotChangedWhilePreparingUndo => "准备撤销时，会话快照发生了变化".into(),
        Msg::WebGitTargetMissingChangedRefreshCheck => "Git 目标不存在或已变化。请刷新并检查目录。".into(),
        Msg::WebCloneUrlEmpty => "克隆地址是空的".into(),
        Msg::WebCommitMessageEmpty => "提交说明是空的".into(),
        Msg::WebGitNotInstalledCannotExecutedBuild => "没有安装 git，或当前环境无法运行它".into(),
        Msg::WebCurrentDirectoryNotGitRepository => "当前目录不是 Git 仓库".into(),
        Msg::WebExternalSnapshotTooManyMessages => "外部快照中的消息过多".into(),
        Msg::WebPatchProjectsHashSessionsIdRename => "  PATCH  /projects/:hash/sessions/:id/rename - 会话改名".into(),
        Msg::WebDeleteProjectsHashSessionsIdDelete => "  DELETE /projects/:hash/sessions/:id    - 删除会话".into(),
        Msg::WebSessionNotFound4 => "找不到会话".into(),
        Msg::WebRegularFilesOpened => "只能打开普通文件".into(),
        Msg::WebFilePathEmpty => "文件路径是空的".into(),
        Msg::WebWindowsDirectory => "Windows 系统目录".into(),
        Msg::WebMatchingPendingApprovalEchoCurrentCall => "没有匹配的待批准请求；请带上它当前的 call_id 和 approval_id".into(),
        Msg::WebChatTaskFailed => "对话任务失败".into(),
        Msg::WebRequestIdAlreadyActiveChatOperation => "这个请求 ID 已有正在进行的对话操作".into(),
        Msg::WebSessionAlreadyActiveChatOperation => "这个会话已有正在进行的对话操作".into(),
        Msg::WebCodingRuntimeEventStreamClosedBefore => "会话在回合完成之前停止".into(),
        Msg::WebRequiresApproval => "需要批准".into(),
        Msg::WebFailedDeleteSessionCheckAtomcodeLogs => "删除会话失败。详情请查看 AtomCode 日志。".into(),
        Msg::WebFailedReleaseCurrentSessionBeforeDeleting => "删除之前释放当前会话失败。".into(),
        Msg::WebSessionActiveTurnStopTryAgain => "这个会话有正在进行的回合。请先停止它，再重试。".into(),
        Msg::WebProjectSessionIdentifierInvalid => "项目或会话标识无效。".into(),
        Msg::WebFailedInspectRepairSessionCheckAtomcode => "检查或修复会话失败。详情请查看 AtomCode 日志。".into(),
        Msg::WebSessionMetadataNotFound => "找不到会话信息。".into(),
        Msg::WebSessionOpenElsewhereAnotherAtomcodeProcess => "这个会话已在别处打开：可能在另一个 atomcode 进程中，或仍在这里运行任务。请先在那边关闭，或等任务结束，再重试。".into(),
        Msg::WebSessionIdentifierInvalid => "会话标识无效。".into(),
        Msg::WebSessionNotFound5 => "找不到这个会话。".into(),
        Msg::WebSearchKeywordCannotEmpty => "搜索关键词不能为空".into(),
        Msg::WebNotReadSessionReferences => "无法读取会话引用".into(),
        Msg::WebInvalidTurnIds => "turn_ids 无效".into(),
        Msg::WebInvalidHistoryCursor => "历史的翻页位置无效".into(),
        Msg::WebInvalidProject => "项目无效".into(),
        Msg::WebSourceReaderUnavailable => "来源读取服务不可用".into(),
        Msg::WebPlanSourceReferencesChangedReloadSource => "计划或它引用的来源已变化，请重新加载来源列表".into(),
        Msg::WebCannotReadNativeSessionEvents => "无法读取会话事件".into(),
        Msg::WebMemberSessionsNotIndependentlyReadable => "团队成员的会话不能单独读取".into(),
        Msg::WebNativeSessionNotFound => "找不到会话".into(),
        Msg::WebInvalidSessionIdentity => "会话标识无效".into(),
        Msg::WebWorkspaceNotFound => "找不到工作区".into(),
        Msg::WebInvalidWorkspaceIdentifier => "工作区标识无效".into(),
        Msg::WebDirectoryChange => "切换目录".into(),
        Msg::WebSessionSwitch => "切换会话".into(),
        Msg::WebDirectory { resolved } => format!("不是一个目录：{resolved}").into(),
        Msg::WebPreviousDirectoryGoBack => "没有可以返回的上一个目录".into(),
        Msg::WebRuntimeStateChangedWhileRequestFlight => "处理期间会话状态发生了变化。请重试。".into(),
        Msg::WebRuntimeBindingStaleSessionReplacedRefresh => "这个会话已经关闭或被替换。请刷新页面后重试。".into(),
        Msg::WebCodingRuntimeUnavailableRestartDaemonOpen => "会话没有响应。请打开新会话，或重启 AtomCode 后重试。".into(),
        Msg::WebCodingRuntimeAttachedProjectYetStart => "这个项目还没有打开的会话。请先开始一个会话，再重试。".into(),
        Msg::WebCurrentSessionStillWorkingTurnCompaction => "当前会话还在工作。请等它完成，或先停止它，再重试。".into(),
        Msg::WebCrossOriginRequestRefusedOriginServer => "已拒绝跨来源请求：来源不是这个服务自己".into(),
        Msg::WebRequestRefusedServerAnswersLocalhost => "已拒绝请求：这个服务只响应本机".into(),
        Msg::WebSessionIdRequired => "需要 session_id".into(),
        Msg::WebRefreshMcpStatusConfirmProjectBefore => "请先刷新 MCP 状态并确认项目，再信任它。".into(),
        Msg::WebRefreshMcpStatusSendProjectBefore => "请先刷新 MCP 状态并带上它的项目，再信任它。".into(),
        Msg::WebLiveRuntimeUnavailable => "会话没有在运行，请重新打开它。".into(),
        Msg::WebLiveSessionChanged => "实时会话已变化".into(),
        Msg::WebInvalidGoalId => "目标 ID 无效".into(),
        Msg::WebGoalConditionEmpty => "目标内容是空的".into(),
        Msg::WebRunningChatNotSwitched => "无法切换正在进行的对话".into(),
        Msg::WebTurnRunningStopBeforeSwitchingModel => "有回合正在运行；请先停止它，再切换模型".into(),
        Msg::WebLiveRuntimeUnavailable2 => "会话没有在运行，请重新打开它。".into(),
        Msg::WebLiveSessionBindingChanged => "实时会话的绑定已变化".into(),
        Msg::WebObject => "对象".into(),
        Msg::WebArray => "数组".into(),
        Msg::WebProviderSetupFailed => "Provider 设置失败".into(),
        Msg::WebAuthenticationFailed => "身份验证失败".into(),
        Msg::WebBuildCannotAuthenticateGateway => "此版本不能登录网关".into(),
        Msg::WebConfigSavedActiveTurnKeepsCurrent => "配置已保存。当前回合继续使用原来的 Provider；发送下一条消息或明确切换模型时，会检查更新后的配置。".into(),
        Msg::WebCodingRuntimeStopped => "这个会话已经停止。重新打开它就能继续。".into(),
        Msg::WebRequestNoLongerWaiting => "这个问题已经不再等待回答：可能已在别处回答，或已取消。".into(),
        Msg::WebNothingRunning => "目前没有正在运行的任务。".into(),
        Msg::WebCodingRuntimeStoppedBeforeTurnTerminal => "会话在回合完成之前停止".into(),
        Msg::WebPermissionsDefaultModeNotKnownSetting => "permissions.default_mode 不是已知的设置".into(),
        Msg::WebRuntimeNoSessionId => "会话没有 ID".into(),
        Msg::WebSessionSnapshotPending => "正在等待会话快照".into(),
        Msg::WebRuntimeStopped => "会话没有在运行，请重新打开它。".into(),
        Msg::WebQualityCommandTargetsDifferentSession => "质量检查命令对应的是另一个会话。".into(),
        Msg::WebLoginCredentialPersistenceStateIncomplete => "保存登录凭据的状态不完整".into(),
        Msg::WebLoginSessionStateIncomplete => "登录会话的状态不完整".into(),
        Msg::WebMarketNotPublishHelperApp => "市场没有提供辅助应用".into(),
        Msg::WebMarketNotConfigured => "没有配置市场".into(),
        Msg::WebForkLeaseNotMatchRequestedSession => "分支会话与请求的会话不一致".into(),
        Msg::WebMissingPendingForkLease => "缺少等待使用的分支会话".into(),
        Msg::WebFailedStopPreviousLiveRuntime => "没能停止上一个会话".into(),
        Msg::WebSymlinksUnixFeature => "符号链接只在 Unix 上可用".into(),
        Msg::WebPackagesRootNoParent => "软件包目录没有上级目录".into(),
        Msg::WebRequiresInstallBeforePackage { name, missing, which } => format!("{name} 需要 {missing}；请先安装 {which}，再安装这个软件包").into(),
        Msg::WebProbeTimedOut => "检测超时".into(),
        Msg::WebDataPackage => "只含数据的软件包".into(),
        Msg::WebBundleNeedsSha256PackageDlopenD => "安装包需要提供 sha256：软件包会加载进宿主进程，没有校验的安装包就是没有校验的代码".into(),
        Msg::WebInvalidWorkspaceIdentifier2 => "工作区标识无效".into(),
        Msg::WebUnsupportedWorkspacePreferencesVersion => "不支持这个版本的工作区设置".into(),
        Msg::WebTurnEndedWithoutTerminalEvent => "回合结束时没有返回结束事件".into(),
        Msg::WebPluginUnavailable => "插件不可用".into(),
        Msg::WebInstallationChanged => "安装内容已变化".into(),
        Msg::WebInstalled => "没有安装".into(),
        Msg::WebInvalidPluginName => "插件名称无效".into(),
        Msg::WebUnknownApiEndpointCheckServerAddress => "不认识的 API 接口。请检查服务地址和中继的转发设置。".into(),
        Msg::WebCommitRevisionsHexadecimalHash => "提交版本必须是十六进制的哈希".into(),
        Msg::WebGitFilenameNotUtf => "有 Git 文件名不是 UTF-8 编码".into(),
        Msg::WebUnableReadGitHistory => "无法读取 Git 历史".into(),
        Msg::WebLocalBranchNotExist => "没有这个本地分支".into(),
        Msg::WebBranchNameNotValid => "这个分支名称无效".into(),
        Msg::WebCommitMessageExceedsLengthLimit => "提交说明过长".into(),
        Msg::WebWriteCommitMessageFirst => "请先填写提交说明".into(),
        Msg::WebStagedGitFilenameNotUtf => "有已暂存的 Git 文件名不是 UTF-8 编码".into(),
        Msg::WebDiffPathRelativeWorkspace => "查看 diff 的路径必须是工作区内的相对路径".into(),
        Msg::WebInvalidGitFilterKey => "Git 过滤器的键无效".into(),
        Msg::WebGitWorkspacePathNotUtf => "Git 工作区路径不是 UTF-8 编码".into(),
        Msg::WebGitActionFailed => "Git 操作失败".into(),
        Msg::WebInvalidFileParent => "文件的上级目录无效".into(),
        Msg::WebFileRead => "这个文件是只读的".into(),
        Msg::WebFileChangedOutsideEditorYourDraft => "文件在编辑器之外有改动。你的草稿已保留；请重新加载文件，再保存。".into(),
        Msg::WebFileSaveLockUnavailable => "文件保存锁不可用".into(),
        Msg::WebMissingInvalidFileRevision => "文件版本缺失或无效".into(),
        Msg::WebSaveRequiresUtfTextUpMib => "只能保存 2 MiB 以内的 UTF-8 文本".into(),
        Msg::WebUtfTextFilesEdited => "只能编辑 UTF-8 文本文件".into(),
        Msg::WebTerminalInputBusyWaitBeforeSending => "终端输入正忙，请稍后再发送".into(),
        Msg::WebTerminalInputExceedsKib => "终端输入超过 16 KiB".into(),
        Msg::WebPathOutsideSessionWorkspace => "路径在这个会话的工作区之外".into(),
        Msg::CapPluginHookScriptUnavailable => "插件钩子的脚本不可用".into(),
        Msg::CapPluginDirectoryUnavailable => "插件目录不可用".into(),
        Msg::CapPluginInterpreterUnavailable => "插件的解释器不可用".into(),
        Msg::CapNeedsWildcardIgnoreRuleWithoutLater { path } => format!("{path} 需要一条通配的忽略规则（*），后面不能有例外，才能保护设置的状态文件").into(),
        Msg::CapMachineLocalGitignoreRegularFile => "本机专用的 .gitignore 必须是普通文件".into(),
        Msg::CapInvalidHttpHeaderExpectedNameValue => "HTTP 请求头无效，应为「名称：值」".into(),
        Msg::CapAuthorizationCompleteYouCloseTab => "授权完成，可以关闭这个标签页了。".into(),
        Msg::CapRegisterOauthAppProviderFirstCallback => "请先在服务方注册一个 OAuth 应用，回调地址填 http://127.0.0.1/callback（本机回环地址可以使用任意端口）。".into(),
        Msg::CapInvalidMcpServerUrl { mcp_url } => format!("MCP 服务器地址无效：{mcp_url}").into(),
        Msg::CapGitInstalledPathPluginMarketplaceAuto => "⚠ 没有安装 git，或它不在 PATH 中。插件市场的自动安装和自动更新已停用。请安装 git（例如 macOS 上运行 `xcode-select --install`，Ubuntu 上运行 `sudo apt install git`），然后重启 AtomCode。".into(),
        Msg::CapPluginHookConfigurationIncompatibleUpdateRepair { plugin_id } => format!("插件 {plugin_id} 的钩子配置不兼容；请更新它，或修复它的脚本入口。详情请运行 atomcode hooks list；重新授权不能解决这个问题。").into(),
        Msg::CapPluginBundleEntryNotRegularFile { relative } => format!("插件内容中的条目不是普通文件：{relative}").into(),
        Msg::CapPluginBundleLinkEscapesDirectory { relative } => format!("插件内容中的链接超出了插件目录：{relative}").into(),
        Msg::CapPluginAlreadyInstalledPsReinstallFirst { id } => format!("插件 `{id}` 已安装。\n要重新安装，请先运行 `/plugin uninstall {id}`，再运行 `/plugin install {id}`").into(),
        Msg::CapSessionCommitFailedRollbackIncomplete { id, commit_error, rollback_errors } => format!("会话 {id} 提交失败（{commit_error}），而且没有完全回滚：{rollback_errors}").into(),
        Msg::CapUnsafeSessionFile { path, reason } => format!("会话文件 {path} 不安全：{reason}").into(),
        Msg::CapCorrupt { kind, message } => format!("{kind} 已损坏：{message}").into(),
        Msg::CapSchemaVSupportedV { kind, found, supported } => format!("{kind} 的格式版本 v{found} 高于支持的 v{supported}").into(),
        Msg::CapSizeExceedsAddressableRangeGot { kind, actual } => format!("{kind} 的大小超出可处理的范围：实际 {actual}").into(),
        Msg::CapOverBudgetLimitGotOver { kind, limit, actual, over } => format!("{kind} 超过上限：上限 {limit}，实际 {actual}（超出 {over}）").into(),
        Msg::CapSessionOwnedNotAllowed { id, owner, operation } => format!("会话 {id} 由 {owner} 管理，不允许此操作：{operation}").into(),
        Msg::CapSessionLeaseBelongsExpected { id, actual, expected } => format!("会话 {id} 的使用权属于 {actual}，应为 {expected}").into(),
        Msg::CapSessionQueryAmbiguousAcrossLocations { query, matches } => format!("会话 {query} 不明确，在 {matches} 个位置都有").into(),
        Msg::CapSessionFileNotFound { path } => format!("找不到会话文件：{path}").into(),
        Msg::CapInvalidSessionId { id, reason } => format!("会话 ID {id} 无效：{reason}").into(),
        Msg::CapCodeRewindRequiresGitWorktree => "代码回退需要 Git 工作树".into(),
        Msg::CapInsufficientFreeDiskSafeRewindNeed => "可用磁盘空间不足，无法安全回退（需要 ≥2 GiB）".into(),
        Msg::CapProjectMbFilesGitOverMb { mib, limit } => format!("这个项目有 {mib} MB 文件没有纳入 Git，超过代码快照的 {limit} MB 上限，因此 `/rewind` 只恢复对话；把生成的文件和数据写进 `.gitignore`，即可重新使用代码快照").into(),
        Msg::CapCodeSnapshotsSessionReachedTheirMb { limit } => format!("这个会话的代码快照已达到 {limit} MB 上限；从现在起 `/rewind` 只恢复对话，不恢复代码").into(),
        Msg::CapWorkspaceChangedAfterCheckpoint { paths } => format!("创建检查点之后工作区有变化：{paths}").into(),
        Msg::CapRewindCompensationFailed { operation, compensation } => format!("{operation}；撤回回退操作失败：{compensation}").into(),
        Msg::CapRewindLedgerPersistenceFailed { message } => format!("保存回退记录失败：{message}").into(),
        Msg::CapUnsafeWorkspaceCheckpointPath { path } => format!("工作区检查点的路径不安全：{path}").into(),
        Msg::CapFailed { operation, stderr } => format!("{operation} 失败：{stderr}").into(),
        Msg::CapWorkspaceCheckpointTimedOut => "创建工作区检查点超时".into(),
        Msg::CapWorkspaceCheckpointCancelled => "工作区检查点已取消".into(),
        Msg::CapCodeRewindLostWorkspaceCheckpoint => "代码回退时找不到工作区检查点".into(),
        Msg::CapRewindCompensationLostWorkspaceCheckpoint => "撤回回退时找不到工作区检查点".into(),
        Msg::CapCodeRewindCompensationLostCheckpoint => "撤回代码回退时找不到检查点".into(),
        Msg::CapRewindPointNoCodeSnapshot => "这个回退点没有代码快照".into(),
        Msg::CapCodeRewindUnavailable => "代码回退不可用".into(),
        Msg::CapCodeRewindUnavailableSetupFailed { error } => format!("代码回退不可用（准备失败）：{error}").into(),
        Msg::CapCodeRewindWorkspaceFileRestoreTurned => "代码回退（恢复工作区文件）已被 ATOMCODE_CODE_REWIND 关闭；取消这个变量即可重新启用。对话回退仍然可用。".into(),
        Msg::RunNoQualityEvidenceYet => "还没有质量检查记录。".into(),
        Msg::RunQualitySummary { status, reason, evidence } => format!("质量检查（{status}）：{reason}\n{evidence}").into(),
        Msg::RunQualityUnverified => "未检查".into(),
        Msg::RunQualityVerifying => "检查中".into(),
        Msg::RunQualityPassed => "通过".into(),
        Msg::RunQualityFailed => "未通过".into(),
        Msg::RunQualityCancelled => "已取消".into(),
        Msg::RunQualityStale => "已过时".into(),
        Msg::RunQualityWaived => "已人工放行".into(),
        Msg::RunQualityNotRequired => "无需检查".into(),
        Msg::AuthNoRefreshTokenLoginAgain => "没有可用的 refresh_token，请重新 /login".into(),
        Msg::AuthInvalidAuthTomlLoginFirst => "auth.toml 无效，请先 /login".into(),
        Msg::AuthTokenRefreshFailedStatus { status, body } => format!("刷新令牌失败（{status}）：{body}").into(),
        Msg::AuthUnexpectedBrokerResponse => "登录服务返回了无法识别的内容，请重新 /login".into(),
        Msg::AuthSignerUnavailable => "此版本没有签名功能".into(),
        Msg::AuthSigningKeyDerivationFailed { error } => format!("派生签名密钥失败：{error}").into(),
        Msg::CapSetupAlreadyRunning { pid, host, start_time } => format!("设置已在运行（PID {pid} @ {host}，开始于 {start_time}）。用 --force 可以强制进行。").into(),
        Msg::CapSetupLockIo { error } => format!("设置锁读写出错：{error}").into(),
        Msg::CapSetupUnexpectedIo { error } => format!("读写出错：{error}").into(),
        Msg::CapSetupUnexpected { error } => format!("意外错误：{error}").into(),
        Msg::CapSetupLockAcquireIo { error } => format!("取得设置锁时读写出错：{error}").into(),
        Msg::ConfigAccountHasNoApiKeyValue { id } => format!("账号「{id}」配置了 API key，但没有值").into(),
        Msg::WebPreviewInvalidLocation => "会话预览的位置无效".into(),
        Msg::WebPreviewCorrupt => "会话预览数据已损坏".into(),
        Msg::WebPreviewTooLarge => "会话预览数据过大".into(),
        Msg::WebPreviewUnavailable => "会话预览不可用".into(),
        Msg::CapMcpServerSatisfyRequiredExperimentalCapability { name, expected } => format!("MCP 服务器不满足要求的实验能力 {name}（版本 {expected}）").into(),
        Msg::CapInvalidRequiredMcpExperimentalCapabilityUse { name } => format!("要求的 MCP 实验能力 {name} 无效：名称不能为空或过长，版本须为正整数").into(),
        Msg::CapTooManyRequiredMcpExperimentalCapabilities => "要求的 MCP 实验能力过多（最多 64 项）".into(),
        Msg::CapDshFailed { operation, status, stderr } => format!("DSH {operation} 失败（{status}）：{stderr}").into(),
        Msg::CapStartDshPackageManagerNodeNewer => "用 Node 24.9 或更新的版本启动 DSH 软件包管理器".into(),
        Msg::CapDshPackageManagerMissing { manager } => format!("{manager} 中缺少 DSH 软件包管理器").into(),
        Msg::CapTrustInstalledDshPackageBeforeAllowing => "请先信任已安装的 DSH 软件包，再允许它使用模型".into(),
        Msg::CapInstalledPackageChangedRefreshPluginList => "已安装的软件包有变化，请刷新插件列表。".into(),
        Msg::CapUnsupportedDshPolicyRole => "不支持这个 DSH 策略角色".into(),
        Msg::CapInvalidDshProfileBundleList => "DSH 配置的软件包列表无效".into(),
        Msg::CapWebClientNoCurrentContentApproval => "网页端的当前内容还没有获得批准".into(),
        Msg::CapClientExportEscapesBundle => "网页端导出路径超出了软件包".into(),
        Msg::CapInvalidClientExportPath => "网页端导出路径无效".into(),
        Msg::CapExpectedPackageLocalClientExport => "网页端导出项必须在软件包之内".into(),
        Msg::CapMissingClientExport => "缺少网页端导出项".into(),
        Msg::CapBundleNoWebClient => "这个软件包没有网页端".into(),
        Msg::CapBundleEscapesProfile => "软件包超出了 DSH 配置目录".into(),
        Msg::CapBundleNotSelected => "没有选中这个软件包".into(),
        Msg::CapInstalledPackageNotRequestedDshBundle => "安装的不是所要的 DSH 软件包".into(),
        Msg::CapDshBundleNotInstalled => "没有安装这个 DSH 软件包".into(),
        Msg::CapDshProfileNoInstalledPackages => "DSH 配置中没有已安装的软件包".into(),
        Msg::CapInvalidNpmDependencies => "npm 依赖无效".into(),
        Msg::CapInvalidDshProfileRevision => "DSH 配置的修订号无效".into(),
        Msg::CapDshSidecarStillHoldsOldProfile => "DSH 辅助进程仍在使用旧配置".into(),
        Msg::CapDshProfileRevisionExhausted => "DSH 配置的修订号已用完".into(),
        Msg::CapDshProfileBeingLoadedChanged => "DSH 配置正在加载或修改中".into(),
        Msg::CapDshProfileBeingChanged => "DSH 配置正在修改中".into(),
        Msg::CapIncompleteDshRuntime { dirs } => format!("{dirs} 中的 DSH 运行环境不完整").into(),
        Msg::CapInvalidNpmPackageName => "npm 软件包名称无效".into(),
        Msg::CapPublishVerifiedDshRuntime => "写入已校验的 DSH 运行环境".into(),
        Msg::CapMissingDshInstallationRoot => "缺少 DSH 安装目录".into(),
        Msg::CapDshRuntimeFailedPinnedShaCheck => "DSH 运行环境没有通过固定的 SHA-256 校验".into(),
        Msg::CapDshRuntimeInstallationFailed { stderr, url } => format!("安装 DSH 运行环境失败：{stderr}（{url}）").into(),
        Msg::CapIncompleteDshRuntime2 { target } => format!("{target} 中的 DSH 运行环境不完整").into(),
        Msg::CapMissingDshRuntimeDirectory => "缺少 DSH 运行环境目录".into(),
        Msg::CapLockDshRuntimeInstallation => "锁定 DSH 运行环境的安装".into(),
        Msg::RunConfigureDshNodePermissions { error } => format!("配置 DSH 的 Node 权限：{error}").into(),
        Msg::RunNodePermissionPathsCannotContainWildcard => "Node 权限路径不能包含通配符".into(),
        Msg::RunExpectedDirectory { cache } => format!("{cache} 应为目录").into(),
        Msg::RunAtomcodeDshNodePermission => "ATOMCODE_DSH_NODE_PERMISSION 只能是 0 或 1".into(),
        Msg::ConfigUnknownModeSetting { id } => format!("不认识的模式设置：{id}").into(),
        Msg::ConfigModelNotSupportReasoningEffort { selection_id, effort } => format!("模型 {selection_id} 不支持思考强度 {effort}").into(),
        Msg::ConfigUnknownReasoningEffort { effort } => format!("不认识的思考强度：{effort}").into(),
        Msg::ConfigEmptyShortcutName => "快捷键名称是空的".into(),
        Msg::WebExpectedHttpsDshIndex => "DSH 索引地址必须是 HTTPS".into(),
        Msg::WebMissingTrustedPackageDigest => "缺少受信任软件包的摘要".into(),
        Msg::WebLegacyToolPairingDanglingCallsEnd => "旧会话末尾有工具调用没有结果".into(),
        Msg::WebLegacyToolPairingDuplicateCallId { id } => format!("旧会话中有重复的工具调用 ID：{id}").into(),
        Msg::WebLegacyToolPairingDanglingCallsBefore => "旧会话中有工具调用在下一条消息之前没有结果".into(),
        Msg::WebLegacyToolPairingOrphanDuplicateResult { call_id } => format!("旧会话中有多余或重复的工具结果：{call_id}").into(),
        Msg::WebLegacyToolPairingResultWithoutId => "旧会话中有一个没有 ID 的工具结果".into(),
        Msg::WebLegacyExceedsU32 { field } => format!("旧会话的 {field} 数值过大").into(),
        Msg::WebLegacyOverflowsEpochMilliseconds { field } => format!("旧会话的 {field} 超出时间范围").into(),
        Msg::WebLegacyFilenameIdMatchStoredId { id, id2 } => format!("旧会话文件名中的 ID {id} 与保存的 ID {id2} 不一致").into(),
        Msg::WebInvalidLegacySession { id, error } => format!("旧会话 {id} 无效：{error}").into(),
        Msg::WebSnapshotTurnCounterOverflow => "快照的回合计数超出范围".into(),
        Msg::WebPresentationTurnIdOverflow => "显示记录的回合编号超出范围".into(),
        Msg::WebImportedTurnIdOverflow => "导入的回合编号超出范围".into(),
        Msg::WebNativeSessionNoMetadata { id } => format!("会话 {id} 没有元数据").into(),
        Msg::WebSessionQueryMatchesMultipleDamagedCatalog { query } => format!("会话 {query} 对应多个已损坏的目录项").into(),
        Msg::WebInvalidProjectBucket { project_bucket } => format!("项目标识 {project_bucket} 无效").into(),
        Msg::WebSessionNotFound6 { project_bucket, id } => format!("找不到会话 {project_bucket}/{id}").into(),
        Msg::WebNativeSessionIncompatibleOwner { id, owner } => format!("会话 {id} 的归属 {owner} 不匹配").into(),
        Msg::WebSessionChangedRepeatedlyDuringFullLegacy { id } => format!("导入旧会话期间，会话 {id} 多次变化，请重试").into(),
        Msg::WebNativeSnapshotMessageCountExceedsU32 => "会话快照的消息数量过多".into(),
        Msg::WebSessionNativeSnapshotWithoutOwnershipMetadata { id } => format!("会话 {id} 的快照没有归属信息").into(),
        Msg::WebSessionIncompleteNativeStorageLegacySource { id } => format!("会话 {id} 的文件不完整，也没有旧会话可供恢复").into(),
        Msg::WebSessionNotFound7 { id } => format!("找不到会话 {id}").into(),
        Msg::WebSessionAmbiguousNativeSnapshotWithoutStorage { id } => format!("会话 {id} 的快照没有归属信息，无法确定来源，因此没有自动转换旧会话").into(),
        Msg::WebSessionChangedRepeatedlyDuringEmptyImport { id } => format!("恢复空导入期间，会话 {id} 多次变化，请重试").into(),
        Msg::WebSessionChangedRepeatedlyDuringMetadataImport { id } => format!("导入元数据期间，会话 {id} 多次变化，请重试").into(),
        Msg::WebNativeTurnStatCountExceedsU32 => "会话的回合统计数量过多".into(),
        Msg::WebSessionLostSnapshotDuringMetadataImport { id } => format!("导入元数据期间，会话 {id} 的快照丢失").into(),
        Msg::WebSessionChangedOwnerDuringMetadataImport { id, owner } => format!("导入元数据期间，会话 {id} 改由 {owner} 管理").into(),
        Msg::WebSessionChangedRepeatedlyDuringNativeAdoption { id } => format!("转换期间，会话 {id} 多次变化，请重试").into(),
        Msg::WebSessionLostSnapshotDuringNativeAdoption { id } => format!("转换期间，会话 {id} 的快照丢失").into(),
        Msg::WebSessionChangedOwnerDuringNativeAdoption { id, owner } => format!("转换期间，会话 {id} 改由 {owner} 管理").into(),
        Msg::WebOwnerNativeSessionMissingPresentation { id } => format!("会话 {id} 缺少显示记录").into(),
        Msg::WebOwnerNativeSessionMissingSnapshot { id } => format!("会话 {id} 缺少快照").into(),
        Msg::WebLegacyPresentationContentNotPlainText => "旧会话的显示记录不是纯文本".into(),
        Msg::WebLegacyPresentationRoleSupportedSchemaV1 { role } => format!("旧会话的显示记录含有不支持的角色 {role}").into(),
        Msg::WebLegacyPresentationPositionOutsideMessageHistory => "旧会话的显示记录超出了消息历史".into(),
        Msg::WebLegacyWorkingDirectoryNotValidUtf => "旧会话的工作目录不是有效的 UTF-8".into(),
        Msg::WebLegacyTurnIdOverflow => "旧会话的回合编号超出范围".into(),
        Msg::WebInvalidMcpConnection => "请检查命令、参数、环境变量或 HTTP 地址和请求头".into(),
        Msg::WebUnsupportedMcpField => "不支持此配置字段或授权设置".into(),
        Msg::WebTransportMismatch => "连接方式不匹配".into(),
        Msg::WebInvalidCommand => "命令无效".into(),
        Msg::WebInvalidHeaderName => "请求头名称无效".into(),
        Msg::WebRewriteCommentedJson => "请先处理配置文件中的注释".into(),
        Msg::WebExpectedJsonObject => "请输入 JSON 对象".into(),
        Msg::WebUnexpectedTopLevelFields => "请只提供服务列表".into(),
        Msg::WebExpectedServerMap => "请输入服务名称和配置".into(),
        Msg::WebServers => "服务列表为空".into(),
        Msg::WebUserServer => "不是用户服务".into(),
        Msg::WebInvalidServerName => "服务名称无效".into(),
        Msg::WebServerAlreadyExists => "存在重名服务，未导入".into(),
        Msg::WebInvalidSkillName => "技能名称限 1–64 个字母、汉字、数字、下划线或短横线".into(),
        Msg::WebSkillAlreadyExists => "技能已存在".into(),
        Msg::WebInvalidSkill => "请填写单行描述和指令".into(),
        Msg::WebLinkedSkillsDirectory => "技能目录为符号链接".into(),
        Msg::WebUserSkill => "不是用户技能".into(),
        Msg::WebLinkedMcpConfiguration => "配置为符号链接".into(),
        Msg::WebNotUpdateMcp => "无法修改配置，请检查文件及注释".into(),
        Msg::WebServerMissing => "服务不存在".into(),
        Msg::WebInvalidMcpEntry => "请检查命令或 HTTP 地址".into(),
        Msg::WebConfigurationChanged => "配置已变化，请刷新".into(),
        Msg::WebAuthenticatedDaemonRequired => "请使用启用令牌认证的 daemon".into(),
        Msg::WebTaskRunningTryAgainWhenFinished => "任务正在进行，请等任务结束后再试。".into(),
        Msg::WebMcpPausedSessionResumeFirst => "本会话已暂停 MCP，请先恢复。".into(),
        Msg::WebSessionChangedRefreshCheckActiveSession => "会话已变化，请刷新并检查当前会话。".into(),
        Msg::WebServerStartChangedStatusListSays => "服务没有启动或修改成功，原因见列表中该服务的状态。".into(),
        Msg::WebSkillhubDisabled => "当前发行版未配置官方市场".into(),
        Msg::WebMarketplaceSourceMismatch => "同名市场来源与官方配置不符".into(),
        Msg::WebSkillhubUnavailable => "技能市场不可用".into(),
        Msg::WebCheckOfficialMarketplaceRegistration => "请检查官方市场来源和目录文件".into(),
        Msg::WebAuthenticationRequired => "需要令牌认证".into(),
        Msg::WebUpdateFailedCheckCatalogNetworkConnection => "更新失败，请检查目录和网络连接。".into(),
        Msg::WebSyncSkillhubCheckGitNetworkAccess => "同步失败，请检查 Git 和网络连接。".into(),
        Msg::WebUninstallFailedRefreshList => "卸载失败，请刷新列表。".into(),
        Msg::WebInstallFailedSyncCatalogCheckGit => "安装失败，请同步目录并检查 Git 访问权限。".into(),
        Msg::ReviewCodeintelIndexedSourceFileSCode { indexed, max_graph_files } => format!("[codeintel] 已索引 {indexed} 个源文件，超过 {max_graph_files} 个，代码图工具已停用（只用 grep）").into(),
        Msg::ReviewBudgetRoundInjectedSoftLandingReminder { round, max } => format!("[budget] 第 {round}/{max} 轮：已加入收尾提醒").into(),
        Msg::ReviewBudgetRoundInjectedFinalLandingReminder { round, max } => format!("[budget] 第 {round}/{max} 轮：已加入最后的收尾提醒").into(),
        Msg::CapHookTestTimedOutAfterSeconds => "脚本测试超过 30 秒，已停止等待".into(),
        Msg::CapHookTimedOutFailedStart => "测试超时或脚本无法启动".into(),
        Msg::ReviewNoFindingsDiffClean => "没有发现问题，这份改动看起来没有毛病。\n".into(),
        Msg::ReviewProviderInitFailed { error } => format!("初始化 Provider 失败：{error}").into(),
        Msg::ReviewRunGitFailed { error } => format!("运行 git 失败：{error}").into(),
        Msg::ReviewGitStepFailed { step, error } => format!("{step} 失败：{error}").into(),
        Msg::ReviewShallowHistoriesDoNotMeet => "这是浅克隆，历史不够长，找不到两边的共同起点；请先运行 `git fetch --unshallow`".into(),
        Msg::ReviewShallowParentMissing { rev } => format!("这是浅克隆，里面没有提交 {rev} 的上一个提交；请先运行 `git fetch --unshallow`").into(),
        Msg::ReviewGitRefEmpty => "git 引用不能为空".into(),
        Msg::ReviewGitRefInvalid { rev, error } => format!("git 引用 `{rev}` 无效：{error}").into(),
        Msg::ReviewRevListCountInvalid { error } => format!("git rev-list 返回的数量无效：{error}").into(),
        Msg::TelemetryNotice => "ℹ AtomCode 会收集匿名使用统计，用来改进产品。\n  关闭：`atomcode telemetry disable`  |  详情：https://atomgit.com/atomgit_atomcode/atomcode/blob/main/docs/telemetry.md\n".into(),
        Msg::ReviewTelemetryNotice => "atomcodex 会发送匿名使用统计（token 数量、工具和延迟数据，不包含源代码和提示词）。要关闭请设置 DO_NOT_TRACK=1、ATOMCODE_TELEMETRY=0、--no-telemetry，或在 config.toml 中写 `[telemetry] enabled = false`。".into(),
        Msg::WebKindBoolean => "布尔值".into(),
        Msg::WebKindNumber => "数字".into(),
        Msg::WebKindString => "字符串".into(),
        Msg::WebNavigationNotApplied => "没有执行".into(),
        Msg::WebNavigationRejected => "被拒绝".into(),
        Msg::WebNavigationRefused { action, verdict, reason } => format!("{action}{verdict}：{reason}").into(),
        Msg::WebGitUnresolvedConflicts => "仓库里还有没解决的冲突".into(),
        Msg::WebGitDiffKindChanged => "这个文件的改动状态已经变了，请刷新后再看".into(),
        Msg::WebGitOutputTooLarge => "Git 的输出超过大小上限，请缩小改动范围".into(),
        Msg::WebGitCommitTooLarge => "这个提交太大，面板里显示不下".into(),
        Msg::WebGitQueryTimedOut => "Git 查询失败或超时".into(),
        Msg::WebGitActionTimedOut => "Git 操作失败或超时；可能需要删除残留的 .git/index.lock".into(),
        Msg::WebInstallCancelled => "安装已取消".into(),
        Msg::WebAssetsNotEmbedded => "这个程序里没有内嵌网页界面的资源。\n请先构建前端，再重新编译：\n\n    cd webui && npm install && npm run build\n    cargo build -p atomcode\n".into(),
        Msg::CapGitNotFound => "没有安装 git，或者 git 不在 PATH 里。AtomCode 管理插件市场需要 git，请先安装（macOS 用 `xcode-select --install`，Ubuntu 用 `sudo apt install git`），然后重启 AtomCode。".into(),
        Msg::ScheduleAutoDowngraded => "这次无人值守运行把权限模式 `auto` 降成了 `accept_edits`（设置 allow_unattended_auto 可以保留 `auto`）".into(),
        Msg::CapSkillPathMissing => "路径不存在".into(),
        Msg::CapSkillFrontmatterUnclosed => "文件头以 `---` 开始，但没有结尾的 `---`".into(),
        Msg::CapSkillLoaderRefused => "加载器没有接受它".into(),
        Msg::CapSkillLinkBroken => "它的软链接指向的文件已经不在了".into(),
        Msg::CapSkillNotRegularFile => "它不是普通文件".into(),
        Msg::CapSkillDirMissing => "配置里写的 Skill 目录不存在".into(),
        Msg::CapSkillExpectedFileOrDir => "这里应该是 Skill 文件或目录".into(),
        Msg::CapSkillSymlinkCycle => "Skill 目录的软链接形成了循环".into(),
        Msg::CapSkillToolsNested => "allowed-tools 里不能再嵌套列表".into(),
        Msg::CapSkillToolsEntryOne => "allowed-tools 列表的每一项只能写一个工具或匹配规则".into(),
        Msg::CapSkillToolsEntryInvalid => "allowed-tools 列表里有一项写得不对".into(),
        Msg::CapSkillToolsDuplicate => "allowed-tools 重复声明（allowed_tools 也算同一项）".into(),
        Msg::CapSkillAutoLoadDuplicate => "auto-load 重复声明，已关闭自动加载".into(),
        Msg::CapSkillAutoLoadInvalid => "auto-load 的值不对（可以是 debugging、browser-use、implementation 或 off），已关闭自动加载".into(),
        Msg::CapSkillNotUtf8 => "文件不是以 UTF-8 保存的（可能是 GBK 或 UTF-16），请另存为 UTF-8".into(),
        Msg::CapSkillFileNameInvalid => "文件名不对".into(),
        Msg::CapSkillDirNameInvalid => "目录名不对".into(),
        Msg::CapSkillDisplayNameInvalid => "display-name 不对：最多 128 个可见字符；已改用 Skill 名称".into(),
        Msg::SessionStoreWords { words } => match words {
                "session events" => "会话事件日志",
                "session event" => "会话事件",
                "session event header" => "会话文件头",
                "session header" => "会话文件头",
                "session index" => "会话索引",
                "session meta" => "会话信息",
                "session file" => "会话文件",
                "session activity" => "会话活动记录",
                "session mutation" => "会话改动",
                "session mutation conflict" => "会话改动",
                "session turn stats" => "每轮统计",
                "meta turn stats" => "每轮统计",
                "catalog message count" => "会话消息数",
                "session scan" => "会话扫描",
                "session import" => "导入的会话",
                "session import recovery" => "导入的会话",
                "legacy session" => "旧版会话",
                "legacy session name" => "旧版会话的名称",
                "legacy working directory" => "旧版会话的工作目录",
                "legacy schema" => "旧版格式",
                "transcript" => "会话文字记录",
                "transcript record" => "会话文字记录",
                "transcript line" => "会话文字记录",
                "transcript lines" => "会话文字记录",
                "session transcript lines" => "会话文字记录",
                "presentation" => "会话显示记录",
                "presentation entries" => "会话显示记录",
                "presentation text" => "会话显示记录",
                "presentation anchor" => "会话显示记录",
                "session sidecar" => "会话附属文件",
                "session sidecar repair" => "会话附属文件",
                "snapshot" => "会话快照",
                "snapshot messages" => "会话快照",
                "inflight snapshot" => "会话快照",
                "tool images" => "工具图片",
                "display images" => "显示用的图片",
                "rewind ledger" => "回退记录",
                "rewind transaction" => "回退操作记录",
                "controller checkpoint" => "运行状态记录",
                "todo sidecar" => "计划记录",
                "todo baseline" => "计划记录",
                "session reference" => "引用的会话",
                "reference session" => "引用的会话",
                "reference projection" => "引用的会话",
                "queued inputs" => "待发消息",
                "resume replay" => "恢复内容",
                "session name" => "会话名称",
                "working directory" => "工作目录",
                "message text" => "消息正文",
                "message reasoning" => "思考内容",
                "reasoning block text" => "思考内容",
                "reasoning opaque payload" => "思考内容",
                "reasoning provider" => "思考内容的来源",
                "tool call id" => "工具调用 ID",
                "tool name" => "工具名",
                "tool arguments" => "工具参数",
                "image media type" => "图片类型",
                "image base64" => "图片",
                "must not be empty" => "不能为空",
                "exceeds the maximum byte length" => "太长",
                "dot path components are not allowed" => "不能是 `.` 或 `..`",
                "path separators and absolute paths are not allowed" => "不能包含路径分隔符，也不能是绝对路径",
                "contains a control or filesystem-reserved character" => "包含控制字符或文件系统保留的字符",
                "must not end with a dot or space" => "不能以点或空格结尾",
                "is a reserved Windows device name" => "是 Windows 保留的设备名",
                "invalid member separator mask" => "成员分隔标记不对",
                "is kept under the session it was delegated from; open that one" => "它归在派出它的会话下面，请打开那个会话",
                "query must not be empty" => "搜索内容不能为空",
                "query exceeds the maximum byte length" => "搜索内容太长",
                "query contains a path separator or filesystem-reserved character" => "搜索内容包含路径分隔符或文件系统保留的字符",
                "expected a regular file; symlinks and special files are rejected" => "这里应该是普通文件，不接受软链接和特殊文件",
                "opened object is not a regular file" => "打开的不是普通文件",
                "attachment directory is not a regular directory" => "附件目录不是普通目录",
                "tool attachment directory is not a regular directory" => "工具附件目录不是普通目录",
                "delete target is not a regular file" => "要删除的不是普通文件",
                "import staging residue is not a regular file" => "导入留下的临时项不是普通文件",
                "native session sidecar is not a regular file" => "会话附属文件不是普通文件",
                "catalog source is not a regular file" => "会话目录里的这一项不是普通文件",
                "legacy session artifact is not a regular file" => "旧版会话文件不是普通文件",
                "session filename is not valid UTF-8" => "会话文件名不是 UTF-8",
                "project bucket name is not valid UTF-8" => "项目目录名不是 UTF-8",
                "project bucket is not a directory" => "项目目录不是目录",
                "project bucket must be exactly 16 ASCII hex characters" => "项目目录名必须是 16 位十六进制字符",
                "legacy session bucket is not a 16-character hex id" => "旧版会话的项目目录名不是 16 位十六进制字符",
                other => return other.to_string().into(),
            }
            .into(),
        Msg::AcpAboutModel => "切换 Provider 或模型".into(),
        Msg::AcpAboutStatus => "查看会话状态".into(),
        Msg::AcpAboutConfig => "查看配置文件位置".into(),
        Msg::AcpAboutDiff => "查看 git diff".into(),
        Msg::AcpAboutUsage => "查看 CodingPlan 用量（分页：当前 / 总览 / 模型）".into(),
        Msg::AcpAboutCost => "查看本会话的 token 用量（任何模型）".into(),
        Msg::AcpAboutContext => "查看上下文用量明细".into(),
        Msg::AcpAboutCompact => "压缩对话历史".into(),
        Msg::AcpAboutUndo => "撤销一回合（对话回退）：/undo 或 /undo N".into(),
        Msg::AcpAboutPlan => "切换到 Plan 模式（只读探索）".into(),
        Msg::AcpAboutBuild => "切换到 Build 模式（完整执行）".into(),
        Msg::AcpAboutAuto => "切换到 Auto 模式（自动批准全部工具）".into(),
        Msg::AcpAboutEffort => "调整模型的思考强度（off / low / medium / high / xhigh / max）".into(),
        Msg::AcpAboutHelp => "显示帮助".into(),
        Msg::AcpAboutTodo => "查看待办清单；/todo add <任务> 追加一条，/todo clear 清空".into(),
        Msg::AcpHintUndo => "N（可省略，默认 1）".into(),
        Msg::AcpHintModel => "<模型 ID>".into(),
        Msg::AcpSessionGone => "会话已经不可用".into(),
        Msg::AcpContext { used, window, percent, model } => format!("上下文：{used}/{window} tokens（{percent}%）\n模型：{model}").into(),
        Msg::AcpOffDefault => "off（API 默认）".into(),
        Msg::AcpDefault => "（默认）".into(),
        Msg::AcpContextNote { used, window, percent } => format!("\n上下文：{used}/{window} tokens（{percent}%）").into(),
        Msg::AcpStatus { mode, model, cwd, effort, prompt, completion, context } => format!("模式：{mode}\n模型：{model}\n工作目录：{cwd}\n思考强度：{effort}\n用量：输入 {prompt} + 输出 {completion} tokens{context}").into(),
        Msg::AcpUsage { prompt, completion, total } => format!("输入 tokens：{prompt}\n输出 tokens：{completion}\n合计：{total}\n（费用需要价格表，请用 /usage 查看）").into(),
        Msg::AcpNoPlan => "还没有计划——可以让 agent 用待办工具列出步骤。".into(),
        Msg::AcpUndoNumber => "撤销：N 必须是大于等于 1 的数字".into(),
        Msg::AcpUndoOnly { turns } => format!("撤销：只有 {turns} 个回合可以退回").into(),
        Msg::AcpUndoBefore { prompt } => format!("撤销：已退回到「{prompt}」之前").into(),
        Msg::AcpUndoOne => "撤销：已退回一个回合".into(),
        Msg::AcpUndoUnknownAnswer => "撤销返回了这个版本不认识的结果".into(),
        Msg::AcpUndoFailed { why } => format!("撤销失败：{why}").into(),
        Msg::AcpCompactRequested { cwd } => format!("已请求压缩 {cwd} 的对话，下一次请求会在压缩后的上下文上继续").into(),
        Msg::AcpCompactFailed { error } => format!("压缩失败：{error}").into(),
        Msg::AcpNoChanges => "git diff：没有改动".into(),
        Msg::AcpApplied { command, value } => format!("/{command}：已设为 {value}").into(),
        Msg::AcpAvailableCommands => "可用命令：\n".into(),
        Msg::AcpConfigPath { path, variable } => format!("配置文件：{path}（设置 {variable} 可以改位置）").into(),
        Msg::AcpSignInAbout => "在浏览器里登录 CodingPlan。".into(),
        Msg::AcpSignInUnknownMethod => "不认识的登录方式".into(),
        Msg::AcpSignInRunning => "已经有一个登录或退出操作正在进行".into(),
        Msg::AcpSignInStartFailed => "没能开始 CodingPlan 登录".into(),
        Msg::AcpSignInWaitFailed => "没能等到 CodingPlan 登录结束".into(),
        Msg::AcpSignInIncomplete => "CodingPlan 登录没有完成。请查看浏览器，或运行 atomcode login。".into(),
        Msg::AcpSignOutClearFailed => "没能清除保存的登录信息".into(),
        Msg::AcpSignOutFailed => "没能完成退出登录".into(),
        Msg::AcpSignInReadFailed => "没能读取保存的 CodingPlan 登录信息".into(),
        Msg::AcpEffortOff => "关闭（API 默认）".into(),
        Msg::AcpEffortLow => "低".into(),
        Msg::AcpEffortMedium => "中".into(),
        Msg::AcpEffortHigh => "高".into(),
        Msg::AcpEffortXhigh => "很高".into(),
        Msg::AcpEffortMax => "最高".into(),
        Msg::AcpUnknownMode { mode } => format!("不认识的会话模式 `{mode}`").into(),
        Msg::AcpUnknownSession => "没有这个会话".into(),
        Msg::AcpSetModeFailed { error } => format!("切换模式失败：{error}").into(),
        Msg::AcpUnknownEffort { effort, choices } => format!("不认识的思考强度 `{effort}`，可以选：{choices}").into(),
        Msg::AcpEffortFailed { error } => format!("调整思考强度失败：{error}").into(),
        Msg::AcpModelFailed { error } => format!("切换模型失败：{error}").into(),
        Msg::AcpAllowOnce => "允许一次".into(),
        Msg::AcpRejectOnce => "拒绝这次".into(),
        Msg::AcpAnswerQuestions => "请回答下面的问题。".into(),
        Msg::AcpToolRead => "读取".into(),
        Msg::AcpToolOpen => "打开文件".into(),
        Msg::AcpToolList => "列出".into(),
        Msg::AcpToolImportPatch => "导入补丁".into(),
        Msg::AcpToolEdit => "编辑".into(),
        Msg::AcpToolWrite => "写入".into(),
        Msg::AcpToolReplace => "替换".into(),
        Msg::AcpToolApplyPatch => "应用补丁".into(),
        Msg::AcpToolEditFilesInParallel => "并行编辑多个文件".into(),
        Msg::AcpToolDelete => "删除文件".into(),
        Msg::AcpToolMove => "移动".into(),
        Msg::AcpToolSearchFor => "搜索".into(),
        Msg::AcpToolSearchTheWebFor => "联网搜索".into(),
        Msg::AcpToolFetch => "抓取".into(),
        Msg::AcpToolRun => "运行".into(),
        Msg::AcpToolCheckCommand => "查看命令".into(),
        Msg::AcpToolStopCommand => "停止命令".into(),
        Msg::AcpToolUpdatePlan => "更新计划".into(),
        Msg::AcpToolReport => "报告".into(),
        Msg::AcpProposedReplacement { before, after } => format!("准备替换的片段\n\n改前：\n{before}\n\n改后：\n{after}").into(),
        Msg::AcpProposedFile { content } => format!("准备写入的完整内容\n\n{content}").into(),
        Msg::AcpProposedSearch { search, replacement } => format!("准备执行的查找替换\n\n查找：\n{search}\n\n替换为：\n{replacement}").into(),
        Msg::AcpPreviewCut { text } => format!("{text}\n[预览已截断]").into(),
        Msg::AcpCredentialBlocked => "凭据保护拦下了一个不安全的命令。请在另一个终端里完成需要登录的步骤，再让 AtomCode 继续、跳过这一步或结束任务。不要把凭据粘贴到对话里。".into(),
        Msg::AcpCompactingRequested => "正在压缩对话上下文（手动请求）。".into(),
        Msg::AcpCompacting => "正在压缩对话上下文。".into(),
        Msg::AcpCompactNoChange => "压缩结束，对话没有变化。".into(),
        Msg::AcpCompactionStopped => "已停止压缩，对话没有改动。".into(),
        Msg::AcpCompactionFailed => "压缩对话失败。".into(),
        Msg::AcpCompacted { removed, before, after } => format!("对话上下文已压缩：移除 {removed} 条消息，{before} → {after} 字节。").into(),
        Msg::AcpToolCall => "工具调用".into(),
        Msg::AcpStopProvider => "模型服务出错".into(),
        Msg::AcpStopInternal => "agent 内部出错".into(),
        Msg::AcpStopTimeout => "这个回合超时了".into(),
        Msg::AcpStopOther => "这个回合异常结束".into(),
        Msg::AcpRetrying { seconds, attempt, of } => format!("{seconds} 秒后重试模型服务（第 {attempt} 次，共 {of} 次）。").into(),
        Msg::AcpRateLimitedFor { seconds } => format!("请求太频繁，{seconds} 秒后重试。").into(),
        Msg::AcpRateLimited => "请求太频繁，正在等待重试。".into(),
        Msg::AcpCommandOutput => "命令输出\n\n".into(),
        Msg::AcpInUseResume => "会话正在另一个 atomcode 进程里使用，请先关闭它再恢复".into(),
        Msg::AcpInUseDelete => "会话正在另一个 atomcode 进程里使用，请先关闭它再删除".into(),
        Msg::AcpResumeFailed { error } => format!("恢复会话失败：{error}").into(),
        Msg::AcpDeleteFailed { error } => format!("删除会话失败：{error}").into(),
        Msg::AcpAgentStopped => "agent 已经停止运行".into(),
        Msg::AcpModelMissing { model } => format!("模型 `{model}` 不可用").into(),
        Msg::CliStarting => "\n  正在启动 AtomCode…\n".into(),
        Msg::CliUserName { name } => format!("  名称：{name}").into(),
        Msg::CliUserEmail { email } => format!("  邮箱：{email}").into(),
        Msg::CliLoadedHooks => "\n已加载的 hook：".into(),
        Msg::CliHookConfigFiles => "\nhook 配置文件：".into(),
        Msg::CliDocumentation => "\n文档：".into(),
        Msg::CliHookEvent => "事件".into(),
        Msg::CliHookCount => "数量".into(),
        Msg::CliHookTotal => "合计".into(),
        Msg::CliHookCommand { command } => format!("  命令：   {command}").into(),
        Msg::CliHookTimeout { ms } => format!("  超时：   {ms} ms").into(),
        Msg::CliHookMatcher { matcher } => format!("  匹配：   {matcher}").into(),
        Msg::CliHookResult => "📋 结果：".into(),
        Msg::CliHookDuration { time } => format!("  耗时：   {time}").into(),
        Msg::CliHookStatus { status, detail } => format!("  状态：   {status}（{detail}）").into(),
        Msg::CliHookSuccess => "✅ 成功".into(),
        Msg::CliHookBlock => "⛔ 拦下".into(),
        Msg::CliHookFailure => "❌ 失败".into(),
        Msg::CliHooksCount { hooks } => format!("{hooks} 个 hook").into(),
        Msg::CliHooksOne => "1 个 hook".into(),
        Msg::CliHooksDisabled { counts, disabled } => format!("{counts}，停用 {disabled} 个").into(),
        Msg::CliHooksFileLoaded { label, path, counts } => format!("  ✓ {label} {path}  （{counts}）").into(),
        Msg::CliHooksGlobal => "全局：".into(),
        Msg::CliHooksProject => "项目：".into(),
        Msg::CliMarketplaceLine { name, source, commit, plugins } => format!("  {name}  {source}  {commit}  （{plugins} 个插件）").into(),
        Msg::CliLatestVersion { version } => format!("==> 最新版本：{version}").into(),
        Msg::CliVerifying => "\n==> 正在校验 SHA256".into(),
        Msg::AcpEffort => "模型思考强度".into(),
        Msg::ScheduleStatusWord { code } => match code {
            "ok" => "成功",
            "success" => "成功",
            "error" => "失败",
            "failed" => "失败",
            "running" => "运行中",
            "interrupted" => "被中断",
            "rejected" => "被拒绝",
            "registered" => "已登记",
            "missing" => "没有登记",
            "unknown" => "未知",
            other => return other.to_string().into(),
        }
        .into(),
        Msg::CliScheduleLine { id, title, next, last, state, registration } => format!("  {id} | {title} | 下次：{next} | 上次：{last} | {state} | {registration}").into(),
        Msg::CliScheduleOn => "启用".into(),
        Msg::CliScheduleOff => "停用".into(),
        Msg::CliScheduleEnabled { id } => format!("  已启用任务 {id}").into(),
        Msg::CliScheduleDisabled { id } => format!("  已停用任务 {id}").into(),
        Msg::CliScheduleStarted { at, run } => format!("{at} · 开始运行 · {run}").into(),
        Msg::PlanStatusWord { code } => match code {
            "not_authenticated" => "未登录",
            "auth_unavailable" => "读不到登录信息",
            "auth_expired" => "登录已过期",
            "config_unavailable" => "读不到配置",
            "offline" => "离线",
            "unavailable" => "暂时查不到",
            "no_plan" => "没有套餐",
            "available" => "可用",
            "unknown" => "未知",
            "calls" => "调用次数",
            other => return other.to_string().into(),
        }
        .into(),
        Msg::CliPlanLine { plan, expires } => format!("CodingPlan {plan}（到期时间：{expires}）").into(),
        Msg::CliPlanStatus { status } => format!("CodingPlan：{status}").into(),
        Msg::CliPlanWindow { hours, metric, percent, resets } => format!("{hours} 小时 {metric}  已用 {percent}%  重置时间 {resets}").into(),
        Msg::CliPlanWindowUsedUp { hours, metric, percent, resets } => format!("{hours} 小时 {metric}  已用 {percent}%（已用完）  重置时间 {resets}").into(),
        Msg::CliFindingCounts { findings, p0, p1, p2, p3 } => format!("{findings} 个问题：P0 {p0} 个，P1 {p1} 个，P2 {p2} 个，P3 {p3} 个\n\n").into(),
        Msg::ReviewActivity => "审查".into(),
        Msg::ReviewActivityFindings { findings } => format!("{findings} 个问题").into(),
        Msg::ReviewActivityFindingOne => "1 个问题".into(),
        Msg::ReviewActivityReporting => "正在记录问题".into(),
        Msg::ReviewActivityPreparing => "正在准备改动".into(),
        Msg::ReviewActivityAnalyzing { files } => format!("正在分析 {files} 个文件").into(),
        Msg::ReviewActivityFinished { seconds } => format!("已完成，用时 {seconds} 秒").into(),
        Msg::ReviewActivityIncomplete { seconds } => format!("没有完成，用时 {seconds} 秒").into(),
        Msg::ReviewActivityVerifying { findings } => format!("正在复核 {findings} 个问题").into(),
        Msg::ReviewActivityBatch { at, of } => format!("第 {at}/{of} 批").into(),
        Msg::ReviewActivityRetryPart { batch, at, of } => format!("{batch}，重试第 {at}/{of} 部分").into(),
        Msg::TuiSpecLine { seq, bytes, note } => format!("#{seq} · {bytes} 字节 · {note}").into(),
        Msg::TuiSpecBudget { title, used, budget } => format!("{title} · {used} / {budget} 字节").into(),
}
}

#[cfg(test)]
mod codingplan_crypto_tests {
    use super::*;
    use crate::product::Msg;

    #[test]
    fn zh_official_build_required_mentions_official_and_releases() {
        let s = zh_cn(Msg::CpOfficialBuildRequired);
        assert!(s.contains("官方"));
        assert!(s.contains("releases") || s.contains("发布"));
    }

    #[test]
    fn zh_stale_clock_mentions_time() {
        let s = zh_cn(Msg::CpSignStaleClockSkew);
        assert!(s.contains("时间") || s.contains("时钟"));
    }

    #[test]
    fn zh_replay_persisted_is_non_empty() {
        let s = zh_cn(Msg::CpSignReplayPersisted);
        assert!(!s.is_empty());
    }

    #[test]
    fn zh_version_too_old_mentions_upgrade() {
        let s = zh_cn(Msg::CpSignVersionTooOld);
        assert!(s.contains("升级") || s.contains("更新"));
    }

    #[test]
    fn zh_upgrade_required_is_non_empty() {
        let s = zh_cn(Msg::CpUpgradeRequired);
        assert!(!s.is_empty());
    }

    #[test]
    fn zh_conhost_scroll_hint_recommends_windows_terminal() {
        let s = zh_cn(Msg::ConhostScrollHint);
        assert!(s.contains("Windows Terminal"));
        assert!(s.contains("滚"));
    }
}

/// 同 `en.rs` 的对应函数：重载在这条提示打印之前就已经做完，这里报的是结果。
fn plugin_reload_summary(loaded: usize, skipped: usize, show_details_hint: bool) -> String {
    let mut out = format!("已加载 {loaded} 个技能");
    if skipped > 0 {
        out.push_str(&format!("，跳过 {skipped} 个"));
    }
    if show_details_hint {
        out.push_str("（Ctrl+O 查看详情）");
    }
    out
}
