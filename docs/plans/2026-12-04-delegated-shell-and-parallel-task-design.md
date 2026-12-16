# 委派子 agent:真正并行,以及为什么不给 shell

状态:已定 · 2026-12-04 · 基线 `release/v5.3.0` @ d6a7da781

## 1. 背景

批量逐项任务(例:为 Top100 仓库逐个加集成,会话 `0d006d16`)全压在一个主会话里:7.2 小时、1545 轮、上下文常驻 25–40 万 token,每轮延迟随之从 ~6s 升到 ~9.6s。按工具输出量统计,**75% 来自读代码**(bash 里的 grep/sed/cat + read_file),git/gh 8%、构建 2%。

## 2. 发现

1. **同一轮的多个 `task` 是串行的。** `TaskTool` 没覆盖 `parallel_safe`,默认取 `read_only_hint() = false`,`tool-exec-parallel` 让它独占写锁。真实会话里同批三个 `task` 的开始时刻是 0s / 252s / 648s;`max_concurrent = 3` 的信号量从未起作用。ADR 0023「有意不要」一节写的是「同一步里多个 `task` 调用本就并行」—— 实现与决策不符。
2. **子 agent 没有 shell,这是有意的。** ADR 0023「落地时的补充」(2026-09-17):成员与 `task` 子 agent 永远没有 `bash`、`team`、`task`,由 `delegation-bounds` 硬拒(`harness/src/plugins/policy.rs` `NEVER_DELEGATED`)。理由:委派 agent 替 lead 行事、无人盯着它调工具;auto / 绕过模式下「询问」等于替人说是,lead 的「总是允许」还会盖到成员。旧产品的带 bash worker 子 agent 在迁移时被有意去掉;ADR 还要求:将来给委派 agent 任何会提交策略干预的能力前,先补「被策略拦下的委派结果扣住」。

其它实现(opencode / oh-my-pi / codex)都给通用子 agent shell、沿用父级审批。atomcode 的取舍不同,而且是有文档的取舍;本次不改。

## 3. 决定

- **修正并行**:`TaskTool::parallel_safe` 在子 agent 只读时为 `true`。只读委派之间不改任何东西,与并行 grep 同理;有副作用的调用仍取写锁,不与之重叠。并发上限仍是 `max_concurrent`。判据:`harness/tests/subagent.rs::read_only_subagents_delegated_together_run_together`。
- **不给委派 agent shell**,遵守 ADR 0023。批量任务的推荐形态是混合:主会话负责克隆、构建、提交;读代码、定位接入点交给并行的只读 `task`,子 agent 返回精确的改动方案(文件、位置、内容),主会话照方案改。

若将来要重议(修订 ADR 0023),至少需要回答:先补「被策略拦下的委派结果扣住」;auto 模式下委派 bash 是否强制问人(强制则批量自动化失去意义,不强制则接受 ADR 拒绝的风险);写入 scope 必填且工作区外硬拒。

## 4. 实验:混合委派是否值得

- 任务:从 Top100 里取已完成过的仓库,临时克隆,只做本地修改 + 本地提交,不推送、不开 PR。
- A = 现状,主会话串行处理;B = 每个仓库一个只读 `task` 调研(≤3 并发),主会话执行。
- 两组同模型、同提示词骨架,先各跑一次做试点,结论明确再扩大。
- 指标:墙钟、主会话轮次、主会话峰值/中位上下文、输入 token(含子 agent)、产出(构建/测试是否通过、人工抽查)、子 agent 方案被采纳的比例。
