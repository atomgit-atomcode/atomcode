# crossterm 0.29.0：终端颜色与图片能力响应补丁

上游：https://github.com/crossterm-rs/crossterm

基线提交：`36d95b26a26e64b0f8c12edfe11f410a6d56a812`（0.29.0）。
许可证保留在 `LICENSE`。根 workspace 的 `[patch.crates-io]` 固定使用此源码，
不依赖开发机 Cargo 缓存。没有改变公共 `Event` 枚举。

## 补丁范围

- `src/event.rs`：Unix `query_terminal_colors(Duration)`，在正常事件读取器的锁下查询
  OSC 10、11 和 OSC 4 的 0–15 号颜色；必须在 raw mode 下、启动 EventStream 前调用。
- `src/event/read.rs`：查询时保留真实输入顺序；没有颜色查询接收的回复直接消费，
  不作为键盘事件，也不积压在跳过事件队列。查询等待结束不清除解析器状态。
- `src/event/source/unix.rs`：两个 Unix 后端共用增量解析器，识别 BEL/ST 结束的
  `rgb:` 和 `#RRGGBB` 颜色回复。括号粘贴中的内容保持字面文本。缺少 `ESC[201~`
  结束标记的括号粘贴在 1s 空闲后把已收到的非空文本作为一次粘贴交出，避免此后所有
  按键、鼠标与 Ctrl+C 字节被永久吞入该序列；只有起始标记、没有正文时不派发空粘贴。
  「空闲」指后端轮询后 tty 确实无数据（`Parser::idle`），期限已过但已在 tty 里的
  数据先读入，不按旧期限截断；粘贴自开始起最长 5s，持续有字节（用户在卡住时连续
  按键）也到点结束。
- `src/event/source/unix/{mio,tty}.rs`：解析器期限参与轮询；每次读取后重新等待
  readiness，避免 blocking tty 上孤立 ESC 导致第二次 read 永久阻塞。
  mio 后端重新注册 readiness，保留超过单次缓冲容量的输入。轮询无数据时调用
  `Parser::idle`。

TUI 不直接读取 stdin。Unix 启动查询的总期限仍为 200ms。远程、复用终端和只在绘制前
读取一次能力的同步界面保留完整等待。主界面在本地终端上若
65ms 内未收到回复，也没有正在接收的 OSC/APC，先用回退色板显示首帧。
此后同一输入解析器在正常读取按键时收集原期限内的颜色和 Kitty 回复，界面到期后
按需重绘一次。没有第二次查询或额外的读取线程。诊断报告只展示返回时已知的能力，
关闭报告就停止收集。原有查询 API 和 Windows 颜色获取路径不变。

## Kitty 图片能力探测

Unix 的 `query_terminal_capabilities` 可以在颜色查询前发送一次 Kitty 直接传输查询
（`a=q`，1×1 RGB，不显示也不保存图片）。两种查询共用读取器和同一截止时间。
只有以 ST 结束且 ID 为 53101 的 `OK` 回复才确认支持图片。拒绝、超时或未发起
查询均返回 false。原 `query_terminal_colors` 接口保持仅查询颜色的行为。

两个后端共用解析器。Kitty APC（`ESC _ G`）沿用 OSC 的缓冲上限和损坏恢复策略，
非本次查询的 ID 和迟到回复不会作为按键派发。括号粘贴内保持原文，单独的
Alt+下划线使用 30ms 前缀等待。Alt+下划线紧接 G 与 APC 前缀有歧义。

## 兼容与恢复边界

传统 ESC 编码与 Alt 按键存在歧义：单独 ESC / Alt+] 使用 30ms 前缀等待。
数字开头的 OSC 控制字符串整体消费，只有有效的 OSC 10/11/4 生成内部颜色事件。
无效或未知 OSC 不转为按键。OSC 缓冲上限 256 字节，超长部分丢弃到终止符；
新转义序列可结束损坏的 OSC。没有新字节的 OSC 在 1s 后恢复正常解析，
因此跨越该恢复期限的异常慢后缀不保证仍被识别为响应。
不同颜色查询没有协议级请求 ID，不支持并发查询或精确区分极迟的上一轮回复。

## 验证

默认后端及 `use-dev-tty` 后端均应运行依赖自身的 lib 测试；
`libc` / 默认 rustix 描述符实现都应编译并测试。新增测试覆盖逐字节分包、
查询超时后完整/半截回复、真实 Unix 输入源、blocking 描述符上的 Esc、
超过 1024 字节的输入、普通键顺序、字面粘贴以及过期响应不积压。
这些 UnixStream 测试经过真实系统轮询和读取，不等于真实终端模拟器的 PTY 验证。
另运行 atomcode-tui 测试及 `bash gates/compile.sh` 验证依赖消费者。

后续应将补丁提交上游；仅当上游版本通过相同回归判据后移除此目录和根 patch。
