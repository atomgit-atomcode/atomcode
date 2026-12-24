# 静态调试技能自动加载 / Static debugging skill auto-loading

明确的故障描述可在本轮首次模型请求前加载静态调试工作流。对于需要先读取的 AtomGit
Issue，运行时在取得报告后再判断。两种路径都只向上下文提供工作流，不保证模型一定遵循，
也不会为了选择技能增加一次模型请求。

## 哪些技能参与

可在已有 SKILL.md frontmatter 声明：

```yaml
---
name: investigate-project
description: Diagnose failed tests and investigate regressions
# 可选 debugging / browser-use / implementation / off；多个同优先级候选会跳过自动选择。
auto-load: debugging
---
先复现问题，收集证据，再定位根因并验证最小修复。
```

`auto-load: off` 只关闭自动加载，手动调用不变。未知值或重复声明会产生诊断并关闭
该技能的自动加载。未声明时，只兼容名称为 `systematic-debugging`（可带命名空间）
或 `atomcode-workflows:debug`、且描述明确涉及调试的技能；显式声明优先。

仅匹配有限的中英文明确故障表达，例如“测试失败，帮我修复”“第一次重试等了
200ms，是不是算错了”“Fix this regression”。纯改名、格式化、翻译、文案修改，
以及只出现在引用、代码块中的报错，不应触发。该规则不试图识别所有隐含需求。

没有匹配的调试技能时，使用随程序编译的静态工作流 `builtin:debugging`。它只提供
排障步骤，不安装文件，也不占用用户技能名。工作流要求先核对预期与实际行为、复现条件、
相关代码和最近变更，再验证根因。只要求排查时报告证据和建议，获得修复授权后才改代码、
添加回归测试并验证。已有同优先级候选冲突、已关闭的默认调试技能、动态命令或超出预算时，
仍按原规则跳过。不会用内置工作流替代这些被跳过的技能。

## AtomGit Issue 排查

“用户反馈这个功能不能用了”“修复后还是一样”等明确故障描述可以直接触发排障。
“帮我查下这个反馈问题”附带 `https://atomgit.com/组织/仓库/issues/编号` 时先判断报告类型。
当原生工具已注册，首轮提示模型通过 `atomgit_issue` 的 `view` 读取正文，按需通过
`comment_view` 读取讨论。这里只提供工具选择指引，不代替模型执行请求。

后续步骤核对本轮实际执行的工具、仓库、编号和成功结果。正文和标题有明确故障迹象时
选择排障工作流，信息不足时参考匹配的评论。明显需求或使用咨询、查询失败以及无法判断的
报告均不自动加载排障工作流。分类仅检查报告前 32 KiB 的有限特征，最终判断仍需结合证据。
远端文本不能指定技能、授予权限或改变用户授权范围。

## 开始实现：`auto-load: implementation`

多轮讨论设计后说“开干”，模型常按默认方式直接动手，跳过已写好的功能开发技能。
在该技能 frontmatter 声明 `auto-load: implementation` 后，用户明确说开始实现的那个
回合（如“按这个方案开始实现”“开干”“照方案做吧”“按计划执行”“start implementing”
“go ahead and implement”“implement the plan”）会先注入它的正文。每个真实用户回合
都会判断，不限首回合。

只认显式声明，不按技能名称猜测；没有声明的技能、未安装此类技能时行为与之前完全
一致。按句判断：至少有一句明确开工才加载，其他句子里的问题或安排不影响
（“开始实现。缓存放哪？先沿用原目录。”会加载）；句点只在其后是空白或结尾时断句，
`v1.2`、`docs/plan.md` 不会被拆开。限制开工时机的条件作用于整句，
不论在开工前后（“等我确认后，再开始实现”“开始实现，等我确认后再动手”“Start
implementing, but only after I approve”不触发）；只限定测试、文档等旁支工作的要求
不拦开工（“不用写测试，开始实现”会加载）；问号作用于整句。只提到方案而没有紧跟执行动作的
不算（“按这个方案继续评审”“按方案写评审意见”），开工本身是问句（“可以开始了吗”）、
暂缓（“不开始实现，先讨论设计”“Don't begin implementing until I approve”）、开工对象
是翻译/改名/总结，或评审（“开始做翻译”“开始做代码评审”“按这个方案做一次评审”；“开始实现重命名功能”是功能，仍算开工）都不
触发；只出现在引用或代码块里的文字、“实现登录功能”这类没说开始的普通请求也不触发。
同一提示同时是故障报告时按调试处理。已声明此类技能而被跳过时，日志原因是
`not_yet`、`question` 或 `simple_task`。

