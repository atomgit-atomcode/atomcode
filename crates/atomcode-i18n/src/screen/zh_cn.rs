//! 屏幕的中文表。
//!
//! 措辞从 `atomcode-tui` 里逐字搬来；标点与引号后来按 `docs/i18n-style.md` 统一成全角。

use super::messages::Msg;
use std::borrow::Cow;

pub(super) fn zh_cn(msg: Msg<'_>) -> Cow<'static, str> {
    match msg {
        Msg::ModelCardViewing => "正在浏览".into(),
        Msg::ModelCardReadOnly => "仅查看评测，不会切换当前模型。".into(),
        Msg::ModelCardWebHint => "完整评测与对比：关闭面板后输入 /webui，在模型列表点 ⓘ。".into(),
        Msg::ModelCardScore => "分数".into(),
        Msg::ModelCardRank => "排名/参评".into(),

        Msg::ModelCardNoPublic => "当前评测目录未收录此型号，暂无公开评测数据。模型仍可使用，缺失不记为零分。".into(),
        Msg::ModelCardTitle => "模型卡".into(),
        Msg::ModelCardEmpty => "暂无已验证映射。←/→ 可浏览明确型号目录。".into(),
        Msg::ModelCardHelp => "↑↓ 滚动 · ←→ 浏览型号 · d 数据说明 · Esc 返回".into(),
        Msg::ModelCardScope => "排名来自完整评测集；仅比较同任务、同比较集。无数据不代表不具备能力。".into(),
        Msg::ModelCardConfigured => "所选配置".into(),
        Msg::ModelCardBenchmarks => "公开评测".into(),
        Msg::ModelCardTasks => "任务表现".into(),
        Msg::ModelCardNotes => "数据说明".into(),
        Msg::ModelCardDifferent => "条件或比较集不同".into(),
        Msg::ModelCardEvidence => "评测证据".into(),
        Msg::ModelCardSparse => "评测数据较少".into(),
        Msg::ModelCardBest => "相对强项".into(),
        Msg::ModelCardWorst => "相对弱项".into(),
        Msg::ModelCardAgents => "Agent 任务".into(),
        Msg::ModelCardCoding => "编程".into(),
        Msg::ModelCardChat => "聊天与写作".into(),
        Msg::ModelCardMath => "数学".into(),
        Msg::ModelCardVision => "视觉与文档".into(),
        Msg::ModelCardSearch => "网页搜索".into(),

        Msg::AutomationOlder => "加载更早的运行记录".into(),
        Msg::AutomationTitle => "自动化任务".into(),
        Msg::AutomationEmpty => "暂无自动化任务".into(),
        Msg::AutomationManage => "管理自动化任务".into(),
        Msg::AutomationFinish => "完成任务编辑".into(),
        Msg::AutomationNew => "+ 新建任务".into(),
        Msg::AutomationNewName => "新任务".into(),
        Msg::AutomationEnabled => "已启用".into(),
        Msg::AutomationPaused => "已暂停".into(),
        Msg::AutomationUpdated => "任务已更新".into(),
        Msg::AutomationAdmitted => "运行请求已受理，可在运行记录中查看结果".into(),
        Msg::AutomationRegistrationChecked => "已检查系统调度".into(),
        Msg::AutomationHistory => "运行记录".into(),
        Msg::AutomationEdit => "编辑任务".into(),
        Msg::AutomationPause => "暂停计划".into(),
        Msg::AutomationEnable => "启用计划".into(),
        Msg::AutomationRun => "立即运行".into(),
        Msg::AutomationRepair => "修复系统调度".into(),
        Msg::AutomationDelete => "删除任务".into(),
        Msg::AutomationName => "任务名称".into(),
        Msg::AutomationKeep => "编辑时直接按 Enter 保留原值".into(),
        Msg::AutomationInstructions => "任务指令".into(),
        Msg::AutomationRepeat => "重复规则".into(),
        Msg::AutomationDaily => "每天".into(),
        Msg::AutomationWeekly => "每周".into(),
        Msg::AutomationHourly => "每小时".into(),
        Msg::AutomationInterval => "固定间隔".into(),
        Msg::AutomationTime => "时间 / 间隔".into(),
        Msg::AutomationTimeHint => "每天 HH:MM · 每周 1@HH:MM（周一为 1）· 间隔分钟数".into(),
        Msg::AutomationPermissions => "无人值守权限".into(),
        Msg::AutomationReadOnly => "只读分析".into(),
        Msg::AutomationAllowEdits => "允许编辑；高风险命令仍拒绝执行".into(),
        Msg::AutomationAuto => "自动（无人值守时仍会降级为允许编辑）".into(),
        Msg::AutomationDeleteConfirm => "确定删除任务？".into(),
        Msg::AutomationConfirm => "确认自动化任务".into(),
        Msg::AutomationModelHint => "按执行主机的本地时间运行，使用当前默认模型。".into(),
        Msg::AutomationDeleteHint => "停止未来触发；已启动的运行及历史记录保留。".into(),
        Msg::AutomationConfirmHint => "每次在独立会话中执行。Enter 确认，Esc 取消。".into(),
        Msg::AutomationSaved => "任务已保存".into(),
        Msg::InjectedFromSession { from } => format!("来自其他会话 {from}").into(),
        Msg::MemoryEmpty => Cow::Borrowed("这一范围暂无记忆。"),

        // ── 命令分发 ──
        Msg::CmdNoSuch { name } => {
            format!("没有 /{name} 这条命令，输入 /help 看有哪些").into()
        }
        Msg::CmdNoSuchDidYouMean { name, near } => format!("没有 /{name}；你是指 {near}？").into(),

        // ── 布局错误 ──
        Msg::LayoutNoSuchModule { name, available } => {
            format!("没有叫 `{name}` 的模块；现有的是：{available}").into()
        }
        Msg::LayoutNotOnScreen { module } => format!("`{module}` 本来就不在屏幕上").into(),
        Msg::LayoutAlreadyOnScreen { module } => format!("`{module}` 已经在屏幕上了").into(),
        Msg::LayoutDrawnTwice { module } => {
            format!("`{module}` 被写了两遍：既在流尾部、又是独立面板，会被画两次").into()
        }

        // ── 当下 ──
        Msg::UpgradeProgressDownloading => "正在下载更新".into(),
        Msg::UpgradeProgressEta { seconds } => format!("剩余约 {seconds} 秒").into(),
        Msg::UpgradeProgressEtaUnknown => "剩余时间 —".into(),
        Msg::MomentQuitAgain => "再按 Ctrl+C 退出".into(),
        Msg::MomentEofAgain => "再按 Ctrl+D 退出".into(),

        // ── 浮层 ──
        Msg::OverlayEmptyFile => "  （空文件）".into(),
        Msg::OverlayNoMatch => "  没有匹配的".into(),
        Msg::SheetListLegend { typed: false } => "↑↓ 选 · enter 打开 · 打字筛选 · esc 关闭".into(),
        Msg::SheetListLegend { typed: true } => "↑↓ 选 · enter 打开（没有匹配时去打的那个）· tab 补全 · esc 关闭".into(),
        Msg::SheetReadLegend { back: false } => "↑↓ 滚动 · PgUp/PgDn 翻页 · Home/End 首尾 · esc 关闭".into(),
        Msg::SheetReadLegend { back: true } => "↑↓ 滚动 · PgUp/PgDn 翻页 · Home/End 首尾 · esc 回到列表".into(),
        Msg::SheetDocLegend { back, tabs, links } => format!(
            "{}↑↓ 滚动 · PgUp/PgDn 翻页 · {}esc {}",
            if tabs { "tab 切换 · " } else { "" },
            if links { "点击标题打开链接 · " } else { "" },
            if back { "回到列表" } else { "关闭" },
        )
        .into(),
        Msg::HelpTitle => "帮助".into(),
        Msg::HelpTabCommands => "命令".into(),
        Msg::HelpTabKeys => "快捷键".into(),
        Msg::HelpLegend { pick: true } => "tab 切换 · ↑↓ 选 · enter 填入输入框 · 打字搜索 · esc 关闭".into(),
        Msg::HelpLegend { pick: false } => "tab 切换 · ↑↓ 选 · 打字搜索 · esc 关闭".into(),
        Msg::HelpNoCustomCommands => "还没有自定义命令。把 <名称>.md 放进 {user_dir}/commands/（所有项目）或 {project_dir}/commands/（当前项目），就会列在这里。".into(),
        Msg::DiffListTitle { workspace: false } => "这个会话改过的文件".into(),
        Msg::DiffListTitle { workspace: true } => "工作区里还没提交的改动(git)".into(),
        Msg::DiffFilesChanged { count } => format!("{count} 个文件有改动  ").into(),
        Msg::ViewPickerTitle => "挑一个文件看 · 打字搜索".into(),
        Msg::ViewPickerEmpty => "这里还没有能看的文件".into(),

        // ── 补全菜单与策略介入 ──
        Msg::MentionAll => "全部".into(),
        Msg::MentionFiles => "文件与目录".into(),
        Msg::MentionEmpty => "  暂无匹配条目".into(),
        Msg::MentionLegend => "  Enter/Tab 插入 · Esc 关闭 · ↑/↓ 选择 · ←/→ 切换分类".into(),
        Msg::MentionSessions => "会话".into(),
        Msg::MentionSessionsWorkspace => "会话 · 本工作区".into(),
        Msg::MentionSelected => "已选中".into(),
        Msg::MentionFilter => "切换类别 · Enter / Tab".into(),
        Msg::MentionSessionTurns { count } => format!("{count} 轮").into(),
        Msg::MenuFolder => "目录".into(),

        // ── 模型提供方面板 ──

        // ── 设置何时生效 ──
        Msg::AppliesImmediately => "立即".into(),
        Msg::AppliesNextTurn => "下一轮".into(),
        Msg::AppliesReload => "重新加载".into(),
        Msg::AppliesReprepare => "重建能力".into(),
        Msg::AppliesRestart => "重启后".into(),
        Msg::AppliesNextWebuiStart => "下次启动 WebUI".into(),

        // ── 公共控件 ──
        Msg::ListEmpty => "（空）".into(),
        Msg::ListMore { count } => format!("  …还有 {count} 项").into(),

        // ── 时间与时长 ──
        Msg::LastedSeconds { s } => format!("{s} 秒").into(),
        Msg::LastedMinutes { m } => format!("{m} 分").into(),
        Msg::LastedMinutesSeconds { m, s } => format!("{m} 分 {s} 秒").into(),
        Msg::LastedHours { h } => format!("{h} 小时").into(),
        Msg::LastedHoursMinutes { h, m } => format!("{h} 小时 {m} 分").into(),

        // ── 工具树 ──
        Msg::ToolsStateOn => "模型能调".into(),
        Msg::ToolsStateOff => "本次会话关掉的".into(),
        Msg::ToolsStateExcluded => "配置排除的".into(),
        Msg::ToolsExcludedByConfig { name } => {
            format!("`{name}` 是这棵树的配置排除掉的 —— 改配置才能放回来").into()
        }
        Msg::ToolsTurningOff { name } => format!("正在关掉 {name}…").into(),
        Msg::ToolsTurningOn { name } => format!("正在放回 {name}…").into(),

        // ── 向导 ──
        Msg::WizardBack => " · ← 上一步".into(),
        Msg::WizardNoteKeys { back } => format!("enter 继续{back} · esc 放弃").into(),
        Msg::WizardChooseKeys { back } => format!("↑↓ 选 · enter 确定{back} · esc 放弃").into(),
        Msg::WizardTypeKeys { back } => format!("enter 确定{back} · esc 放弃").into(),
        Msg::WizardWaitSkippableKeys => "enter 跳过 · esc 放弃".into(),
        Msg::WizardWaitKeys => "esc 放弃".into(),
        Msg::WizardWaiting { spinner } => format!("  {spinner} 等待中").into(),

        // ── 模型向人提问 ──
        Msg::AskStepLimitQuestion => "这一轮已经跑了很多步。继续吗？".into(),
        Msg::AskStepLimitTitle => "步数上限".into(),
        Msg::AskTruncatedQuestion => "输出连续被截断，自动恢复已停止。继续吗？".into(),
        Msg::AskReasoningTruncatedQuestion => "模型连续思考达到输出上限，尚未生成正文。自动恢复已停止，继续尝试吗？".into(),
        Msg::AskNoProgressTruncatedQuestion => "输出达到上限，仍无正文或完整工具调用。自动恢复已停止，继续尝试吗？".into(),
        Msg::AskLowerEffortOnce => "以较低思考强度重试一次".into(),
        Msg::AskTruncatedTitle => "输出截断".into(),
        Msg::AskContinue => "继续".into(),
        Msg::AskStop => "停下".into(),
        Msg::AskYes => "好".into(),
        Msg::AskNo => "不了".into(),
        Msg::AskAlwaysAllow => "总是允许".into(),
        Msg::AskMemberRequests { name } => format!("成员 {name} 请求 ").into(),
        Msg::AskLinesChars { lines, chars } => format!("{lines} 行 · {chars} 字").into(),

        // ── 提问面板 ──
        Msg::AskLegendChoose => "选择".into(),
        Msg::AskLegendReviewCommand => "复核新命令".into(),
        Msg::AskLegendConfirm => "确认".into(),
        Msg::AskLegendPanelFirst => "先按 esc 关闭打开着的面板，再回到这里选择".into(),
        Msg::AskFromMember { who } => format!("来自成员 {who}").into(),
        Msg::AskGrantWholeTool => "这个工具的全部调用".into(),
        Msg::AskGrantOnly { what } => format!("仅限 {what}").into(),
        Msg::AskTypeSomething => "自己输入…".into(),
        Msg::AskChatInstead => "改为直接对话".into(),
        Msg::AskSubmit => "提交".into(),
        Msg::AskNext => "下一题".into(),
        Msg::AskReviewTitle => "核对你的回答".into(),
        Msg::AskReviewReady => "确认提交这些回答吗？".into(),
        Msg::AskReviewSend => "提交回答".into(),
        Msg::AskReviewCancel => "取消".into(),
        Msg::AskUnanswered => "（未回答）".into(),
        Msg::AskPending { id } => format!("等待窗口已结束（#{id}）· /goal questions 查看当前待答").into(),
        Msg::AskLegendToggle => "勾选".into(),
        Msg::AskLegendSwitch => "切换题目".into(),
        Msg::AskLegendCaret => "移动光标".into(),
        Msg::AskLegendEdit => "编辑此项".into(),
        Msg::AskLegendCancelEdit => "取消编辑".into(),

        // ── 输入行 ──
        Msg::InputAnswerKeys => "密码 · 不显示不留存 · enter 送出 · esc 不给".into(),
        Msg::InputHistoryNth { nth, total } => format!("历史 {nth}/{total}").into(),
        Msg::InputClipboardImage => "剪贴板有图片 · ctrl+v 粘贴".into(),
        Msg::InputClipboardImageMac => "剪贴板有图片 · 按 Ctrl+V 或用 /paste 粘贴".into(),
        Msg::InputClipboardImageAltOrCommand => "剪贴板有图片 · ctrl+alt+v 或 /paste 粘贴".into(),
        Msg::InputSearchNth { query, nth, total } =>
            format!("搜索「{query}」{nth}/{total}").into(),
        Msg::InputSearchNone { query } => format!("搜索「{query}」无匹配").into(),
        Msg::InputSearchPrompt => "搜索历史 · 输入关键字".into(),
        Msg::ComposerInterrupted => "已中断 · 接下来做什么？".into(),

        // ── 状态栏 ──
        Msg::StatusMember { name } => format!("成员 {name}").into(),
        Msg::StatusStopping => "停止中".into(),
        Msg::GoalStageContinuing { detail } => format!("目标还没有达成，继续进行：{detail}").into(),
        Msg::GoalStagePaused { detail } => format!("目标已暂停 · {detail}").into(),
        Msg::GoalEvaluatorRecovery { attempt: 0, .. } => "正在评估目标".into(),
        Msg::GoalProviderRecovery { secs: 0, .. } => "正在重试模型请求".into(),
        Msg::GoalEvaluatorRecovery { secs: 0, .. } => "正在重试目标评估".into(),
        Msg::GoalProviderRecovery { attempt, max, secs } => format!("模型恢复 {attempt}/{max} · {secs}s").into(),
        Msg::GoalEvaluatorRecovery { attempt, max, secs } => format!("评估恢复 {attempt}/{max} · {secs}s").into(),
        Msg::StatusGoal => "目标".into(),
        Msg::StatusLoop => "循环".into(),
        Msg::StatusRoundsHeld { kind, rounds, why } => {
            format!("{kind} 第 {rounds} 轮 · 停着：{why}").into()
        }
        Msg::StatusRounds { kind, rounds } => format!("{kind} 第 {rounds} 轮").into(),

        // ── 团队面板 ──
        Msg::TeamHeaderFocused { count, background } => format!(
            "{} · ↑↓ 选 · Enter 切换 · Esc 返回",
            team_zh(count, background)
        )
        .into(),
        Msg::TeamHeader { count, background } => {
            format!("{} · ↓ 选择查看", team_zh(count, background)).into()
        }
        Msg::TeamHeaderAllIdle { count } => format!("团队 · {count} 名成员空闲 · ↓ 选择查看").into(),
        Msg::MemberReportedBack { name } => format!("{name} 汇报回来了").into(),
        Msg::MemberTurnCancelled { name } => format!("{name} 被取消了").into(),
        Msg::MemberTurnEndedEarly { name, why } => format!("{name} 这一轮异常结束({why})").into(),
        Msg::TeamLead => "main".into(),
        Msg::TeamBackgroundRole => "后台".into(),
        Msg::TeamBackgroundWaiting => "等你回答".into(),
        Msg::TeamViewing => " 正在看".into(),
        Msg::TeamWorkingRound { round } => format!("第 {round} 轮").into(),

        // ── 待办折叠块 ──
        Msg::TodoListed => "计划清单：".into(),
        Msg::TodoUsage { other } =>
            format!("`/todo {other}`？它只认：不带参数（列出清单）、`add <任务>`、`clear`、`show`、`hide`、`toggle`").into(),
        Msg::TodoCounts {
            completed,
            in_progress,
            open,
        } => format!("（{completed} 已完成，{in_progress} 进行中，{open} 待办）").into(),

        // ── 工具面板 ──
        Msg::ToolsPanelCounts { on, off } => format!("{on} 个能调 · {off} 个关掉的").into(),
        Msg::ToolsPanelNoneMounted => "  这棵树一个工具都没挂".into(),
        Msg::ToolsPanelNoMatch => "  没有匹配的工具".into(),
        Msg::ToolsPanelStopWaiting => "不等了".into(),
        Msg::ToolsLegendChoose => "选择".into(),
        Msg::ToolsLegendToggle => "开 / 关".into(),
        Msg::ToolsLegendTyping => "打字".into(),
        Msg::ToolsLegendFilter => "筛".into(),
        Msg::ToolsLegendClose => "收起".into(),

        Msg::RewindPanelAbout => "  把代码和 / 或对话，回到这一句之前…".into(),
        Msg::RewindPanelReading => "正在读这次会话走过的回合…".into(),
        Msg::RewindPanelGoing { turn } => format!("正在回到第 {turn} 回合之前…").into(),
        Msg::RewindPanelNoPoints => "  还没有能回到的回合".into(),
        Msg::RewindPanelStopWaiting => "不看了".into(),
        Msg::RewindPanelCurrent => "（当前）".into(),
        Msg::RewindPanelDetailsOmitted => "已省略文件明细".into(),
        Msg::RewindPanelNoCodeChanges => "没有代码改动".into(),
        Msg::RewindPanelFiles { files } => format!("{files} 个文件").into(),
        Msg::RewindPanelTurnNoCheckpoint => "本轮未保留代码回退点。".into(),
        Msg::RewindPanelOtherEdits => "这些文件里可能有你手动改的内容，回退会一起撤掉：".into(),
        Msg::RewindAskedAgain => "会话或文件有变化，请重新核对。".into(),
        Msg::RewindPanelKeepOtherEdits => "先不回退".into(),
        Msg::RewindPanelTakeOtherEdits => "照样回退，这些改动一起撤掉".into(),
        Msg::RewindPanelEnlarge => "请放大窗口再确认 · Esc 返回".into(),
        Msg::RewindConfirmationExpired => "回退确认已失效，未做任何改动。请重新发起回退。".into(),
        Msg::RewindOtherEditsHidden { above, below } => format!("PgUp/PgDn 翻看 · 上方 {above} 行，下方 {below} 行").into(),
        Msg::RewindPanelScopeAsk => "  回到那儿，把什么一起带回去？".into(),
        Msg::RewindCodeNotEnabled => "工作区回退已被 ATOMCODE_CODE_REWIND 关闭，去掉这个环境变量即可开启".into(),
        Msg::RewindCodeNoSession => "这次会话不落盘，工作区回不去".into(),
        Msg::RewindCodeFailed => "代码回退暂不可用，可选择只回退对话。详情见日志。".into(),
        Msg::RewindPanelTurnNoFiles => "从这一回合起没改过文件，能回的只有对话".into(),
        Msg::RewindLegendChoose => "挑一个".into(),
        Msg::RewindLegendContinue => "下一步".into(),
        Msg::RewindLegendGo => "就回这儿".into(),
        Msg::RewindLegendBack => "回上一步".into(),
        Msg::RewindLegendClose => "算了".into(),
        Msg::RewindPointsUnreadable => "暂时无法读取回退点，请稍后重试。详情见日志。".into(),
        Msg::RewindFailed => "回退未完成，请重试或选择其他回退点。详情见日志。".into(),
        Msg::NoRewindPanel => "这个屏幕没有回退面板：启动器没有提供 `tui-panel-rewind`".into(),
        Msg::NoResumeStore => "这个屏幕删不掉会话：启动器没有提供 `tui-resume-store`".into(),
        Msg::NoPlaces => "这个屏幕存不了书签：启动器没有提供 `tui-places`".into(),
        Msg::CdBookmarked => "标过的".into(),
        Msg::CdRecent => "最近在这儿干过活".into(),
        Msg::CdPinned { dir } => format!("{dir} 已标上——`/cd` 会先给它").into(),
        Msg::CdUnpinned { dir } => format!("{dir} 的标记取消了").into(),
        Msg::ResumeDeleteArmed => "再按一次就删掉它".into(),
        Msg::ResumeHeldRunning => "● 运行中（别处）".into(),
        Msg::ResumeHeldWaiting => "● 待回答（别处）".into(),
        Msg::ResumeHeldOpen => "● 已在别处打开".into(),
        Msg::ResumeInterrupted => "● 没做完".into(),
        Msg::ResumeUnread => "● 有新结果".into(),
        Msg::ResumePreviewWaiting => "正在读它最后聊了什么…".into(),
        Msg::ResumeDeleted { id } => format!("会话 {id} 已删除").into(),
        Msg::ResumeDeleteFailed { why } => format!("没删掉：{why}").into(),
        Msg::NoResumePanel => "这个屏幕没有恢复面板：启动器没有提供 `tui-panel-resume`".into(),
        Msg::NoSheetPanel => "这个屏幕没有底部单子：启动器没有提供 `tui-panel-sheet`".into(),
        Msg::NoRewind => "这个屏幕回不了会话：启动器没有提供 `tui-rewind`".into(),
        Msg::ScreenNotConnectedRewind => "屏上没有 agent，没有回合可回".into(),

        // ── 对话里的旁注 ──
        Msg::TranscriptCompacted { through } => {
            format!("已压缩模型的早前上下文（到 #{through}）；保留的开场消息是历史参考，不是新指令。原始历史仍可向上查看。").into()
        }
        Msg::TranscriptShortened { count } => {
            format!("模型看到的 {count} 处工具输出被就地换短了；这里显示的仍是原文").into()
        }
        Msg::TranscriptWebSources => "网页来源".into(),
        Msg::TranscriptProviderRetry { reason, seconds, attempt, max } => {
            format!("请求失败：{reason} —— {seconds} 秒后重试({attempt}/{max})").into()
        }
        Msg::InjectedFromBackground => "来自后台".into(),
        Msg::InjectedFromLead => "来自 main".into(),
        Msg::TranscriptRateLimitWaiting { secs } => format!("限流，{secs}s 后自动继续…").into(),
        Msg::TranscriptWindowExhausted { until, left } => {
            let left = left.map(|l| format!("（还有 {l}）")).unwrap_or_default();
            let when = if until.is_empty() {
                "稍后恢复".to_string()
            } else {
                format!("约 {until} 恢复")
            };
            format!("5 小时窗口已用尽，{when}{left} · 已保留已完成内容 · 可换模型或稍后重试").into()
        }
        Msg::TranscriptRateLimitedElsewhere { reason, left } => {
            let reason = reason.map(|r| format!("：{r}")).unwrap_or_default();
            let left = left.map(|l| format!("（约 {l} 后可重试）")).unwrap_or_default();
            format!("限流（HTTP 429）{reason}{left} · 已保留已完成内容 · 稍后重试或换模型").into()
        }
        Msg::TranscriptMemberEnded => "这个成员已经结束，不会再说话了".into(),

        // ── what each command is for (`commands.rs`) ──
        Msg::CmdAboutQuit => "退出".into(),
        Msg::CmdAboutReasoning => "思考：展开或隐藏已收到的内容".into(),
        Msg::CmdAboutErrors => "展开或折叠模型错误的原始详情".into(),
        Msg::CmdAboutTools => "工具输出：全部、单个摘要、成组摘要；不带参数则循环".into(),
        Msg::CmdAboutShowInject => "环境注入：收起、只留标签、全文，循环；不带名字则全部".into(),
        Msg::CmdAboutMouse => "把鼠标交还终端，或收回来".into(),
        Msg::RecapLabel => "※ 回顾：".into(),
        Msg::RecapAsked => "正在写回顾…".into(),
        Msg::RecapLeadOnly => "请回到主会话再使用 /recap。".into(),
        Msg::RecapAfterTurn => "这一轮还没结束，结束后再用 /recap".into(),
        Msg::RecapNothingYet => "还没有可以回顾的对话".into(),
        Msg::RecapFailed => "没能写出回顾，可以再试一次 /recap".into(),
        Msg::ProviderDiscoverUnsupported => "这个协议没有模型列表接口，请手动输入模型 ID。".into(),
        Msg::ProviderDiscovering => "正在从服务端拉取模型列表…（Esc 取消）".into(),
        Msg::ProviderCatalogCandidates => "models.dev 目录候选 · 账号可用性未验证".into(),
        Msg::ProviderNotProvided => "未提供".into(),
        Msg::ProviderManualAdd => "手动添加".into(),
        Msg::ProviderConnected => crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::McpStatusConnected),
        Msg::ProviderAvailable => "添加连接".into(),
        Msg::ProviderCapabilitiesUnknown => "能力未声明".into(),
        Msg::ProviderOutputLimit => "最大输出".into(),
        Msg::ProviderConnectTitle { id } => format!("连接 {id}").into(),
        Msg::DiscoverNotAListing => "服务端返回的不是模型列表".into(),
        Msg::DiscoverTimedOut => "服务端没在 10 秒内回答".into(),
        Msg::DiscoverTooLarge => "返回的列表超过 4 MiB".into(),
        Msg::DiscoverStatus { status, key } => match key {
            true => format!("服务端返回 HTTP {status}，请检查 API key").into(),
            false => format!("服务端返回 HTTP {status}").into(),
        },
        Msg::OllamaUnavailable { endpoint, local } => if local {
            format!("无法连接 Ollama：{endpoint}。请在运行 atomcode 的机器上执行 `ollama serve`，然后按 Ctrl+F 重试。默认端口为 11434；使用其他端口时请修改地址。")
        } else {
            format!("无法连接 Ollama：{endpoint}。请检查目标机器上的 `ollama serve` 服务、地址、端口和网络访问，然后按 Ctrl+F 重试。")
        }.into(),
        Msg::OllamaModelsFound { count } => format!("Ollama 正在运行 · {count} 个模型 · 回车继续 · Ctrl+F 刷新").into(),
        Msg::DiscoverUnreachable => "连不上服务端".into(),
        Msg::ProviderDiscoverFailed { why } => {
            format!("没拉到模型列表：{why}。可以手动输入模型 ID。").into()
        }
        Msg::StatusNeedsApproval => "等待审批".into(),
        Msg::StatusNeedsAnswer => "等待回答".into(),
        Msg::StatusNeedsPassword => "等待输入密码".into(),
        Msg::SuspendUnsupported => {
            "这里没法挂起(Ctrl+Z)：Windows 没有，或启动方设成了不许挂起。单条命令可以用 !命令，或另开一个终端。".into()
        }
        Msg::CmdAboutRead => "在终端内阅读对话和展开的工具输出".into(),
        Msg::ReadLegend => "Esc 返回 · ↑↓/jk · PgUp/Dn/^B/F 翻页 · ^U/D 半页 · Home/End 首尾".into(),
        Msg::ReadUnavailable => "当前界面未挂载阅读面板。".into(),
        Msg::CmdAboutRaw => "把整段对话原样打到终端里，用终端自己的拖选、滚动、搜索；按任意键回来".into(),
        Msg::CmdAboutKeys => "列出快捷键".into(),
        Msg::CmdAboutTodo => "列出计划清单；`add <任务>` 加一项、`clear` 清空；`show`/`hide` 开关面板".into(),
        Msg::CmdAboutTeam => "展开或折叠团队面板".into(),
        Msg::CmdAboutPatch => "无损导入 unified diff 文件；确认输入框中的引用后发送".into(),
        Msg::PatchTooLarge => "补丁超过 8 MiB 导入上限".into(),
        Msg::PatchLeadOnly => "请先返回主会话，再导入补丁。".into(),
        Msg::PatchContextChanged => "会话已变更，请在目标会话重新导入补丁。".into(),
        Msg::SpecLeadOnly => "请返回主会话管理任务规范。".into(),
        Msg::SpecChanged => "会话已变更，请在目标会话重新打开 /spec。".into(),
        Msg::SpecTitle => "任务规范".into(),
        Msg::SpecOlder => "更早的消息".into(),
        Msg::SpecReview => "请先核对完整原文再操作".into(),
        Msg::SpecPin => "固定为任务规范".into(),
        Msg::SpecUnpin => "解除固定".into(),
        Msg::PatchReady => "请用 apply_patch 应用这份已导入的用户补丁，使用其 artifact_id 和完整 file_paths，不要复述补丁正文：".into(),
        Msg::CmdAboutPaste => "把剪贴板（或一个文件）的内容放进输入框；Ctrl+V 被终端或系统拦下时用它".into(),
        Msg::CmdAboutConfig => "拉出设置面板：搜索、改值；esc 关".into(),
        Msg::CmdAboutTheme => "打开终端主题设置，重启后生效".into(),
        Msg::CmdAboutProviderPanel => "拉出 provider 面板：账号与模型，增改删；enter 换过去，esc 关".into(),
        Msg::CmdAboutCopy => "复制模型最后一条回复，也可以只选其中的代码块或引用".into(),
        Msg::CmdAboutSave => "把这段对话存成 markdown".into(),
        Msg::CmdAboutView => "在底部读一个文件（不带路径就先挑一个）；不花一个回合，也不进对话".into(),
        Msg::CmdAboutCompact => "压缩历史，给上下文腾地方".into(),
        Msg::CmdAboutRecap => "一句话说清进行到哪、下一步等谁".into(),
        Msg::CmdAboutCancelAll => "停下这个会话与每个团队成员正在跑的回合；成员留在团队里".into(),
        Msg::CmdAboutContext => "这次会话用掉了多少；prompt 看它跑在哪份系统提示词上".into(),
        Msg::CmdAboutAgents => "这个会话底下有过的 agent：主与每个成员，含已停的；选一个切过去看它的对话".into(),
        Msg::CmdAboutTranscript => "把对话按模型看到的样子列出来".into(),
        Msg::CmdAboutClear => "开一个新会话：这段对话放下，换一条干净的".into(),
        Msg::CmdAboutSession => "开一个新会话（等于 /clear）".into(),
        Msg::ForkLeadOnly => "请先返回主会话后再使用 /fork。".into(),
        Msg::CmdAboutBtw => "用当前对话临时提问，不打断主任务".into(),
        Msg::CmdTakesBtw => "<问题>".into(),
        Msg::BtwUsage => "用法：/btw <问题>".into(),
        Msg::BtwLeadOnly => "请回到主会话再使用 /btw。".into(),
        Msg::BtwTitle => "临时问答 · 不写入会话".into(),
        Msg::BtwWaiting => "正在回答，不影响主任务。按 Esc 取消旁问。".into(),
        Msg::BtwUnavailable => "未能获得完整回答。请稍后重试。".into(),
        Msg::BtwTimedOut => "等待回答超时。请稍后重试。".into(),
        Msg::BtwReloading => "会话或模型正在重新加载，这次没有回答。请稍后重试。".into(),
        Msg::BtwPutBack => "问题已放回输入框，关闭面板后可以直接再发。".into(),
        Msg::CmdAboutFork => "复制当前对话并切换到独立会话".into(),
        Msg::SessionForked { source, id } => format!("已分叉到 {id}。原会话：{source}。可在副本执行 /compact，或 /resume {source} 返回。工作目录文件仍共用。").into(),
        Msg::CmdAboutResume => "回到一个存下的会话；不带 id 则挑一个".into(),
        Msg::CmdAboutEffort => "改这个会话的思考强度（与模型无关）".into(),
        Msg::CmdAboutUndo => "撤回最后一句话（或某一回合）及其后的一切，那句话放回输入框".into(),
        Msg::CmdAboutRewind => "回到某一回合之前：对话、工作区或两者；不带参数拉起面板，双击 Esc 也拉它".into(),
        Msg::CmdAboutModel => "这个会话从现在起用哪个模型；不带 id 则挑一个".into(),
        Msg::CmdAboutAutonomy => "现在有没有在自己干(goal / loop)，跑到第几轮、用了多久".into(),
        Msg::CmdAboutRename => "给这个会话改个名字".into(),
        Msg::CmdAboutRetitle => "按会话实际内容重新起名（补上缺失或失败的自动名字）".into(),
        Msg::CmdAboutDiff => "这个会话把工作区改成了什么样；不带文件则列出改过的文件，选一个看它的改动".into(),
        Msg::CmdAboutMode => "改要不要问：plan 只看不动、ask 敏感文件、工作区和临时目录外的修改、有风险的命令先问、edits 只问敏感文件和有风险的命令、auto 除定时任务的变更外都不问；不带参数则说现在是哪个".into(),
        Msg::CmdAboutCd => "换到另一个目录干活（会开一条新会话）；pin / unpin 标记常去的地方".into(),
        Msg::CmdAboutPlan => "只看不动（等于 /mode plan）".into(),
        Msg::CmdAboutBuild => "敏感文件、工作区和临时目录外的修改、有风险的命令先问（等于 /mode ask）".into(),
        Msg::CmdAboutAuto => "本次会话自动批准当前项目的工具操作，定时任务变更默认仍需确认（同 /mode auto）".into(),
        Msg::CmdAboutStatus => "这次会话现在是什么状况：模型、模式、在哪、跑到第几回合".into(),
        Msg::CmdAboutCost => "这次会话用掉多少 token（等于 /context）".into(),
        Msg::CmdAboutUsage => "账号还剩多少额度，哪个窗口用完了、什么时候回来".into(),
        Msg::CmdAboutBrowser => "管理外部隔离浏览器 MCP；/browser help 查看设置说明".into(),
        Msg::CmdTakesBrowser => "[status|doctor|enable|disable|reload|help]".into(),
        Msg::BrowserStatusAbout => "查看已保存的配置".into(),
        Msg::BrowserDoctorAbout => "检查 Node 和后端版本，不启动浏览器".into(),
        Msg::BrowserEnableAbout => "保存隔离浏览器配置".into(),
        Msg::BrowserDisableAbout => "保存关闭配置；已发出的操作可能仍在执行".into(),
        Msg::BrowserReloadAbout => "重载配置，使其在当前会话生效".into(),
        Msg::BrowserHelpAbout => "查看设置与使用说明".into(),
        Msg::BrowserHelp => "/browser [status|doctor|enable|disable|reload|help]\nstatus 读取配置；doctor 检查 Node/后端版本，不验证浏览器启动。首次设置：atomcode browser enable --server <cli.js 绝对路径>。请显式安装 @playwright/mcp@0.0.85 及浏览器。enable/disable 修改配置；reload 走现有重载流程。关闭不能中断或撤销已发出操作。配置后直接描述网页任务即可自动加载浏览器指引；也可显式使用 $browser-use。工具审批不等于站点授权。 来源范围：/browser enable --allow-origin https://example.test（可重复）；--deny-all-origins 拒绝全部；--unrestricted-origins 显式切回原版后端。普通 enable 保留范围。首次限制配置需要终端指定 --origin-backend 和 --backend-root；之后仍需显式 reload。 v2 权限：/browser enable --origin-policy-file /绝对路径/policy.json（执行主机上的文件；参数后全部作为路径，无需引号）。保存校验后的内容，保留已有工具限制。".into(),
        Msg::CmdAboutMcp => "MCP 服务器面板；reload 重连、tools 看工具、trust/untrust 信任、login/logout 登录、withdraw 撤下，/mcp help 看全部".into(),
        Msg::CmdAboutLanguage => "模型用哪种语言回答；不带参数则说现在是哪个，以及可选哪些".into(),
        Msg::CmdAboutReload => "重新读取 skills、MCP 与配置，会话不变".into(),
        Msg::CmdAboutLogout => "把凭据拿出进程；会话留着".into(),
        Msg::CmdAboutLogin => "用现在配置的凭据重新登录".into(),
        Msg::CmdAboutWhoami => "现在是谁登录着".into(),
        Msg::CmdAboutThink => "要不要思考（与 /effort「思考多狠」是两个旋钮）；不带参数则说现在是哪个".into(),
        Msg::CmdAboutLook => "把屏幕切到那个 agent".into(),
        Msg::CmdAboutHelp => "查看命令、自定义命令和快捷键".into(),

        // ── what a command takes, as it is shown after the name (`commands.rs`) ──
        Msg::CmdTakesPath => "[路径]".into(),
        Msg::CmdTakesFilename => "[文件名]".into(),
        Msg::CmdTakesFile => "[文件]".into(),
        Msg::CmdTakesSessionId => "[会话 id]".into(),
        Msg::CmdTakesSessionIdRequired => "<会话 id>".into(),
        Msg::CmdTakesTurn => "[回合]".into(),
        Msg::CmdTakesTurnScope => "[回合 [对话|代码|全部]]".into(),
        Msg::CmdTakesModelId => "[模型 id]".into(),
        Msg::CmdTakesName => "<名字>".into(),
        Msg::CmdTakesDirectory => "<目录 | pin | unpin>".into(),
        Msg::CmdTakesMcp => "[reload|tools <服务器>|trust|untrust|login <服务器>|logout <服务器>|withdraw|help]".into(),
        Msg::CmdTakesLanguage => "[语言]".into(),

        // ── when the host refuses (`commands.rs`) ──
        Msg::HostBusy { reason } => format!("现在不行：{reason}").into(),
        Msg::HostNotFound => "找不到：会话已经换过，或者没有这个会话".into(),
        Msg::HostSessionInUse { id } => format!("会话 {id} 正在别处用着").into(),
        Msg::HostUnavailable => "会话没有响应。请稍后再试，或重新打开它。".into(),
        Msg::HostStale => "对话在这之后又有了新的一轮，屏幕还没跟上；等它画出来再试一次".into(),
        Msg::HostNoTurnToGoBackTo => "没有可以退回的回合".into(),
        Msg::HostSaidSomethingElse { reply } => format!("AtomCode 给出了对不上的回答：{reply}").into(),

        // ── the screen's own commands (`commands.rs`) ──
        Msg::NoClipboard => "这块屏幕没有剪贴板".into(),
        Msg::NoAgent => "这块屏幕没接上 agent".into(),
        Msg::NoHost => "这个界面没有连接到会话".into(),
        Msg::CommandCarriesNoPictures { count } =>
            format!("命令带不了图片，附着的 {count} 张没有送出去；把它们放在一条消息里发").into(),
        Msg::FoldUsage { name, other } =>
            format!("`/{name} {other}`？它只认：不带参数（切换）、`show`、`hide`").into(),
        Msg::DiffAdded => "新增".into(),
        Msg::DiffAddedStaged => "新增 · 已暂存".into(),
        Msg::DiffModified => "改过".into(),
        Msg::DiffModifiedStaged => "改过 · 已暂存".into(),
        Msg::DiffDeleted => "删了".into(),
        Msg::DiffDeletedStaged => "删了 · 已暂存".into(),
        Msg::DiffRenamed => "改名".into(),
        Msg::DiffUntracked => "没跟踪".into(),
        Msg::DiffConflicted => "有冲突".into(),
        Msg::ClipboardHasNothing => "剪贴板里没有能贴的东西；`/paste 路径` 可以贴一个文件 —— 是图就当附件，别的当文字".into(),
        Msg::FileIsEmpty { path } => format!("{path} 是空的").into(),
        Msg::FileUnreadable { path, error } => format!("读不了 {path}:{error}").into(),
        Msg::KeybindingsMenu => "换行快捷键 · ↑/↓ 选择 · Enter/A 添加 · M 手动填写\nDelete 移除 · Ctrl+D 恢复默认 · Esc 返回".into(),
        Msg::FooterFieldsMenu => "状态栏字段 · ↑/↓ 选择 · 空格显示/隐藏 · Alt+↑/↓ 调整顺序\nEnter 保存 · Ctrl+D 恢复默认 · Esc 返回".into(),
        Msg::FooterFieldsOrder { order } => format!("显示顺序：{order}").into(),
        Msg::FooterFieldsNone => "至少勾选一个字段".into(),
        Msg::FooterFieldAbout { id } => match id {
            "mode" => "权限模式徽标（ask 模式不显示）",
            "member" => "正在查看的团队成员",
            "model" => "模型名与思考档位",
            "cwd" => "工作目录（默认布局中显示为「项目 [分支]」）",
            "project" => "项目名",
            "branch" => "git 分支",
            "ctx" => "上下文用量",
            "cache" => "本会话缓存命中率",
            "tokens" => "本会话输入 / 输出 token",
            "turns" => "回合数",
            "tools" => "工具调用次数",
            "elapsed" => "当前回合已用时间",
            "clock" => "当前时间",
            "session" => "会话名称",
            "loop" => "/loop 运行状态",
            "allowance" => "额度接近用完时的提醒",
            "quota" => "各额度窗口用量，如 5 小时 32% · 每周 10%",
            "activity" => "运行中动画",
            "update" => "新版本提示（有空间时显示）",
            "version" => "当前版本号",
            "jobs" => "后台 shell 任务数（显示在最右侧）",
            _ => "",
        }
        .into(),
        Msg::FooterColorsMenu => "状态栏颜色 · ↑/↓ 选择 · Enter 选择颜色\nCtrl+D 全部恢复默认 · Esc 返回".into(),
        Msg::FooterColorPick { field } => format!("{field} 的颜色 · ↑/↓ 选择 · Enter 确定 · Esc 返回").into(),
        Msg::FooterSeparator => "分隔符".into(),
        Msg::FooterColorAuto => "auto（字段自带颜色）".into(),
        Msg::FooterColorCustom => "自定义…（0-255 或 #rrggbb）".into(),
        Msg::FooterColorCustomPrompt => "输入 0-255 或 #rrggbb · Enter 确定 · Esc 返回".into(),
        Msg::FooterColorInvalid { value } => format!("不是有效颜色：{value}（请用 0-255 或 #rrggbb）").into(),
        Msg::KeybindingsCapture => "请按下组合键… Esc 取消，Tab 手动填写。\n支持 F1–F24、Alt+J 等；冲突时提示。\n若按键被 IDE 拦截，请在 IDE 中放行，或手动填写名称。".into(),
        Msg::KeybindingsConfirm { key } => format!("已识别：{key} · Enter 保存 · Esc 取消").into(),
        Msg::KeybindingsManual => "输入按键名称，用逗号分隔（f3, alt+j）\n支持 F1–F24、Alt+J 等；冲突时提示。\nEnter 保存 · Esc 取消 · Ctrl+U 清空".into(),
        Msg::KeybindingsEmpty => "未绑定换行组合键；仍可使用反斜杠 + Enter 换行".into(),
        Msg::KeybindingsError { error } => format!("快捷键未更新：{error}").into(),
        Msg::KeysHelpWithNewline { keys } => zh_cn(Msg::KeysHelp).replace("Shift+Enter / Ctrl+J", keys).into(),
        Msg::KeysHelp => r#"
  键盘快捷键

  ── 前缀 ──
    /                               选一条命令
    @                               引用文件、目录或以前的会话，可以写在句中
    $                               选一个技能
    !                               直接在本机运行一条 shell 命令

  ── 输入 ──
    Enter                           发送消息
    Shift+Enter / Ctrl+J            插入换行
    Ctrl+W / Ctrl+Backspace         删除前一个单词；中文删到标点为止（Mac 用 Option+Backspace）
    Ctrl+D                          删除当前字符；空闲且输入为空时连按两次退出
    Ctrl+B / Ctrl+F                 前移 / 后移一个字符
    Ctrl+Left / Ctrl+Right          前移 / 后移一个单词（也可用 Alt+Left / Alt+Right、Alt+B / Alt+F）
    Ctrl+A / Ctrl+E                 到当前行首 / 行尾
    Ctrl+U / Ctrl+K                 删除到当前行首 / 行尾
    Ctrl+Z                          挂起回到 shell，fg 回来（Windows 不支持）
    Up / Down                       移动游标，到头翻历史；网页终端交还鼠标时滚动对话（HiShell 到头滚动）
    Ctrl+P / Ctrl+N                 上一条 / 下一条输入历史（网页终端和 HiShell 中，方向键滚动时请用这组键翻历史）
    点击输入框                      定位游标
    Ctrl+R                          搜索这个项目里以前打过的东西；继续打字缩小范围，再按往更老翻，Enter 接受，Esc 还回草稿

  ── 回合进行中 ──
    Esc                             停止当轮；排队的话退回输入框
    Ctrl+C                          有输入时只清空；输入为空时停止当轮
    Ctrl+X                          停止当轮；排队的话立刻发出

  ── 空闲时 ──
    Esc Esc                         清空输入；输入已空再连按两下打开回退
    Ctrl+C                          有输入时只清空；输入为空时双击退出

  ── 翻看与显示 ──
    PgUp / PgDn                     按屏翻页（保留一行重叠）
    /read                           终端内阅读对话及完整工具输出；Esc 返回草稿
    滚轮                            逐行滚动对话
    拖动选中                        选中并复制
    Esc                             取消选中
    点击折叠行                      展开或收起思考 / 工具调用那一条
    Ctrl+O / Alt+R                  思考：直接展开 / 隐藏，支持实时内容
    Ctrl+T                          工具输出：全部 / 单个摘要 / 成组摘要，循环（展开那一档连同答完的审批）
    Ctrl+L                          重画屏幕
    Ctrl+G / /mouse                 把鼠标交还终端（改用终端自己的框选；这时滚轮/↑↓ 滚动对话）

  ── 模式与注入 ──
    Shift+Tab                       切下一个执行模式（plan / ask / edits / auto；没有补全菜单时；/config 里 ui.mode_switch_key=tab 可改用 tab 切）
    /showinject [名字]              环境注入（默认不显示；不带名字则全部，all 含同伴报告）

  提示：输入 /help 查看完整斜杠命令列表。
"#.into(),
        Msg::ToolOutputUnknown { what } => format!("没有 `{what}` 这种工具输出形态；可以写 full（全部）/head（前后各 20 行）/each（单个摘要）/group（成组摘要）").into(),
        Msg::InjectionUnknown { what, names } => format!("没有 `{what}` 这种注入；可以写 {names} 或 all").into(),
        Msg::CopyNoSuchBlock { quote, count, asked } => {
            let what = if quote { "段引用" } else { "个代码块" };
            format!("只有 {count} {what}，没有第 {asked} {}", if quote { "段" } else { "个" }).into()
        }
        Msg::CopyNoBlocks { quote: false } => "最后一条回复里没有代码块；/copy msg 复制整条回复".into(),
        Msg::CopyNoBlocks { quote: true } => "最后一条回复里没有引用；/copy msg 复制整条回复".into(),
        Msg::CopyNothingYet => "还没有可复制的回复".into(),
        Msg::CopyUsage => "用法：/copy 复制回复，有代码块或引用时先列出来选 · /copy msg 复制整条回复 · /copy code [N|all] 复制代码块 · /copy quote [N|all] 复制引用".into(),
        Msg::CopiedReply { lines, chars } => format!("已复制整条回复（{lines} 行，{chars} 字符）").into(),
        Msg::CopiedReplyAlways { lines, chars } => format!("已复制整条回复（{lines} 行，{chars} 字符）；以后 /copy 不再列出选择，可在 /config 改回").into(),
        Msg::CopiedBlock { quote, n, lines, chars } => {
            let what = if quote { "段引用" } else { "个代码块" };
            format!("已复制第 {n} {what}（{lines} 行，{chars} 字符）").into()
        }
        Msg::CopiedBlocks { quote, count, lines, chars } => {
            let what = if quote { "段引用" } else { "个代码块" };
            format!("已复制全部 {count} {what}（{lines} 行，{chars} 字符）").into()
        }
        Msg::CopyPickTitle => "选择要复制的内容".into(),
        Msg::CopyPickReply => "整条回复".into(),
        Msg::CopyPickReplySize { lines, chars } => format!("{chars} 字符 · {lines} 行").into(),
        Msg::CopyPickCode { lang: "", lines } => format!("代码 · {lines} 行").into(),
        Msg::CopyPickCode { lang, lines } => format!("{lang} · {lines} 行").into(),
        Msg::CopyPickQuote { lines } => format!("引用 · {lines} 行").into(),
        Msg::CopyPickAlways => "以后直接复制整条回复".into(),
        Msg::CopyPickAlwaysAbout => "不再显示这张列表，可在 /config 改回".into(),
        Msg::CopyPickLegend => "↑↓ 选 · enter 复制 · 打字筛选 · esc 关闭".into(),
        Msg::SaveNothingYet => "这段对话还没有内容可存".into(),
        Msg::SavedTo { path } => format!("存到 {path}").into(),
        Msg::SaveWouldOverwrite { path } => format!("{path} 已经在那儿了，而且不是 .md —— 换个名字，或者自己先删掉").into(),
        Msg::SaveFailed { error } => format!("存不下：{error}").into(),
        // Footer 只保留用量与恢复时间，窗口说明留在 /usage，避免挤占模型和目录。
        Msg::AllowanceNear { label: _, percent } =>
            format!("额度已用 {percent}%").into(),
        Msg::AllowanceNearWithReset {
            label: _,
            percent,
            resets_at,
        } => format!("额度已用 {percent}% · {resets_at} 重置").into(),
        Msg::AllowanceNearWithCountdown {
            label: _,
            percent,
            duration,
        } => format!("额度已用 {percent}% · {duration}后重置").into(),
        Msg::AllowanceExhaustedOpenRouter { label } => {
            format!("{label} 额度已用尽 —— 输入 /openrouter 一键接入 OpenRouter 免费模型").into()
        }
        Msg::ViewNotText { path } => format!("{path} 不是文本文件").into(),
        Msg::ViewTooBig { mb } => format!("只读了开头 {mb} MB").into(),
        Msg::ViewOnlyFirstLines { lines } => format!("只显示前 {lines} 行").into(),
        Msg::ViewLongLinesCut { lines } => format!("{lines} 行过长已截断").into(),

        // ── the conversation's own commands (`commands.rs`) ──
        Msg::LookWhichSession => "要切到哪个会话？".into(),
        Msg::CancelledTurn => "已停下当前回合".into(),
        Msg::CancelledTurnAndMembers { members } => format!("已停下当前回合，以及 {members} 个成员的").into(),
        Msg::NoCompaction => "这个 agent 没有压缩策略".into(),
        Msg::ContextCounts { turn, messages, facts } => format!("{turn} 轮 · {messages} 条模型可见消息 · {facts} 条事实").into(),
        Msg::NothingSaidYet => "还没有对话".into(),
        Msg::NoRoster => "这块屏幕没有 agent 名册：启动器没有提供 `tui-team-roster`".into(),
        Msg::AgentsLead => "main · 这个会话本身".into(),
        Msg::AgentsStopped { name } => format!("{name} · 已停，日志还在").into(),
        Msg::AgentsTaskChild { label } => format!("task · {label}").into(),
        Msg::AgentsNoneYet => "这个会话底下还没有别的 agent".into(),
        Msg::AgentsPickerHint => "看谁 · enter 切过去".into(),
        Msg::SessionNeedsNewerVersion { id } => format!("需要更新版本才能打开 · {id}").into(),
        Msg::SessionTurnsWhenWhere { turns, when, dir } => format!("{turns} 轮 · {when} · {dir}").into(),
        Msg::SessionTurnsWhen { turns, when } => format!("{turns} 轮 · {when}").into(),
        Msg::ResumeNoOthers => "当前项目没有列出其他会话。".into(),
        Msg::ResumeAllProjects => "所有项目".into(),
        Msg::ResumeThisProject => "当前项目".into(),
        Msg::ResumeLoadingAll => "正在加载所有项目…".into(),
        Msg::ResumeNoneAll => "所有项目中都没有列出其他会话。".into(),
        Msg::ResumeHistoryElsewhere => "当前项目没有其他会话，其他项目有历史会话。".into(),
        Msg::ResumeScanIssue => "部分会话无法列出。".into(),
        Msg::ResumePickerHint => "回到哪个会话 · enter 打开 · ctrl+d 删掉（按两次）".into(),

        // ── background sessions ──
        Msg::CmdAboutBg => "后台会话：不带参数把这个会话放到后台接着跑，带任务就新开一个去做；也能看、换、丢".into(),
        Msg::CmdTakesBg => "[<任务> | list | <N> | drop <N>]".into(),
        Msg::CmdAboutReview => "在独立会话中进行代码审查，默认后台运行，当前对话可继续".into(),
        Msg::CmdTakesReview => "[deep | deep+verify] [staged | <base>] [关注点]".into(),
        Msg::ReviewWhatUncommitted => "审查未提交的改动".into(),
        Msg::ReviewWhatStaged => "审查已暂存的改动".into(),
        Msg::ReviewWhatRange { base } => format!("审查 {base} 之后的提交").into(),
        // 不在这里许诺"结果回来我会逐条核实":投递只交内容,要不要接着核实由那段对话自己
        // 看上下文定(见 `Msg::BackgroundResult`)。
        Msg::ReviewStarted { what, files } => match files {
            Some(files) => format!("已经在后台启动{what}；这次有 {files} 个文件在变。").into(),
            None => format!("已经在后台启动{what}。").into(),
        },
        Msg::BgUsage => "用法：/bg · /bg <任务> · /bg list · /bg <N> · /bg drop <N>（/bg 即 /background）".into(),
        Msg::BgNoSuchSlot { slot, count } => format!("没有第 {slot} 号后台会话（一共 {count} 个）").into(),
        Msg::BgMoved { slot } => format!("刚才的会话在后台 [#{slot}] 接着跑，这里是新的会话").into(),
        Msg::BgStarted { slot } => format!("后台 [#{slot}] 开始做了").into(),
        Msg::BgStartedWhat { slot, what } => format!("后台 [#{slot}] 开始做了：{what}").into(),
        Msg::BgDropped { slot } => format!("已丢掉后台 [#{slot}]").into(),
        Msg::BgTold { title } => format!("已发给「{title}」").into(),
        Msg::BgNoPanel => "这块屏幕没挂后台面板".into(),
        Msg::BgPanelMoved => "你的对话已移到后台 — enter 打开 · esc 回到它 · ctrl+c 两次退出".into(),
        Msg::BgPanelLooking => "后台会话 — enter 打开 · esc 回到这里 · ctrl+c 两次退出".into(),
        Msg::BgGroupNeedsInput => "需要你".into(),
        Msg::BgGroupWorking => "进行中".into(),
        Msg::BgGroupCompleted => "已完成".into(),
        Msg::BgPanelEmpty => "后台还没有会话".into(),
        Msg::BgPlaceholder => "描述一个任务，新开一个会话".into(),
        Msg::BgReplyTo { title } => format!("回复「{title}」").into(),
        Msg::BgLegend => "enter 打开 · space 回复 · ctrl+d 删除（按两次） · ? 快捷键".into(),
        Msg::BgDropArmed => "再按一次 ctrl+d 删掉它（跑着的会先取消）".into(),
        Msg::BgKeys => "↑↓ 选 · enter 打开 · esc 回去 · ← 收起面板 · space 就地回复选中的 · ctrl+d 按两次删除（跑着的先取消） · 在框里写任务再回车，新开一个后台会话".into(),
        Msg::BgNothingSaid => "（还没说什么）".into(),
        Msg::BgRefusedWhileSharing => "这段对话正在共享，先停掉共享再换会话".into(),
        Msg::BgRefusedWhileAsking => "它在等你回答，先答了再换".into(),
        Msg::BgRefusedWhileReconfiguring => "正在换模型，稍等再换".into(),
        Msg::BgQuitQuestion { count } => format!("{count} 个后台会话还在跑，退出会停掉它们（会话已保存，之后可以 /resume）").into(),
        Msg::BgReplyWaiting => "这个会话在等你回答，按 Enter 打开".into(),
        Msg::BgQuitConfirm => "退出，停掉它们".into(),
        Msg::BgQuitStay => "留下".into(),
        Msg::BgWaitingTip { slot, title } => format!("后台 [{slot}] {title} 在等你回答 · /bg {slot} 打开").into(),
        Msg::BgAnswerStale => "那个后台会话已经不在等这个问题了".into(),
        Msg::BgAnswerGone => "那个后台会话已经不在后台了，答复没有送出".into(),
        Msg::BgAnswerUndelivered => "那个后台会话已经停了，答复没有送出".into(),
        Msg::BgAsker { slot, title } => format!("后台 [{slot}] {title} 在问").into(),
        Msg::BgQuestionUnanswerable => "后台那个问询这个屏幕画不出来，已按拒绝答复".into(),
        Msg::BgFailedTip { slot, title } => format!("后台 [{slot}] {title} 没干完就停了 · /bg {slot} 看它停在哪").into(),
        Msg::BgSlotsFull { most } => format!("后台已经放了 {most} 个会话，先丢掉一个(/bg drop <N>)").into(),

        // ── 后台任务(`/work`:agent 起的命令行) ──
        Msg::CmdAboutWork => "后台任务：agent 起的命令行 —— 能看有哪些、看某一个、也能丢掉".into(),
        Msg::CmdTakesWork => "[see <bg-N> | drop <bg-N>]".into(),
        Msg::WorkUsage => "用法：/work · /work see <bg-N> · /work drop <bg-N>".into(),
        Msg::WorkEmpty => "没有可查看的后台命令".into(),
        Msg::WorkRunningStatus { count } => format!("后台任务 {count} 个运行中 · /work 查看").into(),
        Msg::WorkStateRunning => "在跑".into(),
        Msg::WorkStateExited { code } => format!("已退出({code})").into(),
        Msg::WorkStateKilled => "已停掉".into(),
        Msg::WorkStateUnknown => "状态是这一版还不认识的".into(),
        Msg::WorkLeftRunning => "（外壳已退出，它起的进程还在跑）".into(),
        Msg::WorkDetail { job_id, command, state, started } => format!("{job_id} · {state} · {started} 起\n{command}").into(),
        Msg::WorkDetailUntimed { job_id, command, state } => format!("{job_id} · {state}\n{command}").into(),
        Msg::WorkDropped { job_id } => format!("{job_id} 已丢弃 —— 已通知它那棵进程树停止").into(),
        Msg::WorkDroppedAlreadyFinished { job_id } => format!("{job_id} 已丢弃 —— 没有信号能送到它那儿").into(),
        Msg::WorkNoSuchJob { job_id } => format!("没有后台任务「{job_id}」").into(),
        Msg::WorkKept { job_id } => {
            format!("「{job_id}」被留下了 —— 没法安全地发信号，它还在 /work 的列表里，那棵进程树可能还在跑").into()
        }

        // 只交内容,不交指令:那句"逐条核实一遍…"是替那段对话里的人做的决定,而且是以
        // 人的口吻说出来的。要不要接着核实,由那段对话自己看上下文决定。
        Msg::BackgroundIncomplete { reason, partial } => format!("后台任务未完成（{reason}）。以下仅为中断前的部分输出，不是成功结论：\n\n{partial}").into(),
        Msg::BackgroundNoConclusion => "后台任务已结束，但没有返回结论。".into(),
        Msg::BackgroundResult { title, answer } =>
            format!("后台「{title}」的结果回来了：\n\n{answer}").into(),

        // ── reasoning effort, undo and rewind (`commands.rs`) ──
        Msg::EffortAbout => "这个会话的思考强度".into(),
        Msg::EffortDefaultAbout => "交给端点决定（也可以写 auto）".into(),
        Msg::EffortPickerTitle { level } => format!("思考强度 · 现在 {level} · enter 改").into(),
        Msg::EffortPickerTitleDefault => "思考强度 · 现在交给端点 · enter 改".into(),
        Msg::EffortUnknown { wanted, levels } => format!("未知强度 `{wanted}`；可选：{levels}, default").into(),
        Msg::EffortSet { wanted } => format!("思考强度 → {wanted}").into(),
        Msg::EffortCurrent { now, levels } => {
            format!("思考强度 · 当前 {now} · 可选：{levels}").into()
        }
        Msg::EffortPickAfterModel { model } => {
            format!("已切到 {model}  选一个思考强度；esc 保持默认").into()
        }
        Msg::UndoLeadOnly => "撤销只对主会话：先切回「主」".into(),
        Msg::NotATurnNumber { what } => format!("`{what}` 不是回合号").into(),
        Msg::RewindScopeUnknown { what } => format!("`{what}` 不是范围；可选：对话、代码、全部").into(),
        Msg::RewindOtherEditsTyped { files, again } => format!("这些文件里可能有你手动改的内容，回退会一起撤掉：\n{files}\n还没有动任何文件。确定要回退就输入：{again}").into(),
        Msg::RewindTypedConfirm { typed } => format!("/rewind {typed} 确认").into(),
        Msg::RewindNothingToConfirm { typed } => format!("没有可确认的清单，未做任何改动。请先输入不带「确认」的 /rewind {typed}：会撤掉手动改动时先列出来，没有就直接回退").into(),
        Msg::RewindTypedAstray { what } => format!("看不懂 `{what}`，没有回退。写法：/rewind 编号 对话|代码|全部，确认时把「确认」写在最后").into(),
        Msg::RewindRestored { files } => format!("已还原 {files} 个文件").into(),

        // ── model, mode and working directory (`commands.rs`) ──
        Msg::ModelOnlyCurrent { current } => format!("当前模型：{current}；没有别的可选").into(),
        Msg::ModelNoneConfigured => "没有配置可选的模型".into(),
        Msg::ModelPickerHint => "换成哪个模型 · enter 换过去".into(),
        Msg::ModelSet { wanted } => format!("模型 → {wanted}").into(),
        Msg::ModeWhatEachDoes => "plan 只看不动 · ask 工作区和临时目录里的普通文件直接改，敏感文件、其它位置的修改和有风险的命令先问 · edits 普通文件都直接改，敏感文件和有风险的命令先问 · auto 都不问，敏感文件也一样；只有定时任务的变更默认仍要确认\n模式与模型绑定：/config，搜索 modes。".into(),
        Msg::ModeUnknown { what } => format!("`{what}` 不是一档；可选：plan、ask、edits、auto").into(),
        Msg::AutoEnabled => "已开启 Auto 模式。本次会话中，当前项目的常规工具操作将自动批准，退出 Auto 后恢复原审批规则。".into(),
        Msg::ModeSet { mode } => format!("现在是 {mode}").into(),
        Msg::CdUpOneLevel => "上一层".into(),
        Msg::CdStepInto => "进去看看".into(),
        Msg::CdStayHere => "就在这儿干活".into(),
        Msg::CdPickerHint { here } => format!("换到哪个目录 · 现在在 {here}").into(),
        Msg::CdMovedNewSession { directory, session } => format!("现在在 {directory} 里干活 · 新会话 {session}").into(),
        Msg::CdMoved { directory } => format!("现在在 {directory} 里干活").into(),

        // ── what changed, the language, and what is left on the account (`commands.rs`) ──
        Msg::DiffNoChangeIn { what } => format!("{what} 没有改动").into(),
        Msg::DiffNothingChanged => "这个会话还没有改过工作区里的文件".into(),
        Msg::DiffBinary => "二进制".into(),
        Msg::NoLanguageSetting => "这里不能更改语言".into(),
        Msg::LanguageNow { value, accepts } => format!("语言：{value} · 可选 {accepts} · `/language <值>` 改它").into(),
        Msg::LanguageSet { wanted, applies } => format!("语言：{wanted}（{applies}生效）").into(),
        Msg::UsageNotCounted => "这里查不到用量额度".into(),
        Msg::UsageCallLimit { n } => format!(" · 上限 {n} 次").into(),

        // ── running on its own, where the session stands, and who is signed in (`commands.rs`) ──
        Msg::AutonomyIdle => "现在没有在自己干".into(),
        Msg::AutonomyGoal { what } => format!("目标：{what}").into(),
        Msg::AutonomyLoop { what } => format!("循环：{what}").into(),
        Msg::AutonomyRoundOf { round, of } => format!("第 {round}/{of} 轮").into(),
        Msg::AutonomyRound { round } => format!("第 {round} 轮").into(),
        Msg::AutonomyLine { what, rounds, took } => format!("{what} · {rounds} · 已跑 {took}").into(),
        Msg::AutonomyHeld { line, why } => format!("{line} · 停着：{why}").into(),
        Msg::StatusNoModel => "没有挂模型".into(),
        Msg::StatusEffortDefault => "端点默认".into(),
        Msg::StatusSessionLine { session } => format!("会话 {session}").into(),
        Msg::StatusModelLine { model, effort } => format!("模型 {model} · 思考强度 {effort}").into(),
        Msg::StatusWhereLine { where_ } => format!("在 {where_}").into(),
        Msg::StatusAutonomyLine { what, round, took } => format!("在自己干：{what} · 第 {round} 轮 · 已跑 {took}").into(),
        Msg::VisionFailedBecause { reason } => format!("图片没认出来：{reason}").into(),
        Msg::ReasoningNotKept { error } => format!("本次会话已生效，但未能保存设置，重启后会恢复旧值：{error}").into(),
        Msg::ModelNotKept { error } => format!("但没存下来，重启后还是旧的那个：{error}").into(),
        Msg::RefusedStaleQuestion => "那个问题已经不等回答了".into(),
        Msg::RefusedNotRunning => "没有正在跑的回合可停".into(),
        Msg::RefusedUnavailable => "当前会话无法接收消息。解决上面的问题后重新发送即可；也可以用 /session 新建会话".into(),
        Msg::RefusedUnsupported => "这里不能使用这个命令".into(),
        Msg::CostNothingYet => "这段对话还没花过 token".into(),
        Msg::CostTokens { prompt, completion, cached, rate, total } => format!(
            "  发出 {prompt} · 收回 {completion} · 共 {total}\n  其中命中缓存 {cached}（{rate}%）"
        )
        .into(),
        Msg::CostUnattributed { tokens } => {
            format!("归不到哪个模型名下的：{tokens}").into()
        }
        Msg::ShellTimedOut { secs } => format!("（跑了 {secs} 秒还没完，已停止）").into(),
        Msg::ShellFailed { code } => format!("（退出码 {code}）").into(),
        Msg::ShellContextHeading => "已执行的本地命令".into(),
        Msg::ShellWorkingDir { dir } => format!("工作目录：{dir}").into(),
        Msg::ShellSaidNothing => "（命令已完成，没有输出）".into(),
        Msg::CompactionInterrupted => "压缩被打断了 —— 上下文还是原来那么长".into(),
        Msg::RuntimeStopped => crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::WebCodingRuntimeStopped),
        Msg::GoalMet { condition } => format!("目标达成：{condition}").into(),
        Msg::GoalGaveUp { condition } => {
            format!("目标停了，但没能判定它是否达成：{condition}").into()
        }
        Msg::WhoAmIUnnamed => "已登录，但没有取到账号名".into(),
        Msg::WhoAmIStoredAt { path } => format!("凭据存在 {path}").into(),
        Msg::WhoAmINobody => "没有人登录；这份配置用的是自带的凭据".into(),
        Msg::ThinkingNow { value } => format!("思考：{value}；改用 /think on 或 /think off").into(),
        Msg::NoThinkingSwitch => "这里不能切换思考模式".into(),
        Msg::NotOnOrOff { what } => format!("`{what}` 不是 on 或 off").into(),
        Msg::ThinkingSet { value } => format!("思考：{value}").into(),
        Msg::RenameNeedsName => "要一个名字：/rename <名字>".into(),
        Msg::RenamedTo { title } => format!("这个会话现在叫「{title}」").into(),
        Msg::Retitled { title } => format!("已按会话实际内容改名为「{title}」").into(),
        Msg::RetitleFailed => "没有可用的消息或标题生成失败，已保留原标题。可重试 /retitle 或用 /rename <名字> 手动命名。".into(),
        Msg::RetitleStale => "会话、内容或标题已变化，本次生成的标题未应用。".into(),
        Msg::RetitleTakesNoArgs => "/retitle 不带名字：它按会话内容自动起名——要自己输入名字用 /rename <名字>".into(),

        // ── MCP servers, reloading and signing in (`commands.rs`) ──
        Msg::McpNoneConfigured => "没有配置 MCP 服务器".into(),
        Msg::McpUntrusted => "尚未信任，未启动".into(),
        Msg::McpNeedsAuthentication => "需要认证".into(),
        Msg::McpFailed { message } => format!("失败：{message}").into(),
        Msg::McpDisabled => "配置里已停用".into(),
        Msg::McpUnknownState => "未知".into(),
        Msg::McpWithdrawn => "已撤下全部 MCP 工具".into(),
        Msg::McpNeedsServerName => "用法：/mcp tools <服务器名>\n示例：/mcp tools filesystem".into(),
        Msg::McpServerHasNoTools { server, state } => {
            format!("{server} 没有挂上任何工具（状态：{state}）").into()
        }
        Msg::McpUnknownSubcommand { what } => format!("`/mcp {what}` 不认识；/mcp help 看全部用法").into(),
        Msg::McpHelp => "/mcp 用法：\n  \
             /mcp                     打开 MCP 服务器面板（状态、启用/停用、登录）\n  \
             /mcp reload              重新读取 MCP 配置并重连\n  \
             /mcp tools <服务器名>     列出某个服务器挂上来的工具\n  \
             /mcp trust               信任本项目的 MCP 服务器\n  \
             /mcp untrust             取消信任本项目的 MCP 服务器\n  \
             /mcp login <服务器名>     打开该服务器的页面，在浏览器里完成 OAuth 登录\n  \
             /mcp logout <服务器名>    注销 OAuth 登录\n  \
             /mcp withdraw            立刻撤下全部 MCP 工具\n  \
             /mcp help                显示本帮助".into(),
        Msg::McpServersHeader => "MCP 服务器：".into(),
        Msg::McpBlockedTrustHint { count } => format!(
            "有 {count} 个项目 MCP 服务器尚未信任，未启动。运行 /mcp trust 信任并启动。"
        )
        .into(),
        Msg::McpToolsHeader { server } => format!("{server} 的工具：").into(),
        Msg::McpUnknownServer { name, available } => {
            format!("未找到名为「{name}」的 MCP 服务器 —— 可用：{available}").into()
        }
        Msg::McpProjectTrusted => "已信任本项目 — 正在重连 MCP。".into(),
        Msg::McpProjectUntrusted => "已撤销本项目信任，本项目的 MCP 工具已撤下。".into(),
        Msg::McpProjectNotTrusted => "本项目未被信任，没有要撤销的。".into(),
        Msg::McpLoginUsage => "用法：/mcp login <服务器名>\n示例：/mcp login github".into(),
        Msg::McpLogoutUsage => "用法：/mcp logout <服务器名>\n示例：/mcp logout github".into(),
        Msg::McpLoggedOut { server } => format!(
            "已注销 MCP 服务器「{server}」：保存的 OAuth Token 已移除（如有），正在重载 MCP。"
        )
        .into(),
        Msg::Reloaded => "重新加载完成；已加载的指令来源可在 /status 查看。轻量 skill 重载不刷新指令正文".into(),
        Msg::SignedOutHint => "已退出 AtomGit。/model 切换模型 · /login 重新登录 · /provider 配置模型服务".into(),
        Msg::SignedOut => "已退出登录。".into(),
        Msg::SignedIn => "已登录".into(),

        // ── MCP 面板 (`mcp.rs`、`modules/mcp.rs`) ──
        Msg::McpPanelTitle => "管理 MCP 服务器".into(),
        Msg::McpPanelServers { n } => format!("{n} 个服务器").into(),
        Msg::McpPanelEmpty => "没有配置任何 MCP 服务器".into(),
        Msg::McpPanelNoMatch => "没有配置中的服务器匹配".into(),
        Msg::McpPanelUnavailable => "这个构建没挂 MCP 面板".into(),
        Msg::McpDetailPending => "正在取详情…".into(),
        // 服务器从哪儿来:产品表的 `/help` 来源列说的是同样两个地方,所以这两句读
        // 它的措辞,不在这儿再写一遍(`tests/tables.rs`)。
        Msg::McpGroupGlobal => {
            crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::HelpSourceGlobal)
        }
        Msg::McpGroupProject => {
            crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::HelpSourceProject)
        }
        Msg::McpGroupDriver => "外部传入".into(),
        Msg::McpLabelState => "状态".into(),
        Msg::McpLabelAuth => "认证".into(),
        Msg::McpLabelEndpoint => "地址".into(),
        Msg::McpLabelSource => "来源".into(),
        Msg::McpLabelTools { n } => format!("工具 {n} 个").into(),
        Msg::McpAuthNone => "不需要".into(),
        Msg::McpAuthAuthenticated => "已认证".into(),
        Msg::McpAuthNotAuthenticated => "未认证".into(),
        Msg::McpActionTrust => "信任这个项目".into(),
        Msg::McpActionUntrust => "取消信任".into(),
        Msg::McpActionLogin => "认证".into(),
        Msg::McpActionLogout => "登出".into(),
        Msg::McpActionReconnect => "重连".into(),
        Msg::McpActionEnable => "启用".into(),
        Msg::McpPauseAll => "暂停全部".into(),
        Msg::McpResumeAll => "恢复".into(),
        Msg::McpSessionPaused => "本会话 MCP 已暂停".into(),
        Msg::McpSessionEnabled => "本会话 MCP 已开启".into(),
        Msg::McpActionDisable => "停用".into(),
        Msg::McpRefreshTimeout => "MCP 状态刷新超时，按 Ctrl+R 重试".into(),
        Msg::McpLegendList => "↑/↓ 移动 · Enter 详情 · Esc 关闭 · Ctrl+R 刷新".into(),
        Msg::McpLegendDetail => "↑/↓ 移动 · Enter 执行 · Esc 返回 · Ctrl+R 刷新".into(),
        Msg::McpLegendBusy => "Esc 取消".into(),
        Msg::McpLegendBusyHide => "Esc 收起".into(),
        Msg::McpLegendCancelling => "正在取消… · Esc 收起".into(),
        Msg::McpSignInCancelled => "认证已取消".into(),

        // ── the toolbox and the plugins (`commands.rs`) ──
        Msg::CmdTakesToolbox => "[off <名字或 mcp__server__*> | on <同上>]".into(),
        Msg::CmdAboutToolbox => "工具箱：不带参数拉出面板（看有哪些、开关它）；带参数直接关掉或放回".into(),
        Msg::NoToolCatalog => "这个屏幕没有接工具目录：启动器没有提供 `tui-tools`".into(),
        Msg::ToolboxUnknownVerb { what } => format!("不认识 `{what}`，只有 `off` 和 `on`").into(),
        Msg::ToolboxNeedsPattern { verb } => format!("`{verb}` 要一个名字或模式，例如 `mcp__github__*`").into(),
        Msg::ToolboxNothingMoved { pattern } => format!("没有工具因此改变 —— `{pattern}` 要么没匹配上，要么是配置排除掉的").into(),
        Msg::ToolboxPutBack { names } => format!("放回来了：{names}").into(),
        Msg::ToolboxTurnedOff { names } => format!("关掉了：{names}").into(),
        Msg::ToolboxNameJoiner => "、".into(),
        Msg::CmdTakesPlugin => "[list | install <名字> | uninstall <名字> | update <名字> | trust <名字> | untrust <名字> | marketplace …]".into(),
        Msg::CmdAboutPlugin => "插件：不带参数拉出面板（装、卸、加市场）；带参数直接做".into(),
        Msg::PluginNoSuch { typed } => format!("没有叫 {typed} 的插件").into(),
        Msg::PluginAmbiguous { name, lines } => format!("有好几个叫 {name} 的，说清是哪个：\n{lines}").into(),
        Msg::NoPluginPort => "这个屏幕没有接插件：启动器没有提供 `tui-plugins`".into(),
        Msg::NoMcpPort => "这个屏幕没有接 MCP：启动器没有提供 `tui-mcp`".into(),
        Msg::CmdTakesSetup => "[check|install <id>|cancel|automations|--force]".into(),
        Msg::CmdAboutSetup => "检查项目能力，并查看可选工具的安装计划".into(),
        Msg::NoSetupPort => "这个屏幕没有接种子安装：启动器没有提供 `tui-setup`，所以它装不了种子".into(),
        Msg::SetupJobDidNotStart { error } => format!("装种子的活没能派出去：{error}").into(),
        Msg::SetupFailed { error } => format!("装种子失败：{error}").into(),
        Msg::SetupInstalling => "正在装种子文件…".into(),
        Msg::SetupCapabilities => "项目能力检查".into(),
        Msg::SetupAutomations => "让模型推荐自动化".into(),
        Msg::SetupConfirm => "确认执行".into(),
        Msg::SetupWorking => "正在执行已确认的安装计划… 可用 /setup cancel 停止。".into(),
        Msg::SetupUsage => "使用 /setup [check|--force|cancel|automations]，或 /setup install <ast-grep|context7>".into(),
        Msg::SetupRunningSkill => "种子已就位，正在让模型分析这个项目…".into(),
        Msg::PluginNothingInstalled => "还什么都没装".into(),
        Msg::PluginInstalledList { lines } => format!("装着这些：\n{lines}").into(),
        Msg::PluginInstallWhich => "要装哪个？`/plugin install <名字>`".into(),
        Msg::PluginAlreadyInstalled { id } => format!("{id} 已经装着了。要重装先 `/plugin uninstall {id}`").into(),
        Msg::PluginInstalling { plugin, market } => format!("正在装 {plugin}@{market} …").into(),
        Msg::PluginUninstallWhich => "要卸哪个？`/plugin uninstall <名字>`".into(),
        Msg::PluginNotInstalled { typed } => format!("没装着叫 {typed} 的插件").into(),
        Msg::PluginUninstalling { id } => format!("正在卸 {id} …").into(),
        Msg::PluginUpdateWhich => "要更新哪个？`/plugin update <名字>`".into(),
        Msg::PluginUpdating { id } => format!("正在更新 {id} …").into(),
        Msg::MarketNoneYet => "一个市场都还没有".into(),
        Msg::MarketRow { name, source, plugins, installed } => format!("  {name}  {source}  {plugins} 个插件，装了 {installed}").into(),
        Msg::MarketList { lines } => format!("在册的市场：\n{lines}").into(),
        Msg::MarketAddWhich => "要加哪个？`/plugin marketplace add <地址>`".into(),
        Msg::MarketFetching { what } => format!("正在取 {what} …").into(),
        Msg::MarketRemoveWhich => "要删哪个？`/plugin marketplace remove <名字>`".into(),
        Msg::MarketRemoving { what } => format!("正在删市场 {what} …").into(),
        Msg::MarketUpdateWhich => "要更新哪个？`/plugin marketplace update <名字>`".into(),
        Msg::MarketUpdating { what } => format!("正在更新市场 {what} …").into(),
        Msg::MarketUnknownAction { what } => format!("`/plugin marketplace` 没有 {what} 这个动作；有 list、add、remove、update").into(),
        Msg::PluginUnknownAction { what } => format!("`/plugin` 没有 {what} 这个动作；有 list、install、uninstall、update、trust、untrust、marketplace、reload，或者不带参数拉出面板").into(),
        Msg::ReloadFailedAfter { said, why } => format!("{said}\n但会话没能重新加载，新东西要等下次启动才生效：{why}").into(),
        Msg::MarkdownUser => "## 我".into(),
        Msg::MarkdownAssistant => "## 模型".into(),

        // ── the settings panel and what it shows about usage (`modules/settings.rs`) ──
        Msg::SettingsNoMatch => "  没有匹配的设置".into(),
        Msg::FestiveNewYear => "元旦快乐 · 2027".into(),
        Msg::FestiveSpring => "新春快乐 · 羊年大吉".into(),
        Msg::FestiveLantern => "福".into(),
        Msg::SettingsAbove { above } => format!("上面还有 {above} 行").into(),
        Msg::SettingsBelow { below, arrow } => format!("下面还有 {below} 行 {arrow}").into(),
        Msg::SettingsTitle => "设置".into(),
        Msg::AskingHost => "正在读取…".into(),
        Msg::UsageThisSession => "本会话".into(),
        Msg::UsageContextBar { percent, used, window } => format!("上下文已用 {percent}% · {used} / {window}").into(),
        Msg::UsageModelNote { model } => format!("模型 {model}").into(),
        Msg::UsageAllowanceHead => "额度".into(),
        Msg::UsageCallsUsedOfLimit { used, limit } => format!(" · {used} / {limit} 次").into(),
        Msg::UsageSpentPercent { percent, counted } => format!("用掉 {percent}%{counted}").into(),
        Msg::UsageWindowNotReported => "这个窗口没报用量".into(),
        Msg::UsageSpent => "用完了".into(),
        Msg::UsageResetsAtNote { at } => format!("{at} 重置").into(),
        Msg::UsagePlanHead { plan, state } => format!("{plan} · {state}").into(),
        Msg::UsagePlanTermPercent { percent } => format!("{percent}%").into(),

        // ── what this build is running as (`modules/settings.rs`) ──
        Msg::StatusRowVersion => "版本".into(),
        Msg::StatusRowSession => "会话".into(),
        Msg::StatusRowSessionId => "会话 id".into(),
        Msg::StatusRowDirectory => "目录".into(),
        Msg::StatusRowSignedIn => "登录".into(),
        Msg::StatusRowPlan => "订阅".into(),
        Msg::StatusRowUsage => "用量".into(),
        Msg::StatusNoAccount => "没有账号（用配置里的凭据）".into(),
        Msg::StatusWhoDetail { who, detail } => format!("{who} · {detail}").into(),
        Msg::StatusModelEffort { model, effort } => format!("{model} · 思考强度 {effort}").into(),
        Msg::StatusPlanExpires { at } => format!(" · 到期 {at}").into(),
        Msg::StatusPlanDaysLeft { remaining, total } => format!("（剩 {remaining}/{total} 天）").into(),
        Msg::StatusWindowSpent { percent } => format!("当前窗口用掉 {percent}%").into(),
        Msg::StatusWindowNotReported => "当前窗口没报用量".into(),
        Msg::StatusWindowResetsIn { duration } => format!(" · {duration}后重置").into(),
        Msg::McpTallyFailed { n } => format!("{n} 个连不上").into(),
        Msg::McpTallyUntrusted { n } => format!("{n} 个等信任").into(),
        Msg::McpTallyNeedsAuthentication { n } => format!("{n} 个待认证").into(),
        Msg::McpTallyConnecting { n } => format!("{n} 个连接中").into(),
        Msg::McpTallyConnected { n } => format!("{n} 个已连接").into(),
        Msg::McpTallyOff { n } => format!("{n} 个没连").into(),
        Msg::McpTallyDisabled { n } => format!("{n} 个已停用").into(),
        Msg::StatsNotKept => "这里没有用量统计".into(),
        Msg::StatsUnknown { why } => format!("统计没取到：{why}").into(),

        // ── the account's figures (`modules/settings.rs`) ──
        Msg::StatsNoDaily => "没有按天的记录".into(),
        Msg::StatsDailyHead => "每天用掉多少".into(),
        Msg::StatsNoModels => "没有按模型的记录".into(),
        Msg::StatsRange { from, to } => format!("{from} 到 {to}").into(),
        Msg::StatsDays { n } => format!("{n} 天").into(),
        Msg::StatsNoneInPeriod => "这段时间没有用量".into(),
        Msg::StatsColTokens => "tokens".into(),
        Msg::StatsColRequests => "请求".into(),
        Msg::StatsColShare => "占比".into(),
        Msg::SettingUnset => "（未设置）".into(),
        Msg::SettingHintToggle => "回车 切换".into(),
        Msg::SettingHintEdit => "回车 编辑".into(),
        Msg::SettingsNotFound => " 未创建（可选）".into(),
        Msg::SourceSameFileAs { label } => format!("与「{label}」是同一个文件").into(),
        Msg::LegendSave => "保存".into(),
        Msg::LegendCancel => "取消".into(),
        Msg::LegendChangePage => "换页".into(),
        Msg::LegendPagesHere => "这页的分页".into(),
        Msg::LegendPageKeys => "翻页键".into(),
        Msg::LegendScroll => "滚动".into(),
        Msg::LegendClose => "关闭".into(),
        Msg::LegendPressAgainToReset => "再按一次恢复默认".into(),
        Msg::LegendAnyOtherKey => "其它键".into(),
        Msg::LegendSelect => "选择".into(),
        Msg::LegendEdit => "修改".into(),
        Msg::LegendRestoreDefault => "恢复默认".into(),
        Msg::LegendClearSearch => "清空搜索".into(),

        // ── the host loop: what it says while it works (`plugin.rs`) ──
        Msg::TurnNotStored { message } => format!("这一回合没能存下来：{message}").into(),
        Msg::McpServerNotConfigured { server } => format!("配置里没有 MCP 服务器 {server}").into(),
        Msg::McpSignInLost => "认证中途断了，没有拿到结果".into(),
        Msg::McpSignedInReloadLater { server } => {
            format!("{server} 已认证，凭据已保存；当前有回合在跑，结束后执行 /mcp reload 连接它").into()
        }
        Msg::McpLoginUrl { server, url } => {
            format!("正在认证 MCP 服务器 {server}。浏览器没有打开的话，复制这个链接去打开：\n{url}").into()
        }
        Msg::McpSignInAsking { host } => format!("正在连接 {host}…").into(),
        Msg::McpSignInWaiting => "等待浏览器授权…".into(),
        Msg::MouseTakenBackAuto => "鼠标被终端收回了，已自动要回；若再次发生，ctrl-g 可手动切换".into(),
        Msg::ScreenNotConnectedProviders => "屏幕还没接上，改不了 provider".into(),
        Msg::NoProviderPort => "这个屏幕没有接 provider：启动器没有提供 `tui-providers`".into(),
        Msg::ProviderEdited { id } => format!("改好了 {id}").into(),
        Msg::ProviderProbePassed => "✓ 连通检测通过".into(),
        Msg::ProviderProbeFailed => "✗ 连通检测没通过 —— 原因和改法在对话里".into(),
        Msg::ProviderAddedAddModel { id } => format!("加好了 {id}，给它添一个模型").into(),
        Msg::ProviderAdded { id } => format!("加好了 {id}").into(),
        Msg::ProviderDeletedWithModels { id } => format!("删了 {id}，连同它下面的模型").into(),
        Msg::ProviderDeleted { id } => format!("删了 {id}").into(),
        Msg::ConfigWrittenReloadFailed { error } => format!("配置写下了，但会话没能重新加载：{error}").into(),
        Msg::ToolCatalogUnreadable { why } => format!("读不到工具目录：{why}").into(),
        Msg::ScreenNotConnectedTools => "屏幕还没接上，开关不了工具".into(),
        Msg::SwitchFailed { why } => format!("没成：{why}").into(),
        Msg::ScreenNotConnectedPlugins => "屏幕还没接上，改不了插件".into(),
        Msg::PluginJobCancelled => "不等了。它落地之后会自己收拾干净".into(),
        Msg::PluginInstallingAt { plugin, marketplace } => format!("正在装 {plugin}@{marketplace} …").into(),
        Msg::PluginUpdatingAt { plugin, marketplace } => format!("正在更新 {plugin}@{marketplace} …").into(),
        Msg::PluginUninstallingAt { plugin, marketplace } => format!("正在卸 {plugin}@{marketplace} …").into(),
        Msg::ReloadFailedAfterPlugin { why } => format!("但会话没能重新加载，新东西要等下次启动才生效：{why}").into(),
        Msg::ScreenNotConnectedSettings => "屏幕还没接上，改不了设置".into(),
        Msg::NoSettingsPort => "这个屏幕没有接设置：启动器没有提供 `tui-settings`".into(),
        Msg::SettingWrittenReloadFailed { why } => format!("设置已写入，但重新加载失败：{why}").into(),
        Msg::NowViewing { name } => format!("正在看 {name}").into(),
        Msg::PolicyBlockedNoWayOut => "策略边界挡下了这一步，而这次没有给出可选的走法".into(),
        Msg::PolicyQuestion => "这一步被策略挡下了。接下来怎么走？".into(),
        Msg::PolicyAsker => "策略".into(),
        Msg::NotDelivered { error } => format!("没有送达：{error}").into(),
        Msg::Compacted => "已压缩".into(),
        Msg::NothingWorthCompacting => "暂时没有值得压缩的".into(),
        Msg::CompactStopped => "已停止压缩，对话没有改动".into(),
        Msg::CompactFailed { error } => format!("没压缩成：{error}").into(),
        Msg::ClipboardHasNoImage => "剪贴板里没有图片".into(),
        Msg::OpeningLink { url } => format!("正在浏览器中打开 {url}").into(),
        Msg::OpenLinkFailed { reason } => format!("打不开链接：{reason}").into(),
        Msg::ImagePreviewFailed { reason } => format!("打不开图片：{reason}").into(),
        Msg::NoOpener => "这个界面不能打开文件".into(),
        Msg::ToolImage { ordinal } => format!("图片 {ordinal} · 点击打开").into(),
        Msg::ImageGone => "这张图已经找不到了".into(),
        Msg::ImageCorrupt => "图片数据损坏".into(),
        Msg::MouseHandedBackArrowScroll => "鼠标已交还终端 · ↑/↓ 滚动对话 · Ctrl+P/N 翻历史 · Ctrl+G 收回".into(),
        Msg::MouseTaken => "鼠标已收回 · ctrl+g 交还终端".into(),
        Msg::RawTop => "── atomcode · 本会话全文 ──".into(),
        Msg::RawBottom => "── 以上是本会话全文：可用终端自己的拖选、滚动、搜索 · 按任意键回到 atomcode ──".into(),
        Msg::MouseHandedBack => "鼠标已交还终端 · ctrl+g 收回 · /raw 跨屏选 · 滚轮滚动 · ↑↓/ctrl+p/n 历史 · ctrl+t 展开 · ctrl+o 思考".into(),
        Msg::MouseDisabledByTmux => "tmux 鼠标未开 · 运行 tmux set -g mouse on 即可用滚轮 · 多窗格时不自动接管，滚动可能翻出旧消息".into(),
        Msg::MouseHandedBackArrowScrollAtStart => "↑/↓ 滚动对话 · Ctrl+P / Ctrl+N 翻历史 · Ctrl+R 搜索\n终端保留鼠标，可直接拖选 · Ctrl+G 收回".into(),
        Msg::MouseUnreportedAtStart => "输入历史：Ctrl+P 上一条 · Ctrl+N 下一条 · Ctrl+R 搜索\n/keys 查看全部快捷键 · 终端保留鼠标，可直接拖选".into(),
        Msg::MouseUnreported => "这个终端不上报鼠标，鼠标留给终端 · 直接拖选 · 滚轮翻页 · Ctrl+P/N 翻输入历史".into(),
        Msg::MouseHandedBackAtStart => "鼠标已交还终端 · 拖选复制、右键粘贴 · Ctrl+T 展开/收起工具输出".into(),
        Msg::ReasoningNotReceived => "尚未收到思考内容；收到后会实时展示。".into(),
        Msg::NoProviderPanel => "这个屏幕没有 provider 面板：启动器没有提供 `tui-panel-providers`".into(),
        Msg::NoPluginPanel => "这个屏幕没有插件面板：启动器没有提供 `tui-panel-plugins`".into(),
        Msg::NoToolPanel => "这个屏幕没有工具面板：启动器没有提供 `tui-panel-tools`".into(),
        Msg::CopiedSelection => "已复制选中的内容".into(),
        Msg::MenuCopySelection => "复制选中".into(),
        Msg::MenuCopySelectionAbout => "把选中的文字写到剪贴板".into(),
        Msg::MenuCopy => "复制".into(),
        Msg::MenuCopyNothingAbout => "先拖选要复制的文字".into(),
        Msg::MenuCopyAll => "复制全文".into(),
        Msg::MenuCopyAllAbout => "把输入框写到剪贴板".into(),
        Msg::MenuPaste => "粘贴".into(),
        Msg::MenuPasteAbout => "从剪贴板插入".into(),
        Msg::MenuNewline => "换行".into(),
        Msg::MenuNewlineAbout => "在光标处换行（Ctrl+J）".into(),
        Msg::MenuClear => "清空".into(),
        Msg::MenuClearAbout => "丢掉草稿和附件".into(),
        Msg::MenuSend => "发送".into(),
        Msg::MenuSendAbout => "把这一条交给模型".into(),
        Msg::SelectionHasNoText => "选中的内容没有可复制的文字".into(),
        Msg::NothingToCopy => "没有可复制的内容".into(),
        Msg::ClipboardHasNoTextShort => "剪贴板里没有文本".into(),
        Msg::ClipboardUnresponsive => "剪贴板所属的应用没有响应，请重新复制后再试".into(),
        Msg::ModelCannotSeeImages { model } => format!("当前模型 `{model}` 看不了图片：贴进去也只会在发出去时被丢掉，所以没贴。\n换成能看图的模型再贴。").into(),
        Msg::ModelUnknownForImages => "还不知道这个 agent 用的是什么模型，图片没有去处，所以没贴。".into(),

        // ── installing a plugin: where it goes and what each action does (`plugins.rs`) ──
        Msg::ScopeUserName => "这台机器".into(),
        Msg::ScopeProjectName => "这个项目".into(),
        Msg::ScopeLocalName => "只有自己".into(),
        Msg::ScopeUserAbout => "装进 {user_dir}/plugins，哪个项目都能用".into(),
        Msg::ScopeProjectAbout => "装进 {project_dir}/plugins，跟着仓库走、同事也有".into(),
        Msg::ScopeLocalAbout => "装进 {project_dir}/plugins/local，不进 git，只有自己有".into(),
        Msg::ScopeUserShort => "机器".into(),
        Msg::ScopeLocalShort => "自己".into(),
        Msg::PluginTabAll => "全部".into(),
        Msg::PluginTabInstalled => "已装".into(),
        Msg::PluginTabMarkets => "市场".into(),
        Msg::PluginHookTrustedShort => "hook 已信任".into(),
        Msg::PluginHookUntrustedShort => "hook 未信任".into(),
        Msg::PluginHookIncompatibleShort => "hook 配置不兼容".into(),
        Msg::PluginHooksIncompatible { id } => format!("`{id}` 的 hook 配置不兼容。请更新或修复插件；运行 atomcode hooks list 查看详情，重新授权不能解决。").into(),
        Msg::DshUserScope => "DSH 软件包安装在用户 profile 中。".into(),
        Msg::DshUpdateWithVersion => "请用 /plugin install dsh:<包名>@<版本> 安装指定版本。".into(),
        Msg::DshTrustAction => "信任软件包".into(),
        Msg::DshUntrustAction => "撤销软件包信任".into(),
        Msg::DshTrustAbout => "允许此版本在本机运行 Node 代码。撤销对话后，插件对文件或外部服务的修改仍会保留".into(),
        Msg::DshUntrustAbout => "撤销对此软件包的执行授权".into(),
        Msg::DshTrusted => "软件包已信任".into(),
        Msg::DshUntrusted => "需要授权".into(),
        Msg::DshBrowserInWebUi => "可在 WebUI 的插件设置中查看可用的浏览器界面。".into(),
        Msg::DshRuntimeMissing => "缺少当前版本的 DSH 运行时。请运行 `atomcode plugin install-dsh-runtime`。".into(),
        Msg::DshUnavailable => "软件包不可用".into(),
        Msg::PluginActionTrust => "信任 hook".into(),
        Msg::PluginActionUntrust => "取消信任 hook".into(),
        Msg::PluginActionTrustAbout => "允许这个插件当前的 hook 命令运行".into(),
        Msg::PluginActionUntrustAbout => "停止运行这个插件的 hook 命令".into(),
        Msg::PluginActionUpdateAbout => "从市场再取一遍，卸掉旧的装上新的".into(),
        Msg::PluginActionUninstallAbout => "拿掉它，它带来的技能和钩子一并没有".into(),
        Msg::PluginTrustWhich => "要信任哪个插件？`/plugin trust <名字>`".into(),
        Msg::PluginUntrustWhich => "要取消信任哪个插件？`/plugin untrust <名字>`".into(),
        Msg::PluginHasNoHooks { id } => format!("插件 `{id}` 没有 hook").into(),
        Msg::PluginHooksTrusted { id, count } => format!("已信任 `{id}` 的 {count} 个 hook").into(),
        Msg::PluginHooksUntrustedNow { id } => format!("已取消信任 `{id}` 的 hook").into(),
        Msg::MarketActionBrowse => "看它带的插件".into(),
        Msg::MarketActionRemove => "删掉这个市场".into(),
        Msg::MarketActionBrowseAbout => "回到全部页，只留它的".into(),
        Msg::MarketActionUpdateAbout => "再拉一次，看它有没有新插件".into(),
        Msg::MarketActionRemoveAbout => "连同从它装的插件一起拿掉".into(),

        // ── how the conversation reads (`content.rs`) ──
        Msg::TrustTitle => "是否信任此目录？".into(),
        Msg::TrustWarning => "信任后，这里的文件可以在你的电脑上运行代码。".into(),
        Msg::TrustAllow => "信任并继续".into(),
        Msg::TrustQuit => "退出".into(),
        Msg::TrustBrings => "项目自带以下内容，信任后一起启用：".into(),
        Msg::TrustNewTitle => "此项目有新内容需要授权".into(),
        Msg::TrustNewWarning => "授权后，它们可以在你的电脑上运行命令，或免去审批：".into(),
        Msg::TrustNewAllow => "授权并继续".into(),
        Msg::TrustNewSkip => "暂不启用".into(),
        Msg::TrustMore { count } => format!("还有 {count} 行，按 PgUp/PgDn 查看").into(),
        Msg::TrustStandard => "项目内的编辑和普通命令直接执行，有风险的操作仍会先问你。".into(),
        Msg::TrustLimited => "每次执行命令、调试程序或修改文件都会先问你。".into(),
        Msg::TrustCovers => "项目自带的钩子、技能命令、放行规则和 MCP 服务器，启动时列出并一起授权，内容变化后会再问一次。".into(),
        Msg::TrustTakenBack => "项目自带的钩子、技能命令、放行规则和 MCP 服务器已一并取消授权。".into(),
        Msg::TrustStillLoaded => "当前会话暂时无法重新加载，已加载的部分还在用。空闲后运行 /reload 停用。".into(),
        Msg::TrustKeys => "↑↓ 选择   Enter 确认   Esc 退出".into(),
        Msg::TrustStatusTrusted => "已信任".into(),
        Msg::TrustStatusUntrusted => "未信任".into(),
        Msg::TrustAbout => "查看或更改项目信任设置".into(),
        Msg::TrustUsage => "/trust allow 信任 · /trust revoke 取消信任 · /trust list 查看列表".into(),
        Msg::TrustEmpty => "尚未保存任何项目信任记录。".into(),
        Msg::TrustNoProject => "当前目录未识别到项目。".into(),
        Msg::TrustError { error } => format!("无法读取或保存信任记录，未授予新权限。{error}").into(),
        Msg::TrustSmall => "请放大终端以查看完整内容。按 Esc 退出。".into(),
        Msg::ProcessNote => "思考过程".into(),
        Msg::ThoughtLines { gutter, n } => format!("{gutter} 思考 {n} 行").into(),
        Msg::ToolsRun { count } => format!("已执行了 {count} 个工具").into(),
        Msg::BrowserActions { count } => format!("已执行 {count} 次浏览器操作").into(),
        Msg::ToolsFailed { failed } => format!(" · {failed} 失败").into(),
        Msg::VerbSkill => "技能".into(),
        Msg::VerbMemory => "记忆".into(),
        Msg::VerbAsk => "提问".into(),
        Msg::AskAttachedImages { count } => format!("附 {count} 张图").into(),
        Msg::WebPageNeedsBrowser => "需要浏览器加载，未能读取".into(),
        Msg::WebPageUnreadable => "网页中没有可读取的正文".into(),
        Msg::EditTextMismatch => "原文未匹配，文件未修改；需按当前内容重试 · 点击查看详情".into(),
        Msg::OutcomeInterrupted => "已中断".into(),
        Msg::StepExitCode { code } => format!("退出码 {code}").into(),
        Msg::OutcomeFailedWith { first } => format!("失败 · {first}").into(),
        Msg::RunsInBackground => "后台运行".into(),
        Msg::JobNamed { state, job } => format!("{state}：{job}").into(),
        Msg::JobWait => "等待后台任务".into(),
        Msg::JobRunning => "后台任务仍在运行".into(),
        Msg::JobDone => "后台任务完成".into(),
        Msg::JobFailed => "后台任务失败".into(),
        Msg::JobStopped => "后台任务已停止".into(),
        Msg::JobKill => "停止后台任务".into(),
        Msg::TodoProgress { done, total } => format!("待办 {done}/{total}").into(),
        Msg::TodoDoing { done, total, doing } => format!("待办 {done}/{total}：{doing}").into(),
        Msg::TodoDid { done, total, did } => format!("待办 {done}/{total}，已完成：{did}").into(),
        Msg::TodoAllDone { total } => format!("待办 {total}/{total} 已完成").into(),
        Msg::OutcomeLines { lines } => format!("{lines} 行").into(),
        Msg::RewindScopeConversation => "对话".into(),
        Msg::RewindScopeCode => "工作区".into(),
        Msg::RewindScopeBoth => "对话与工作区".into(),
        Msg::RewoundToTurn { what, turn } => format!("↶ 已把{what}撤回到第 {turn} 轮之前").into(),
        Msg::RewoundEarlier { what } => format!("↶ 已把{what}撤回到更早的一轮之前").into(),
        Msg::AskRefuseChoice => "拒绝".into(),
        Msg::TurnFiles { count } => format!("本轮变更 {count} 个文件").into(),
        Msg::TurnBinaryFiles { count } => format!("{count} 个二进制文件").into(),
        Msg::TurnFilesUnavailable => "文件变更统计不可用".into(),
        Msg::TurnRounds { steps } => format!("{steps} 轮").into(),
        Msg::TurnTools { tools } => format!("{tools} 工具").into(),
        Msg::TurnCached { pct } => format!("本轮缓存 {pct}%").into(),
        Msg::SessionCached { pct } => format!("缓存 {pct}%").into(),
        Msg::StatusTokens { input, output } => format!("输入 {input} / 输出 {output}").into(),
        Msg::StatusTurns { turns } => format!("{turns} 回合").into(),
        Msg::StopProviderError => crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::RunEndedModelFailed),
        Msg::StopContextFull => "上下文空间不足 · 本次请求未完成".into(),
        Msg::ContextFull => "对话内容已超出当前模型的上下文窗口。".into(),
        Msg::ContextFullAdvice => "可以执行 /compact、新建会话，或换用上下文窗口更大的模型。".into(),
        Msg::ProviderBusy => "模型服务繁忙".into(),
        Msg::ProviderUnavailable => "模型服务暂不可用".into(),
        Msg::ProviderAccessDenied => "模型服务不允许这个账号使用当前模型".into(),
        Msg::ProviderAuthenticationFailed => "模型服务的 API key 未授权或已失效".into(),
        Msg::ProviderOutOfCredit => "账户余额不足或额度已用完".into(),
        Msg::ProviderNotFound => "模型或接口地址不存在".into(),
        Msg::ProviderRequestTooLarge => "这次发送的内容太大，模型服务不接受".into(),
        Msg::ProviderRequestRefused => "模型服务不接受这次请求".into(),
        Msg::ProviderCertificateFailed => "模型服务的证书没有通过校验".into(),
        Msg::ProviderAddressInvalid => "模型服务的地址不完整".into(),
        Msg::ProviderRateLimitError => "请求太频繁，被模型服务限流".into(),
        Msg::ProviderConnectionError => "无法连接模型服务".into(),
        Msg::ProviderModelProxyFailed => "无法通过模型代理连接模型服务。".into(),
        Msg::ProviderCheckModelProxy => "请在 /config 中检查「模型代理」和「模型代理地址」。".into(),
        Msg::ProviderSystemProxyReadFailed => "无法读取系统代理设置。".into(),
        Msg::ProviderCheckSystemProxy => "请检查系统代理的地址和端口。如果当前网络允许直连，可输入 /proxy no_proxy 后重试。".into(),
        Msg::ProviderResponseTimeout => "模型服务未及时响应".into(),
        Msg::ProviderConnectionTimeout => "连接模型服务超时".into(),
        Msg::ProviderTlsInterrupted => "与模型服务的加密连接中断".into(),
        Msg::ProviderPartialReply => "响应中断，已保留部分回复".into(),
        Msg::ProviderContinueReply => "请在当前会话回复「继续」；涉及文件修改或工具操作时，先核对已执行的结果。".into(),
        Msg::ProviderUnknownError => "模型请求失败".into(),
        Msg::ProviderTryAgain => "稍后发送「继续」，或用 /model 换模型。".into(),
        Msg::ProviderCheckAccess => "请确认账号有权使用它，或用 /model 换模型。".into(),
        Msg::ProviderCheckCredentials => "请在 /provider 里检查这个服务的 API key。".into(),
        Msg::ProviderTopUp => "请到服务商处充值，或用 /model 换模型。".into(),
        Msg::ProviderCheckModelAndAddress => "请在 /provider 检查模型名和 base_url，或用 /model 换模型。".into(),
        Msg::ProviderShrinkRequest => "请用 /compact 压缩对话，或减少附件。".into(),
        Msg::ProviderCheckCertificate => "请检查系统时间。如果公司网络使用自己的证书，请把它加入系统证书库后重试，或用环境变量 ATOMCODE_CA_BUNDLE 指定它的 PEM 文件并重启。".into(),
        Msg::ProviderFixAddress => "base_url 要以 http:// 或 https:// 开头，请在 /provider 里改正。".into(),
        Msg::ProviderOriginalError { error } => format!("原始错误：{error}").into(),
        Msg::ProviderReasonQuoted { reason, words } => format!("{reason}：{words}").into(),
        Msg::ProviderCheckRequest => "请重试，或用 /model 换模型。".into(),
        Msg::ProviderCheckConnection => "请检查网络、代理（/proxy）和服务地址（/provider），然后重试。".into(),
        Msg::ProviderNoFallback => "服务端也没有这个模型的备用线路。".into(),
        Msg::ProviderRetryProlonged => "模型服务暂时不稳定，正在自动重试 · Esc 停止".into(),
        Msg::ProviderRetryAfter { secs } => format!("服务要求等待 {secs} 秒后再试。").into(),
        Msg::ProviderRetryDetailsHint => "详情：/errors".into(),
        Msg::ProviderErrorDetails => "原始错误 · 点击展开或收起，也可输入 /errors show".into(),
        Msg::ProviderErrorStatus { reason, status } => format!("{reason} ({status})").into(),
        Msg::TeamPanelEmpty => "当前没有团队成员或后台任务，暂无可展示的团队面板。".into(),
        Msg::TeamPanelExpanded => "团队面板已展开。".into(),
        Msg::TeamPanelCollapsed => "团队面板已收起。".into(),
        Msg::StopCancelled => "已中断".into(),
        Msg::StopMaxRounds => "已中断 · 轮数用完了".into(),
        Msg::StopByPolicy => "已中断 · 一条停止策略叫停（时限或预算）".into(),
        Msg::StopRunawayFuse => "已中断 · 已达到执行循环安全上限".into(),
        Msg::StopToolLoop => {
            "已中断 · 模型反复同一步、没有进展 —— 换个说法或给点提示，再发一条消息继续".into()
        }
        Msg::StopPromptRejected => "已中断 · 输入被拒绝".into(),
        Msg::StopPolicyDenied => "已中断 · 安全策略拦下了这一步".into(),
        Msg::StopRateLimited => "已暂停 · 触发限流".into(),
        Msg::StopTimeout => "已中断 · 模型长时间没有回应".into(),
        Msg::StopInternalError => "AtomCode 内部出错，本轮已停止".into(),
        Msg::StopUnfinished => "已中断 · AtomCode 在这一轮完成前就退出了".into(),
        Msg::StopInvariantViolated => "已中断 · 内部不变量被破坏，这条会话不宜再续".into(),
        Msg::StopMaxContinuations => "已中断 · 自动续跑次数用完了".into(),
        Msg::StopAt { at } => format!("停下 {at}").into(),

        // ── the live strip and the folded-lines notes (`modules/live.rs`, `host.rs`) ──
        Msg::LiveWaitingForMember { n } => format!("等待 {n} 个子 agent 完成").into(),
        Msg::LiveStopping => "正在停止".into(),
        Msg::LiveRecognizingImage => "正在识别图片".into(),
        Msg::LiveCompacting => "正在压缩".into(),
        Msg::LiveWaitingForBackground { n } => format!("等待 {n} 个后台任务完成").into(),
        Msg::LiveWaiting => "正在等待模型".into(),
        Msg::LiveWaitingLong => "正在等待模型 · Esc 停止".into(),
        Msg::LiveThinking => "正在思考".into(),
        Msg::LiveThinkingReceiving => "正在思考 · Ctrl+O 查看".into(),
        Msg::LiveThinkingExpanded => "正在思考 · Ctrl+O 收起".into(),
        Msg::LiveRetryWait { secs, attempt, max } => format!("请求失败 · {secs}s 后重试（{attempt}/{max}）").into(),
        Msg::LiveRetryRequest { attempt, max } => format!("正在重新请求模型（{attempt}/{max}）").into(),
        Msg::LiveWriting => "正在回复".into(),
        Msg::LiveSilentFor { secs } => format!("已 {secs} 秒没有新内容").into(),
        Msg::LivePendingTools { n } => format!("待完成 {n} 个工具").into(),
        Msg::LiveElapsed { took } => format!("耗时 {took}").into(),
        Msg::LiveIn { tokens } => format!("↑ {tokens}").into(),
        Msg::LiveOut { tokens } => format!("↓ {tokens}").into(),
        Msg::LiveCached { hit } => format!("缓存 {hit}").into(),
        Msg::LiveSpeed { rate } => format!("{rate} tok/s").into(),
        Msg::FoldedLines { hidden } => format!("⋯ 已折叠 {hidden} 行，点击展开").into(),
        Msg::MoreBelow { arrow, lines } => format!(" {arrow} 还有 {lines} 行 · 点击回到底部 ").into(),

        // ── the plugin panel (`modules/plugins.rs`) ──
        Msg::AddMarketNotesHead => "可以是：".into(),
        Msg::AddMarketNoteHttps => "  · atomgit.com/某某/某仓库（前面带不带 https:// 都行）".into(),
        Msg::AddMarketNoteSsh => "  · git@atomgit.com:某某/某仓库.git".into(),
        Msg::AddMarketNoteGithub => "  · 某某/某仓库（GitHub 上的仓库）".into(),
        Msg::AddMarketNoteLocal => "  · file:///本地/某个仓库".into(),
        Msg::PluginsNoMarketsYet => "  一个市场都还没有 —— 到「市场」页加一个".into(),
        Msg::PluginsNoMatch => "  没有匹配的插件".into(),
        Msg::PluginsNothingInstalled => "  还什么都没装".into(),
        Msg::PluginsNoMatchInstalled => "  装上的里头没有匹配的".into(),
        Msg::PluginsNoMatchMarkets => "  没有匹配的市场".into(),
        Msg::PluginFormScopeTitle { plugin, marketplace } => format!("装 {plugin}@{marketplace} —— 装到哪儿").into(),
        Msg::PluginFormAddMarketTitle => "加一个市场".into(),
        Msg::MarketPluginCount { n } => format!("{n} 个插件").into(),
        Msg::MarketInstalledCount { n } => format!("装了 {n}").into(),
        Msg::ArmedRemoveMarket => "再按一次 ^d 删掉这个市场".into(),
        Msg::ArmedRemoveMarketWithPlugins { n } => format!("再按一次 ^d 删掉它，连同从它装的 {n} 个插件").into(),
        Msg::ArmedUninstall => "再按一次 ^d 卸载".into(),
        Msg::FieldAddress => "地址".into(),
        Msg::LegendStopWaiting => "不等了".into(),
        Msg::LegendAdd => "加上".into(),
        Msg::LegendThisOne => "就这个".into(),
        Msg::LegendBack => "返回".into(),
        Msg::LegendPressAgain => "再按一次".into(),
        Msg::LegendInstallOrOpen => "装它 / 看它".into(),
        Msg::LegendUpdateOrRemove => "更新或卸载".into(),
        Msg::LegendOpen => "打开".into(),
        Msg::LegendAddMarket => "加市场".into(),
        Msg::LegendTakeAway => "拿掉".into(),

        // ── the provider panel (`modules/providers.rs`) ──
        Msg::ProvidersNoMatch => "  没有匹配的 provider".into(),
        Msg::ModelsNoMatch => "  没有匹配的模型".into(),
        Msg::ProviderFormEdit { id } => format!("改 {id}").into(),
        Msg::ProviderFormAddAccount => "添加 provider".into(),
        Msg::ProviderFormAddModelTo { account } => format!("给 {account} 添加模型").into(),
        Msg::ProviderModelCount { n } => format!("{n} 个模型").into(),
        Msg::ProviderHasKey => "有密钥".into(),
        Msg::ProviderNoKey => "没有密钥".into(),
        Msg::ProviderManaged => "登录管理".into(),
        Msg::ProviderVision => "视觉".into(),
        Msg::FieldName => "名字".into(),
        Msg::FieldProtocol => "协议".into(),
        Msg::FieldKey => "密钥".into(),
        Msg::FieldVision => "看图".into(),
        Msg::FieldEffort => "思考强度".into(),
        Msg::FieldLevels => "可选强度".into(),
        Msg::FieldWindow => "上下文预算".into(),
        Msg::ContextBudgetSource => "预算来源：当前模型配置或默认值，并非服务端实测容量。".into(),
        Msg::AutoContextBudgetNote => "auto 路由的实际窗口未知，请设置保守预算；上次响应模型不保证下一次仍使用同一模型。".into(),
        Msg::VisionYes => "能".into(),
        Msg::VisionNo => "不能".into(),
        Msg::EffortUnsupported => "不支持".into(),
        Msg::YesWord => "是".into(),
        Msg::NoWord => "否".into(),
        Msg::KeyLeaveBlankToKeep => "（留空则不改）".into(),
        Msg::LegendNextField => "下一项".into(),
        Msg::LegendChangeValue => "改".into(),
        Msg::LegendToggleLevel => "启用/停用这一档（✓ 为启用）".into(),
        Msg::LegendPickLevel => "选档位".into(),
        Msg::WindowAutomatic => "未指定（协议默认值）".into(),
        Msg::FieldOutputTokens => "最大输出 Tokens".into(),
        Msg::OutputAutomatic => "自动（清除输出上限设置）".into(),
        Msg::LegendTypeOutput => "输入正整数，如 4096、32k；单次输出上限，自动使用程序默认策略".into(),
        Msg::OutputInvalid => "无效数值：请输入 1–4294967295 的整数，可用 k/m；方向键可选自动".into(),
        Msg::WindowCustom => "自定义".into(),
        Msg::LegendTypeWindow => "输入 token 数，如 200000、200k、1m".into(),
        Msg::LegendBackToPresets => "换回预设".into(),
        Msg::LegendPressAgainToDelete => "再按一次删除".into(),
        Msg::LegendChange => "修改".into(),
        Msg::ProviderSectionAdded => "已添加".into(),
        Msg::ProviderSectionServer => "服务端还有".into(),
        Msg::ProviderConnectionRow => "连接".into(),
        Msg::ProviderAddProviderRow => "＋ 添加提供商".into(),
        Msg::ProviderAddModelRow => "＋ 添加模型…".into(),
        Msg::ProviderManualRow => "＋ 手动添加模型…".into(),
        Msg::ProviderManualRowWith { query } => format!("＋ 手动添加「{query}」").into(),
        Msg::ProviderAdding => "添加中…".into(),
        Msg::ProviderDiscoveryLoading => "正在获取服务端模型…".into(),
        Msg::ProviderManagedHint => "登录管理 · /login 重新登录 · /logout 退出".into(),
        Msg::ProviderConnectionChanged => "连接已变更，未添加".into(),
        Msg::ProviderArmedDelete => "再按一次 Ctrl+D 删除".into(),
        Msg::LegendEditIt => {
            crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::ProviderMenuEdit)
        }
        Msg::LegendDelete => "删除".into(),
        Msg::LegendRemove => "移除".into(),
        Msg::LegendSwitch => "切换".into(),
        Msg::LegendAddIt => "添加".into(),
        Msg::LegendEditThenAdd => "编辑后添加".into(),
        Msg::LegendRetry => "重试".into(),
        Msg::LegendAddAndUse => "添加并使用".into(),
        Msg::ProviderMoreSettings => "更多设置 ▸".into(),
        Msg::ProviderEffortFailed { why } => format!("推理强度设置失败：{why}").into(),
        Msg::LegendShowAll => "展开全部".into(),
        Msg::ProviderSwitching => "切换中…".into(),
        Msg::ProviderSwitchFailedOnRow { why } => format!("已添加，切换失败：{why}").into(),

        // ── the host side of the screen (`atomcode-cli`) ──
        Msg::HostConfigNotEditable => "这里不能修改配置".into(),
        Msg::HostHeld => "停着".into(),
        Msg::SourceConfigFile => "配置文件".into(),
        Msg::SourceSettings => "设置".into(),
        Msg::SourceLoaded => "已加载".into(),
        Msg::SourceShadowed => "被遮蔽，未加载".into(),
        Msg::SourceEmpty => "空文件，未加载".into(),
        Msg::SourceUnreadable => "无法读取，未加载".into(),
        Msg::SourceNotLoaded => "未加载".into(),
        Msg::SourceDiskChanged => "磁盘已变更；恢复会话时刷新指令".into(),
        Msg::SourceSkillDirs => crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::CmdCatalogSkillDirs),
        Msg::SourceSkills => "已加载的 skill".into(),
        Msg::SourceSkillDiagnostics => crate::product::t_with(crate::Locale::ZhCn, crate::product::Msg::CmdCatalogSkillDiagnostics),
        Msg::SourceSkillSummary { loaded, directories, overridden, failed } => {
            let mut text = format!("已加载 {loaded} 个 · 扫描目录 {directories} 个");
            if overridden > 0 { text.push_str(&format!(" · 同名覆盖 {overridden} 个")); }
            if failed > 0 { text.push_str(&format!(" · 加载失败 {failed} 个")); }
            text.push_str("\n输入 /skills 查看详情"); text.into()
        },
        Msg::SourceInstructionFiles => "指令文件".into(),
        Msg::SourceMemoryFiles => "记忆文件".into(),
        Msg::HostNoEditableConfig => "这里没有可以修改的配置".into(),
        Msg::HostNoModelCatalog => "这里没有模型列表".into(),
        Msg::NameCannotBeEmpty => "名字不能是空的".into(),
        Msg::SettingThinking => "思考".into(),
        Msg::RuntimeAlreadyStopped => "这个会话已经停止了，重新打开它就能继续。".into(),
        Msg::NoProviderConfigured => "还没有可用的模型。用 /login 登录，或用 /provider 添加。".into(),
        Msg::LoginExpired => "登录已过期。请用 /login 重新登录，或用 /provider 选择其他模型服务。".into(),
        Msg::ProviderUnsupportedByBuild => "这个版本不能使用 AtomGit 的模型。请安装官方版本，或用 /model 换模型。".into(),
        Msg::ScreenNotConnectedAgent => "屏幕还没接上 agent".into(),
        Msg::HostHasNoControl => "这里不能控制会话".into(),
        Msg::HostNotFoundShort => "找不到：会话已经换过了".into(),
        Msg::NoModelSelected => "现在没有选中的模型，这一项无处可写".into(),
        Msg::RetryCountFor { selection } => format!("{selection} 的重试次数").into(),
        Msg::NoSuchSetting { id } => format!("没有叫 `{id}` 的设置").into(),

        // ── the provider forms' refusals (`atomcode-cli`) ──
        Msg::ProviderNameRules => "给它起个名字：字母、数字、`-`、`_`、`.`".into(),
        Msg::ProtocolNeedsEndpoint => "这个协议没有默认地址，得填一个".into(),
        Msg::ManagedCannotEditUseLogin { id } => format!("{id} 归登录管理，这儿改不了；用 /login").into(),
        Msg::ManagedCannotDeleteUseLogout { id } => format!("{id} 归登录管理，这儿删不了；用 /logout").into(),
        Msg::NotInConfig { id } => format!("配置里没有 {id}").into(),
        Msg::IdAlreadyInConfig { id } => format!("配置里已经有 {id}").into(),
        Msg::ModelAlreadyUnderAccount { model } => format!("这个账号下已经有 {model}").into(),
        Msg::LegacyHasNoDisplayName { id } => format!("{id} 是旧格式条目，不能设显示名").into(),
        Msg::AccountModelsManaged { account } => format!("{account} 的模型归登录管理").into(),
        Msg::ModelNameCannotBeEmpty => "模型名不能是空的".into(),
        Msg::ManagedCannotEdit { id } => format!("{id} 归登录管理，这儿改不了").into(),
        Msg::ManagedCannotDelete { id } => format!("{id} 归登录管理，这儿删不了").into(),

        // ── installing plugins, from the launcher's side (`atomcode-cli`) ──
        Msg::SeedPluginInstalled { plugin, marketplace } => format!("装上了 {plugin}@{marketplace}").into(),
        Msg::UpdatedToday => "今天更新".into(),
        Msg::UpdatedYesterday => "昨天更新".into(),
        Msg::UpdatedDaysAgo { days } => format!("{days} 天前更新").into(),
        Msg::PluginInstalledVerb => "装好了".into(),
        Msg::PluginUpdatedVerb => "更新好了".into(),
        Msg::UninstallFailed { error } => format!("卸不掉：{error}").into(),
        Msg::Uninstalled { id } => format!("卸掉了 {id}").into(),
        Msg::MarketAddFailed { error } => format!("加不上：{error}").into(),
        Msg::CancelledNothingLeft { what } => format!("取消了，{what} 没有留下").into(),
        Msg::MarketCarriesNothing => "它没带插件".into(),
        Msg::MarketCarriesSome { n, names } => format!("它带着 {n} 个插件：{names} …").into(),
        Msg::MarketCarriesAll { n, names } => format!("它带着 {n} 个插件：{names}").into(),
        Msg::MarketFoundTitle => "要加这个仓库吗？".into(),
        Msg::MarketAdded { name, source, carries } => format!("加上了市场 {name}（{source}）。{carries}。装还是要一个个装：`/plugin install <名字>`，或者在面板里按 enter").into(),
        Msg::MarketUpdateFailed { error } => format!("更新不了：{error}").into(),
        Msg::MarketUpdated { name, commit, plugins } => format!("市场 {name} 更新到 {commit}，带着 {plugins} 个插件").into(),
        Msg::MarketRemoveFailed { error } => format!("删不掉：{error}").into(),
        Msg::MarketRemoved { name } => format!("删掉了市场 {name}，连同从它装的插件").into(),
        Msg::MarketRemovedWithLeftovers { name, failed } => format!("删掉了市场 {name}，但这几个没卸干净：{failed}").into(),
        Msg::PluginInstallFailed { error } => format!("没装上：{error}").into(),
        Msg::TallySkills { n } => format!("{n} 个技能").into(),
        Msg::TallyCommands { n } => format!("{n} 条命令").into(),
        Msg::TallyHooks => "钩子".into(),
        Msg::TallyBrought { what } => format!("，带来 {what}").into(),
        Msg::JobDidNotStart { error } => format!("这件活没跑起来：{error}").into(),
        Msg::ListJoiner => "、".into(),

        // ── signing in, from the screen (`atomcode-cli`) ──
        Msg::CmdAboutTuiLogin => "登录并配好 provider；已登录则刷新 codingplan 配置".into(),
        Msg::SetupThreadDied => "codingplan setup 线程崩了".into(),
        Msg::QuotaRefreshCheckingCurrentConfig => "套餐刷新已触发额度核验；当前任务沿用原配置，配置变更需在任务结束后重新加载。".into(),
        Msg::GoalQuotaWaiting { secs } => format!("Goal 等待额度恢复 · {secs}s").into(),
        Msg::GoalQuotaChecking => "Goal 正在核验额度".into(),
        Msg::LoopQuotaWaiting { secs } => format!("Loop 等待额度恢复 · {secs}s").into(),
        Msg::LoopQuotaChecking => "Loop 正在核验额度".into(),
        Msg::LoopQuotaShort => "Loop 等待额度".into(),
        Msg::GoalQuotaShort => "Goal 等待额度".into(),
        Msg::QuotaAvailableContinueManually => "当前额度可用。若任务仍处于暂停状态，可发送「继续」继续当前对话；已结束的 loop 需要手动重新启动。".into(),
        Msg::ConfigWrittenReloadFailedCli { error } => format!("配置已写入，但重新加载失败：{error}").into(),
        Msg::CpRefreshSwitched { to } => format!("CodingPlan 已下线你正在用的模型，改用 {to}").into(),
        Msg::CpRefreshReloadAfterTask => "任务结束后输入 /reload 生效".into(),
        Msg::CpRefreshReloadFailed { error } => format!("但没有切换成功（{error}），请用 /model 重新选择").into(),
        Msg::CpRefreshNoAnswer => "会话没有响应".into(),
        Msg::CpRefreshDetailJoiner => "，".into(),
        Msg::SignedInSettingUpProvider => "登录成功，正在配置模型服务…".into(),
        Msg::AlreadySignedInRefreshing => "已登录，正在刷新 codingplan 配置…".into(),
        Msg::TokenRejectedSigningInAgain => "服务端不认这个 token 了，重新登录一次…".into(),
        Msg::SignedInAgainRerunningSetup => "重新登录成功，正在重新配置模型服务…".into(),
        Msg::ConfigNotWritten { error } => format!("配置没写成：{error}").into(),
        Msg::LoginCouldNotStart { error } => format!("登录起不来：{error}").into(),
        Msg::LoginAutoOpenFailed { reason } => {
            format!("  未能自动打开浏览器：{reason}").into()
        }
        Msg::LoginFailed { error } => format!("登录没成：{error}").into(),
        Msg::LoginNoAnswer => "登录没了回音".into(),
        Msg::TokenExchangeFailed { error } => format!("换 token 没成：{error}").into(),
        Msg::SignedInCredentialsNotSaved { error } => format!("登录成功，但凭据保存失败：{error}").into(),
        Msg::ScanOrOpen => "用手机扫码，或在浏览器里打开：".into(),
        Msg::InternalError { error } => format!("internal error：{error}").into(),

        Msg::RecoveryTitle => "登录已失效，请选择如何继续".into(),
        Msg::RecoveryLogin => "重新登录 AtomGit".into(),
        Msg::RecoveryProvider => "切换或连接其他模型服务".into(),
        Msg::ModelSetupTitle => "选择模型接入方式".into(),
        Msg::ModelSetupLogin => "使用 AtomGit 账号登录".into(),
        Msg::ModelSetupLoginAbout => "扫码授权，领取免费 Coding Plan 额度。".into(),
        Msg::ModelSetupProvider => "连接已有的模型服务".into(),
        Msg::ModelSetupProviderAbout => "使用第三方或自建服务，按需填写 API 地址和密钥。".into(),
        Msg::ModelSetupKeys => "↑/↓ 切换 · Enter 确认 · Esc 稍后再配（/login 或 /provider） · 也可在另一个终端运行 atomcode webui --local，用浏览器配置".into(),
        Msg::ModelSetupWaiting => "等待 AtomGit 授权…".into(),
        Msg::ModelSetupOpenLink => "请在浏览器中打开此链接。".into(),
        Msg::ModelSetupCompleting => "正在应用登录结果…".into(),
        Msg::LoginLinkKeys => "点击链接打开 · c 复制链接 · Esc 取消登录并返回".into(),
        Msg::LoginCancelKey => "Esc 取消登录并返回".into(),
        Msg::LoginCancelled => "已取消登录。".into(),
        Msg::LoginAlreadyRunning => "登录已在进行中。".into(),
        Msg::RollbackConfirmSwitch => "会切换到上一版本，并在这个目录里重新启动 AtomCode。".into(),
        Msg::RollbackConfirmNoUpdates => {
            "之后不再自动升级；想回到新版本时运行 /upgrade（或命令行 `atomcode upgrade`）。".into()
        }
        Msg::RollbackConfirmKeys => "enter 回退并重启 · esc 取消".into(),
        Msg::RollbackNothingToRollBackTo { path } => format!(
            "没有可回退的上一版本：{path} 不存在。通过自动更新或 `atomcode upgrade` 升级过一次之后，才会留下上一版本。"
        )
        .into(),
        Msg::ShareNoModel => "还没有配好模型——先 /login 或 /model".into(),
        Msg::CmdAboutWebui => "打开本机网页，open 重新打开浏览器，setup 进入独立配置界面，remote 开启中继，lan 开启局域网，stop 结束".into(),
        Msg::WebuiTakes => "[remote | lan | --host <地址>] [--port <端口>] [--no-open] | open | setup | stop".into(),
        Msg::WebuiSetupStarted => "WebUI 已以独立模式启动，可在设置中配置模型服务。".into(),
        Msg::WebuiInvalidArguments { argument } => format!("/webui 参数 `{argument}` 无效或缺少参数值。可用 /webui [remote | lan | --host <地址>] [--port <0-65535>] [--no-open]、/webui open、/webui setup 或 /webui stop。").into(),
        Msg::CmdAboutSync => "共享这个会话，但什么也不打开（off 停止）".into(),
        Msg::SyncTakes => "[off]".into(),
        Msg::CmdAboutDesktop => "打开桌面端".into(),
        Msg::CmdAboutApp => "把这个会话共享给手机 App（stop 结束）".into(),
        Msg::AppTakes => "[stop]".into(),
        Msg::AppRelayDisabled => "本部署关掉了远程访问(ATOMCODE_ENABLE_RELAY=0)".into(),
        Msg::AppRelayNotStarted { error, path } => {
            format!("中继客户端没启动起来({error})；试过的路径是 `{path}`").into()
        }
        Msg::AppStopped => "手机已经连不到这个会话了。".into(),
        Msg::AppWasNotOn => "本来手机就连不到。".into(),
        Msg::AppPairTitle => "配对手机".into(),
        Msg::AppPairScan => "在 GitCode App 里：首页 → AtomCode → 扫一扫，对准这张码。".into(),
        Msg::AppPairType => "扫不了的话，把这串口令粘进 App：".into(),
        Msg::AppPaired => "配对码给出去了——App 扫到就进这个会话；断开用 `/app stop`。".into(),
        Msg::CmdAboutAppPaired => "配对屏关掉了".into(),
        Msg::RelayNeedsLogin => "中继客户端要从登录后的 release 里取——先 /login".into(),
        Msg::RelayUnsupportedPlatform { os, arch, dir } => {
            format!("{os}/{arch} 没有发布中继客户端——自己编一个放到 {dir}").into()
        }
        Msg::RelayDownloadOff { dir } => format!(
            "自动下载关着(ATOMCODE_RELAY_CLIENT_SKIP_DOWNLOAD=1)——把中继客户端放到 {dir}"
        )
        .into(),
        Msg::RelayDownloadFailed {
            error,
            dir,
            releases,
            install,
        } => format!(
            "中继客户端没下下来：{error}\n\n\
             自己装：\n\
             1. 打开 {releases}\n\
             2. 下对应平台的那个 binary\n\
             3. 存成 {dir}/atomcode-relay-client 并加上可执行权限\n\
             4. 重新 /app\n\n\
             或者一行装好：\n{install}"
        )
        .into(),
        Msg::ShareStarted => "这个会话已共享——浏览器或手机上看到的是同一段对话。".into(),
        Msg::ShareStopped => "已停止共享这个会话。".into(),
        Msg::ShareWasNotOn => "本来就没有在共享。".into(),
        Msg::DesktopOpening { name, path } => format!("正在打开 {name}({path})").into(),
        Msg::DesktopLaunchFailed { path, error } => format!("{path} 没能启动：{error}").into(),
        Msg::DesktopLaunchUnconfirmed { path, error, url } => {
            format!("{path} 没能启动：{error}。如果还没装桌面端，可从这里下载：{url}").into()
        }
        Msg::DesktopNotInstalled { url } => format!("这台机器上没装桌面端——{url}").into(),
        Msg::CmdAboutSchedule => "排了哪些定时任务，各自下次什么时候跑".into(),
        Msg::CmdAboutOpenRouter => {
            "接上 OpenRouter 的免费模型（授权过就直接用保存的 key；login 重新授权）".into()
        }
        Msg::OpenRouterTakes => "[api key | login]".into(),
        Msg::OpenRouterUsingSavedKey => {
            "用的是上次授权保存的 key，不用再去浏览器（要换账号：/openrouter login）。".into()
        }
        Msg::OpenRouterSavedKeyRejected => "上次保存的 key 已经失效，重新授权一次。".into(),
        Msg::OpenRouterSavedKeyUnchecked => {
            "没能确认上次保存的 key 还有没有效（网络或代理？），先照用；后面失败的话用 /openrouter login 重新授权。".into()
        }
        Msg::OpenRouterConnecting => "正在接 OpenRouter…".into(),
        Msg::OpenRouterAuthorise { url } => {
            format!("去浏览器里授权。没自动打开的话：{url}").into()
        }
        Msg::OpenRouterNoAnswer => "浏览器那边没有回应——取消了，或者超时了。".into(),
        Msg::OpenRouterNoFreeModels => "OpenRouter 没有返回可用的免费模型。".into(),
        Msg::OpenRouterConnected {
            added,
            removed,
            default,
        } => match removed {
            0 => format!("OpenRouter 接上了：新增 {added} 个免费模型，默认模型是 `{default}`。")
                .into(),
            _ => format!(
                "OpenRouter 接上了：新增 {added} 个免费模型，移除 {removed} 个不在这次推荐里的旧免费模型（下架、开始收费或被挤出前 5），默认模型是 `{default}`。你自己配置的模型没有改动。"
            )
            .into(),
        },
        Msg::OpenRouterDefaultRetired { from, to } => {
            format!("原来的默认模型 `{from}` OpenRouter 已经不再提供，已换成 `{to}`。").into()
        }
        Msg::OpenRouterRetired { names } => format!(
            "另外删掉了 OpenRouter 已经不再提供的模型（不管是不是你自己加的，留着只会一用就 404）：{names}。"
        )
        .into(),
        Msg::OpenRouterDefaultReplaced { from, to } => {
            format!("原来的默认模型 `{from}` 不在这次的免费推荐里，已换成 `{to}`。").into()
        }
        Msg::OpenRouterNotReloaded { error } => {
            format!("OpenRouter 接上并已保存，但这次会话没重载({error})；下次启动生效。").into()
        }
        Msg::OpenRouterFailed { error } => {
            format!("OpenRouter 没接上：{error}。可以重试，或用 /openrouter login 重新授权。").into()
        }
        Msg::ScheduleNone => "还没有定时任务。用 `atomcode schedule add` 排一个。".into(),
        Msg::ScheduleTaskLine {
            id,
            title,
            next,
            last,
            state,
        } => format!("{id} · {title} · 下次 {next} · 上次 {last} · {state}").into(),
        Msg::ScheduleOn => "开".into(),
        Msg::ScheduleOff => "关".into(),
        Msg::ScheduleEditInTheCli => {
            "增删用 `atomcode schedule add` / `remove`；到点执行的是操作系统的调度器。".into()
        }
        Msg::CmdAboutProxy => "出站代理：跟随系统、固定当前代理，或不走代理".into(),
        Msg::GcAbout => "预览旧会话清理".into(),
        Msg::GcUsage => "输入 /gc 预览，或输入 /gc --apply 执行已预览的清理。".into(),
        Msg::GcBusy => "会话清理正在进行。".into(),
        Msg::GcPreviewFirst => "请先输入 /gc 预览清理范围。".into(),
        Msg::GcApplyHint => "输入 /gc --apply 将永久删除这些会话及其附件。".into(),
        Msg::GcLowSpace { free } => format!("会话目录所在磁盘仅剩 {free}。输入 /gc 预览清理范围。").into(),
        Msg::GcFailed { error } => format!("会话清理失败（{error}）。").into(),
        Msg::GcPreview { used, count, empty, estimated, skipped } => format!("会话目录文件大小 {used}。{count} 个旧会话符合清理条件（含 {empty} 个空会话），预计可清理 {estimated}，检查时跳过 {skipped} 个。迁移备份和独立的代码回退仓库会保留。").into(),
        Msg::GcApplied { deleted, skipped, failed, removed } => format!("已删除 {deleted} 个旧会话，跳过 {skipped} 个，{failed} 个未能完成。移除了 {removed} 的会话文件。").into(),
        Msg::ProxyTakes => "[follow_system | default_proxy | no_proxy]".into(),
        Msg::ProxyPickerTitle { current } => format!("出站代理（现在：{current}）").into(),
        Msg::ProxyPickerModel { mode } => format!("；模型请求单独设置为 {mode}，在 /config 中修改").into(),
        Msg::ProxyFollowSystemAbout => "跟随环境和系统代理；模型请求在本地代理关闭时自动直连，恢复后重新使用（默认）".into(),
        Msg::ProxyDefaultProxyAbout { captured } => {
            format!("把这次启动时的代理固定写进配置，以后每次都用它：{captured}").into()
        }
        Msg::ProxyNoProxyAbout => "所有出站请求都不走代理".into(),
        Msg::ProxySet { summary } => format!("出站代理已改为 {summary}，模型连接已重建。").into(),
        Msg::ProxySetNotReconnected { summary, error } => format!(
            "出站代理已改为 {summary} 并已保存，但模型连接没有重建（{error}）；下次建连接时生效。"
        )
        .into(),
        Msg::ProxyUnknown { wanted } => {
            format!("没有叫「{wanted}」的代理模式：可选 follow_system、default_proxy、no_proxy。").into()
        }
        Msg::ProxySaveFailed { error } => format!("代理设置没写进配置文件：{error}").into(),
        Msg::SteeringQueued => "将在下一次工具调用后提交的消息（按 Ctrl+X 中断并立即发送）".into(),
        Msg::QueueDraftUsage => "已恢复草稿，待确认 · /queue --send 序号 发送，/queue --discard 序号 丢弃".into(),
        Msg::QueueWaiting => "排队中 · 当前回合结束后依次发送".into(),
        Msg::CmdAboutQueue => "排队：当前回合结束后再发这条消息（不插话）".into(),
        Msg::QueueWhat => "用法：/queue <消息>".into(),
        Msg::QueueRefused { reason } => format!("没能排队：{reason}").into(),
        Msg::RemoteRan { command } => format!("（另一端执行了 {command}）").into(),
        Msg::RemoteDesktopOnly => "这条得在这台机器上敲。另一端能用的是：".into(),
        Msg::UsageUnknown { why } => format!("问不到还剩多少：{why}").into(),
        Msg::BackgroundPolls { job, count } => format!("等待后台任务：{job} · 已检查 {count} 次 · 点击展开").into(),
        Msg::CopySendFailed => "复制请求发送失败；可按 Ctrl+G 后重新拖选，用终端复制。".into(),
        Msg::CopyTooLarge => "选区超过终端复制限制（100,000 字节），未发送；请缩小选区或按 Ctrl+G 使用终端复制。".into(),
        Msg::CopyRemoteHandedOver => "远端复制请求未确认；若粘贴无效，按 Ctrl+G 后重新拖选，用终端复制（Mac：Cmd+C）。".into(),
        Msg::ClipboardRemote => "远程会话读不到你电脑的剪贴板：文字用终端的粘贴，图片先上传，再 /paste <路径>".into(),
        Msg::CopyHandedOver => "已发送复制请求，请粘贴确认。".into(),
        Msg::CopyCouldNotStart => "复制未开始，请稍后重试。".into(),
        Msg::CopyLocalUnavailable => "无法确认复制成功。Ubuntu Wayland 下请安装 wl-clipboard（sudo apt install wl-clipboard）后重试；也可按 Ctrl+G 释放鼠标，使用终端复制。".into(),
        Msg::PersonaBuiltin => "Persona：内置".into(),
        Msg::PersonaConfig => "Persona：模型/provider 配置".into(),
        Msg::PersonaExplicit => "Persona：启动时指定".into(),
        Msg::PersonaHost => "Persona：自定义".into(),
        Msg::PersonaAppended => "追加指令：有".into(),
        Msg::PersonaNotAppended => "追加指令：无".into(),
        Msg::HooksExit => "退出码：".into(),
        Msg::HooksIncomplete => "测试超时或脚本无法启动".into(),
        Msg::HooksTitle => "Hooks 配置".into(),
        Msg::HooksNote => "当前磁盘配置；编辑后需重新加载。测试使用模拟载荷，实际执行脚本，最多等待 30 秒。".into(),
        Msg::HooksTest => "实际执行脚本测试（最多 30 秒）".into(),
        Msg::HooksPaths => "配置路径、解析诊断与插件信任状态".into(),
        Msg::HooksBack => "返回 Hooks 列表".into(),
        Msg::HooksChanged => "会话已切换，请重新打开 /hooks。".into(),
        Msg::FollowUpAbout => "一次性后续任务：set <prompt> / new <JSON> / show / clear / history [id]".into(),
        Msg::FollowUpNew { id, spec } => format!("新会话后续任务 {id}（原任务正常结束后启动）：\n{spec}").into(),
        Msg::FollowUpPending { prompt } => format!("当前或下一任务正常结束后执行一次：\n{prompt}").into(),
        Msg::FollowUpNone => "尚未登记后续任务。".into(),
        Msg::FollowUpLeadOnly => "请返回主会话管理后续任务。".into(),
        Msg::FollowUpCleared => "已撤销待执行的后续任务。".into(),
        Msg::PromptRetracted => "已撤回，可修改后重发".into(),
        Msg::PersonaUnavailable => "这里不能查看正在使用的 persona。".into(),
        Msg::PersonaAppendUnknown => "追加指令：未知".into(),
        Msg::ContextNoPrompt => "这里没有可显示的系统提示词。".into(),
        Msg::ComposerSuggested { text } => text.to_string().into(),
        Msg::ComposerContinueInterrupted => "继续上次没做完的任务".into(),
        Msg::ComposerContinueTodo { title } => format!("接着做完「{title}」").into(),
        Msg::ComposerPlaceholder => "使用 AtomCode 开始工作".into(),
        Msg::WaitsForTheTurn { command } => {
            format!("正在回复，/{command} 要等这一轮结束再用；按 Esc 可以先停下这一轮").into()
        }
        Msg::CompactAfterTurn => "这一轮结束后就压缩".into(),
        Msg::EffortPending { previous, effort, next_turn } => if next_turn {
            format!("思考强度 {previous} → {effort}，从下回合起生效").into()
        } else {
            format!("思考强度 {previous} → {effort}，从下一次模型请求起生效").into()
        },
        Msg::ModelNextTurn { model } => format!("本回合仍用 {model}，下回合生效（Esc 可立即切换）").into(),
        Msg::RuntimeCancellationPending => "正在停止上一轮，停止完成后可重试".into(),
        Msg::RuntimeBusy => "正在忙（回复、压缩或重新装配进行中），稍后再试".into(),
        Msg::EffortNotForThisModel { wanted, levels } => {
            format!("当前模型不支持 {wanted}；它支持：{levels}, default（或 auto）").into()
        }
        Msg::ClipboardImageUnsupportedHere => "当前系统上读不到系统剪贴板（文字和图片都读不到）。粘贴文字：在输入框里右键或长按，选「粘贴」；添加图片：存成文件后用 /paste <图片路径>，或直接在输入框里写它的绝对路径".into(),
        Msg::CmdAboutChangelog => "查看各版本的更新内容".into(),
        Msg::ChangelogPickerTitle => "选一个版本查看更新内容".into(),
        Msg::ChangelogNewTag => "新".into(),
        Msg::ChangelogOverviewTab => "概览".into(),
        Msg::ChangelogIssuesTab { count } => format!("Issues ({count})").into(),
        Msg::ChangelogThisBuild => "当前版本".into(),
        Msg::ChangelogNoSuchRelease { asked } => {
            format!("没有 {asked} 的更新说明。输入 /changelog 从列表里选。").into()
        }
        Msg::ChangelogEmpty => "这个构建没有附带更新说明。".into(),
        Msg::TranscriptInitAcknowledgement => "正在读这个仓库，准备写它的说明文件。".into(),
        Msg::TranscriptWorklogAcknowledgement => "把那天的工作复盘放进对话了。".into(),
        Msg::TranscriptSkillsStarted { names } => format!("按 {names} 开始").into(),
        Msg::WhatsNewNotice {
            from,
            to,
            releases,
            highlights,
            more,
        } => {
            let highlights = highlights.join("、");
            let more = if more { " 等" } else { "" };
            match from {
                Some(from) if releases > 1 => format!(
                    "已从 {from} 更新到 {to}（{releases} 个版本）：{highlights}{more}。输入 /changelog 查看完整更新说明"
                ),
                _ => format!("已更新到 {to}：{highlights}{more}。输入 /changelog 查看完整更新说明"),
            }
            .into()
        }
        Msg::FileTooBigToPaste { path, size, cap } => format!(
            "{path} 有 {size}，粘不进来（上限 {cap}）。编辑区里的东西每一轮都要重发；             让模型自己去读这个文件，它只会读要用的那几行。"
        )
        .into(),

        Msg::CmdAboutImport => "查看其他 AI 编码 Agent 留下的资产".into(),
        Msg::NoMigrationPort => "迁移服务不可用".into(),
        Msg::MigrationReportTitle => "其他 Agent 留下的资产".into(),
        Msg::MigrationNoAssets => "这个来源没有资产".into(),
        Msg::MigrationSourceUnavailable => "当前项目没有这个 Agent 的可报告资产。".into(),
        Msg::MigrationPickSource => "要看哪个 Agent 的资产？".into(),
        Msg::MigrationAssetsCount => "项资产".into(),
        Msg::MigrationSummaryLine { source, count } => {
            format!("{source}：{count} 项资产").into()
        }

        // ── reasoning thrown away ──
        Msg::ReasoningDiscarded => "[推理复读，此次推理已丢弃]".into(),
}
}

/// `团队 · 2 名成员 · 1 个后台任务`, leaving out a count that is zero.
fn team_zh(count: usize, background: usize) -> String {
    let mut parts = vec!["团队".to_string()];
    if count > 0 {
        parts.push(format!("{count} 名成员"));
    }
    if background > 0 {
        parts.push(format!("{background} 个后台任务"));
    }
    parts.join(" · ")
}
