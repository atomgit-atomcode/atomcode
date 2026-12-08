# 方案设计

## 资源快照（#1789 方案 A）

- `SessionContextHook` 新增 `resources: OnceLock<Option<String>>`，在 `env_block()` 首次渲染时探测一次并缓存。
- 探测使用 `sysinfo`（已在依赖树中，`session` feature 增加 `dep:sysinfo` 与 `disk` 子特性）：
  - CPU：`System::refresh_cpu_list(CpuRefreshKind::everything())` 后取 `cpus().len()`。
  - 内存：优先 `System::cgroup_limits()`（Linux 容器/CI 的 cgroup 上限），否则宿主 `total_memory` / `available_memory`。
  - 磁盘：`Disks::new_with_refreshed_list()`，取与工作目录共享最长挂载前缀的磁盘的 `available_space()`；无磁盘信息则省略该字段。
- 渲染与探测分离为纯函数 `format_machine_resources(...)`，便于单测。
- 说明性文案标注“session-start snapshot”，并提示按核数/内存/磁盘规模选择命令。

## Bash 工具描述

- 在静态 `shell_tool_description` base 段追加一句：会话上下文已报告本机 CPU/内存/磁盘，避免在资源受限主机上跑全 workspace 构建/测试或高并行命令。

## B4 零分配标注（#1874）

- `annotate_diff_line_numbers` 的 `+`/`-`/context 三个分支由 `out.push_str(&format!("{n}: {line}\n"))` 改为 `write!(out, "{n}: ")` + `push_str(line)` + `push('\n')`。
- 输出字节不变，仅去掉每行的临时 `String` 分配。

## 失败与降级

- `sysinfo` 探测失败/空缺：省略对应行，不阻塞会话启动。
- 无磁盘信息：只输出 CPU 与内存。