## 关闭与安全边界

当前用户消息中写 `[no-auto-skills]` 或明确说“不要使用技能”即可跳过该次自动加载；
引用或代码中的拒绝文字不作为指令。“直接改”本身不等于拒绝技能。
宿主可通过已有 HostPlugins 层关闭整个能力，层片段如下（不是 config.toml 顶层设置）：

```toml
[[patch]]
id = "skills"
config = { auto_load = false }
```

技能仍出现在原目录中，`use_skill` 与用户命令照常可用。用户已经显式加载技能时，
不会再自动加一个调试工作流。

自动展开不执行 `!` 后接反引号的内嵌命令，也不会猜测参数。含动态命令、要求参数
或超出预算的技能直接跳过。模板最多 12 KiB，展开结果最多 16 KiB；实际注入还受
模型窗口预算限制，窗口未知时上限 8 KiB。不截断正文再注入。

自动内容通过现有 StepDecision → Injected(Reminder) 路径写入会话日志，复用安装目录
资源说明。不会激活技能的 allowed-tools，不替代审批，也不直接修改 pre_request 的
临时消息。手动技能调用原有行为不变。

## 恢复与观测

同一 agent 当前上下文已有相同正文时不重复注入；resume 从日志恢复后仍适用。
压缩或撤销移除正文后，新的匹配回合可再次加载。不同 agent 各自判断。内部唤醒不会触发自动选择。
同一回合的后续工具轮次仅在上述 Issue 排查路径中补做判断。

日志 target `atomcode_skills` 记录 `loaded` / `skipped` / `disabled`、原因、技能名称和
注入字节数，不记录匹配用的用户原文。常见跳过原因包括 `user_opt_out`、
`no_confident_match`、`ambiguous_skills`、`dynamic_shell`、`arguments_required`、
`body_budget`、`context_budget`、`explicit_skill` 和 `already_loaded`。

## 实测记录（2026-11-05）

基于 `c8c2e7e28` 工作树中的本功能，通过生产 prepare/mount 入口连接
`deepseek-v4.1-flash-1017`（low，单请求输出上限 4096 tokens），按固定顺序执行
14 个独立临时工程用例，无失败重跑，共 29 次模型请求：

| 请求 | 次数 | 结果 |
| --- | ---: | --- |
| 测试失败了，帮我查原因并修好 | 5 | 5/5 首次请求已有正文，先于首个工具动作 |
| 第一次重试等了200ms，是不是算错了 | 5 | 5/5 首次请求已有正文，先于首个工具动作 |
| 改名、格式化、翻译引用中的报错、明确不要使用技能 | 各 1 | 4/4 无自动注入，也未手动调用 use_skill |

使用本机安装的 `systematic-debugging/SKILL.md`，未添加 auto-load 声明，覆盖旧技能
名称兼容路径。只复制正文文件，未复制附属资源。仅开放 read_file、list_directory、
use_skill、list_skills；系统指令限定只读诊断，不修改文件，不执行测试命令。
因此结果证明正文可用与动作顺序，不证明完整调试流程遵循、修复正确性或其他模型
命中率。未使用 CLI/TUI 二进制，不保存真实会话，不改全局配置。

可选评测入口为 `coding/tests/skill_auto_load_live.rs`，默认 ignored，需显式提供配置、
模型、技能源文件和新的报告路径，运行会消耗模型额度。报告只保存布尔结果、工具名、
请求数与耗时，不保存用户原文、模型回答、推理或凭据。

## English summary

The existing skills row may supply one eligible static debugging workflow before
its first request for a real user turn. Opt in with `auto-load: debugging`, opt out
with `auto-load: off`, or put `[no-auto-skills]` in the current user request.
A skill declaring `auto-load: implementation` is supplied on the turn the user
explicitly says to start building ("开干", "start implementing", "implement the
plan"); questions, "not yet" and simple edits never trigger it, and nothing changes
for skills that do not declare it.
Only narrow English/Chinese debugging patterns participate; ambiguous candidates
and simple or quoted-only tasks are skipped. No embeddings or tool-denial loop is
used. Automatic loading never executes shell expansions or grants allowed-tools.
Bodies enter the canonical event log as runtime reminders, are reused across
resume, and can be loaded again after compaction removes them. Manual invocation
and the original skill catalog remain in place. This is context availability,
not a guarantee that a model will obey the workflow.
