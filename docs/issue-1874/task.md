# 任务拆解

- [x] `atomcode-capabilities`：`session` feature 引入 `sysinfo`（含 `disk`），探测 CPU/内存/磁盘。
- [x] `SessionContextHook::env_block` 注入机器资源快照（`OnceLock` 冻结）。
- [x] `format_machine_resources` 纯函数 + 单测（含磁盘/无磁盘两种）。
- [x] `bash` 工具描述补充资源规模指引。
- [x] `atomcode-review/src/diff.rs`：标注路径去逐行 `format!` 分配（#1874 B4）。
- [ ] #1789 方案 B/C/D（硬限制/监控/高风险标记）——后续单跟进。
- [ ] #1874 D1 / B1–B3 / B5–B7 / C-SM——待 PR #1266 合入后分层实施。