# 多开时的内存与线程占用

## 背景

一个人同时开好几个 AtomCode 终端窗口时，电脑变卡。要回答两件事：**钱花在哪**，
以及**改哪一层能省**。

本文记的是 2026-11-28 在本机（24 核 / 32GB）实测到的数字，以及据此定的方案。
数字后面都写了怎么量的；没有量的推断一律标明是推断。

## 实测：钱花在哪

本机当时开着 8 个 `atomcode.exe`（全是 TUI，其中 2 个是 `resume <id>`）：

| PID | 工作集 | 私有内存 | 线程 | CPU 累计 |
|---|---|---|---|---|
| 39040 | 272 MB | 367 MB | 34 | 816 s |
| 42508 | 228 MB | 304 MB | 30 | 274 s |
| 25840 | 216 MB | 390 MB | 34 | 88 s |
| 32720 | 206 MB | 462 MB | 30 | 480 s |
| 15900 | 118 MB | 197 MB | 31 | 279 s |
| 22072 | 83 MB | 177 MB | 29 | 190 s |
| 31824 | 49 MB | 279 MB | 29 | 608 s |
| 13960 | 24 MB | 45 MB | 26 | 0.1 s |

合计 **1.2 GB 工作集 / 2.2 GB 私有内存**。

### 两条不同的账

**线程账（性能的那一半）。** 每个实例 26–34 线程。tokio 的多线程运行时
worker 数默认等于核数（`crates/atomcode-cli/src/main.rs:1269` 的
`new_multi_thread()` 没给 `worker_threads`），24 核 → 24 个 worker，再加主线程
与一堆 IO 线程，正好落在 26–34 这个区间。

8 个实例 = **192 个可运行线程压 24 核**。这是「电脑性能下降」的直接机制：
不是内存不够，是调度争抢 + 每个 worker 的 8 MB 栈（`thread_stack_size(8MB)`）
让 192 个线程的栈驻留量翻上去。

**内存账（RSS 那一半）。** 关键对比是 **13960（刚启动，CPU 0.1s）只有 45 MB
私有内存 / 26 线程**，而 39040（跑了 855s）涨到 **361 MB / 33 线程**。

所以进程基线很轻（45 MB），**跑久了会涨 300 MB 左右**。这部分不是线程栈
（24×8MB=192MB 只是上限，且没被 touch），而是会话跑久后累积的状态：

- TUI 侧 `SessionView.events: Vec<LoggedEvent>`（`crates/atomcode-tui/src/plugin.rs:269`）
  只 push、不裁剪；`client.events()` 每次调用都**全量 clone** 一份
  （`plugin.rs:347`），而它在 `/todo`、`/copy`、`/save`、`/transcript`、
  撤回判定等路径上都被调用。
- 会话日志本身不小：最大的一个 `.events` 文件 5.9 MB / 5805 行，单行最大
  115 KB（工具输出）。全部会话目录 715 MB / 76 个项目桶 / 247 个会话。

**结论：两条账要分开治。** 线程数治「卡」，累积状态治「涨」。共享 daemon
能省掉前者的进程基线和后者的**共享**部分（catalog 缓存、provider 客户端、
配置），但**省不掉每个会话自己的历史**——那份数据照样要在内存里。

### 已经排除的嫌疑

- **LSP 不是主因**：`LspConfig::default()` 的 `enabled=false`
  （`crates/atomcode-config/src/config/mod.rs:2358`），默认不启动 rust-analyzer /
  gopls。除非用户的 `config.toml` 里开了。
- **文件索引有上界**：`MAX_INDEX_ENTRIES = 50_000`
  （`crates/atomcode-capabilities/src/file_index.rs:50`），且只在第一次
  `@` 提及时惰性构建，不是启动即加载。
- **代码索引是惰性的**：`CodeIndex::get()` 要第一次调用才 `build_graph`。
- **catalog 有缓存**：`scan_catalog_cached` 按目录指纹自失效
  （`crates/atomcode-capabilities/src/session/manager.rs:4625`），但**缓存是
  进程内的** —— 8 个进程各存一份 247 条目的目录。

## 现状：为什么「多开共享 daemon」不是小改动

用户选了「做多实例共享 daemon」+「自动按实例数/环境变量调 worker」，
场景是「多个终端窗口开不同项目」。

### 好消息：契约已经能过线

- `HostCommand` / `HostReply` / `HostEvent` 全部 `Serialize + Deserialize`
  （`crates/atomcode-host-api/src/lib.rs:49,497,1426`）。
- `AgentCommand` / `AgentEvent` 同样如此，注释明写「Serializable so it crosses
  process/network boundaries (web/daemon)」
  （`crates/atomcode-kernel/src/event.rs:162,354`）。
- `AgentEvent::Request` / `AgentCommand::Respond` 这一对就是为跨进程设计的
  （`event.rs:355`：replaces any in-process oneshot）。

所以「TUI 隔着进程跟 agent 说话」这件事，**词汇已经齐了**，不需要新协议。

### 坏消息：runtime 是每进程一个，不是每会话一个

- `LiveHub` 是**全局单例**，`HubState.binding` 是 `Option<BoundRuntime>`
  ——**单数**（`crates/atomcode-daemon/src/live_hub.rs:191`）。
  `tui_share.rs` 的注释写得很直白：「hub 一次只绑一个 runtime」。
- daemon 的 `/chat` 路径**每个请求都新建一个 runtime**
  （`crates/atomcode-daemon/src/live_api.rs:557`
  的 `start_native_runtime_with_session`）——它是**无状态**的，不是共享的。
- `RuntimeControl`（TUI 的宿主实现）住在 `crates/atomcode-cli/src/host.rs`，
  1112 行的 `call` 实现里有 8 处 cli 内部耦合
  （`crate::browser_cmd` 5 处、`crate::tui_settings` 2 处、
  `crate::tui_share` 1 处）。它**不在 daemon 里**，而 daemon 依赖方向上
  不可能反过来依赖 cli。

### 分层门划的边界

`gates/layers.sh` 的硬约束：

- `atomcode-tui` 不得依赖 `atomcode-coding` / `atomcode`（UI 不认 Host、不认 Product）
- `atomcode-coding` 不得依赖 `atomcode-host-api`（Product 不认前端、不认宿主）
- `atomcode-host-api` 只许依赖 `atomcode-kernel`（契约零实现）
- `cli` / `daemon` 可以依赖一切

**所以共享 daemon 的实现边界被门划死了**：`HostControl` 的实现要能在 daemon
里被 TUI 用，就不能放在 `atomcode-coding`（那是 Product）。而 TUI 又不能直接
依赖 daemon。所以要么：

- **(A)** 把宿主实现下沉到 `atomcode-host-api` 的**实现 crate**（新 crate），
  cli 与 daemon 都依赖它；
- **(B)** daemon 暴露 HTTP/WS 端点，TUI 通过 `HostControl` 的**远程实现**
  代理过去 ——这个实现放 `atomcode-tui` 里（它已依赖 `host-api`，不违反门）。

**(B) 更符合既有决策**：`docs/adr/0022-tui-and-agent-in-separate-apps.md`
标题就是「tui 与 agent 分两个 App」，§3 明确「UI App 持有 surface、面板、
命令、布局；agent 的 App 归宿主」。TUI 通过 `HostConnection` 拿句柄，
而 `HostConnection` 的三个通道（`commands` / `events` / `control`）现在都是
进程内 channel ——**(B) 就是把这三个 channel 换成跨进程的**。

## 决策

分两片落地，**先做便宜且独立的那片**。

### 第一片：worker 数按实例数/环境变量自动收缩（先做）

**状态 owner**：worker 数由**启动时**决定（tokio 运行时建好就不改了）。
所以判据在进程启动那一刻算一次。

**目标边界**：只改 `crates/atomcode-cli/src/main.rs` 的 tokio 运行时构建，
不动 runtime 生命周期、不动协议、不动持久化。

**规则**：

1. `ATOMCODE_WORKER_THREADS=<n>` 环境变量显式指定 → 用它（上限 `n`）。
2. 否则**数一数本机正在跑的 atomcode 实例数** `k`（用 `sysinfo`，
   cli 已依赖它），worker 数 = `clamp(ceil(cores / k), MIN, cores)`。
3. `k = 1`（只开一个）→ worker 数 = cores，**与今天完全一样**，单开用户
   不受任何影响。
4. `MIN = 2`（tokio 至少要 2 个 worker 才有意义）。

**为什么按 `cores / k` 而不是固定值**：单实例时并行跑工具是真实需求
（一个回合里好几个 bash 同时跑），砍到 4 会让单开变慢。而多开时每个实例
实际上只跑一个回合，8 个实例 × 24 worker 是纯粹的浪费。按实例数分摊，
两个场景都对。

**失败语义**：数不出实例数（`sysinfo` 拿不到权限、或者算出来是 0）→
**退回 `cores`**（即今天的行为）。宁可多占线程，也不能因为一个环境变量
或一次探测失败就让程序跑不起来。

**兼容性**：不改默认行为（第 3 条保证了单开时逐位一致）。不新增依赖
（`sysinfo` 已在 cli 的依赖里）。

### 第二片：TUI 读会话事实改为借用（已交付）

`client.events()` 与 `root_events()` 每次调用都把整段对话深拷一份：每条消息、
每段工具输出、每个字节。实测一个跑久了的会话的日志是 5.9MB / 5805 行，单条
工具输出最大 115KB —— 一次调用就是几 MB 的新分配。

问询路径更糟：`batch_for` 读屏幕的事实、`call_asking` 读 lead 的事实，屏幕显示
lead 时这两份是同一段对话，于是同一次提问把同样的数据拷了两遍。

改成借用：`AgentClient` 添 `with_events` / `with_root_events` /
`with_screen_and_root_events`，在锁内借出切片，读在原地发生，一个字节都不
拷。第三个是给问询路径用的——一次拿屏幕的与 lead 的，问询要的那份相同数据
只借一次。

`/copy` 的剪贴板写入是终端 I/O，不该在持 client 锁时做，所以拆成两段：锁内
只算出要拷的文本（`copy_text`），锁外再写剪贴板。

于是 `root_events()` 的生产调用点全没了，删掉。

提交：`b8b34291e`。判据：`cargo nextest run -p atomcode-tui` —— 2058 项全绿。

### 第三片：daemon 侧按会话分片（已交付）

`LiveViewHub` 持有**一个** runtime 的视图：绑定、快照、待答请求、事件流。多个
会话各要一份，所以给每个会话一个 hub，再加一张路由表说清每个请求是关于哪个
会话的。

**为什么不把 hub 改成「一个 hub 多个绑定」**：hub 的每个方法都在说「那个」
绑定——binding / submit / respond / cancel。改成按 session id 寻址要动每一个
方法，而多数方法只是多一个调用方本来就知道的参数。一个会话一个 hub 让
`LiveViewHub` 保持原样，路由集中在一处。

请求怎么找到自己的会话，三种形状依次判断：

1. 点名了会话的（`/live/message?session_id=…`、`import_patch`）→ 那个会话的 hub；
2. 带绑定的（事件泵发 runtime 的事件、换 provider）→ 该绑定所属的 hub；
3. 两者都没有的（`/live/stop`、`/live/cancel`）→ **当前**会话。这些端点一直就是
   「停掉这个 daemon 正在跑的回合」，只有一个会话时没有歧义。

「当前」是默认而不是第二个 owner：它随点名的请求改变，那个会话的 runtime 走
掉时就没了。不是当前的会话仍保有自己的 hub、runtime 与待答请求——所以另一个
项目上的第二个窗口不会打扰第一个。

runtime 换会话时仍留在同一个 hub 里（hub 的绑定改成新会话），所以注册表要把
新会话指到那个 hub。

**一处必须记住的教训**：按 session id 路由的东西，session id 变了就得重新指。
`install_live_view` 换视图时会改写 binding 的 `session_id`，注册表若还指着旧
会话，新 binding 的每个事件都会被当作 `Unbound` 拒掉（`tui_bg` 坏了 7 项）。
所以注册表的接口是 `attach_replacing`（连同「当前」要不要跟着换），不是
`attach`。

提交：`ed5ce7d26`（实现）+ `6ae54bf0d`（判据）+ `aee143e51`（回归修正）。

## 第四片：TUI 客户端连 daemon（下一个 PR）

### TUI 零改动

`HostConnection` 就是宿主与前端之间的契约（`host-api/src/lib.rs:1685`）：三个
通道——`commands`（`AgentCommand`）、`events`（`AgentEvent`）、`control`
（`Arc<dyn HostControl>`）。TUI 只说 `HostControl`，不直接消费
`CodingRuntimeEvent`（`atomcode-tui/src` 里搜不到它）。

所以**远程实现在宿主侧**（cli），产出一个通道是远程的 `HostConnection`；
TUI 那一行都不用改。这与 ADR 0022「tui 与 agent 分两个 App」一致：屏幕要的
只是契约。

### wire：两条下行、两条上行

词汇**不用新造**——`AgentCommand` 与 `AgentEvent` 都是
`Serialize + Deserialize`，注释明写为跨进程设计（`kernel/src/event.rs:162,354`）；
`HostCommand` / `HostReply` / `HostEvent` 同样（`host-api/src/lib.rs:49,497,1426`）。

| 方向 | 载什么 | 怎么走 |
|---|---|---|
| 下行 | `CodingRuntimeEvent`（产品级 richer 事件） | SSE |
| 下行 | `HostEvent` | SSE（可与上行合并成一条） |
| 上行 | `AgentCommand` | POST（fire-and-forget） |
| 上行 | `HostCommand` → `HostReply` | POST（请求/应答） |

**为什么下行带 `CodingRuntimeEvent` 而不是 `AgentEvent`**：客户端用宿主侧
**同一份** `translate`（`cli/src/host.rs:1245`）把它映射成 `AgentEvent`，
转换只有一份，两边不会各说各话。

**为什么 `AgentCommand` 不需要独立的应答通道**：`AgentCommand::Tagged { id,
command }` 带着 `CommandId`，回执是 `AgentEvent::Accepted { command, .. }`——
它从下行的事件流回来。所以上行只有一条流。

**为什么用 SSE 而不是 WebSocket**：daemon 的 axum 已经开了 `macros` feature，
SSE 是现成的（`live_api.rs:1895` 在用）；WebSocket 要加 `ws` feature。

**不能用 daemon 现有的 `/live` SSE**：它带的是**投影后**的形状（`text` /
`tool_start` / `tool_result` …，`live_api.rs:811`），那是给浏览器与手机画的；
TUI 消费的是原始事件。要新开一条。

### 状态 owner

daemon 进程是唯一 owner。客户端**只持有视图**：TUI 自己的 `SessionView.events`
与渲染产物仍在客户端（屏幕要画它们）。这一点决定了收益的边界，见下。

### 依赖环：`RuntimeControl` 必须抽 crate

daemon 要回答 `HostCommand`，就得有 `HostControl` 的实现——那是
`cli/src/host.rs` 里 1112 行的 `RuntimeControl::call`。但 **cli 依赖 daemon**
（`cli/Cargo.toml` 有 `atomcode-daemon`），所以 daemon 不能反过来依赖 cli。

于是要把宿主实现抽成一个 Host 层的 crate（`atomcode-runtime-host` 之类），
cli 与 daemon 都依赖它。抽的时候要解开这几处：

| 耦合 | 位置 | 怎么解 |
|---|---|---|
| `crate::browser_cmd` | 5 处 | trait 注入（浏览器 MCP 的开关/诊断是宿主本地的事） |
| `crate::tui_settings::apply_language` | 2 处 | trait 注入 |
| `crate::tui_share::stop_all_sharing` | 1 处 | trait 注入 |
| `atomcode_daemon::legacy_convert::prepare_catalog_session_resume_or_fork_in_project` | 1 处 | 会话转换逻辑归 `capabilities`（会话的 owner） |
| `atomcode_daemon::native_live::provider_fingerprint` | 1 处 | provider 指纹归 `capabilities` / `config` |
| `atomcode_tui::content::split_vl_caption` | 1 处 | 移到中立处（它是 i18n 词汇的函数，i18n 是叶子） |
| `atomcode_tui::history::state_seed` | 1 处 | 移到中立处（纯 kernel session 逻辑） |

新 crate 是 Host 层的（可以依赖一切），不破坏 `gates/layers.sh` 的任何一条断言
——那道门只检查 kernel/plexus/harness/i18n/tui/coding/host-api 这几个。

### 失败语义

- **daemon 不可达 → 客户端明确失败并退出**，不是静默退回本地 runtime。
  静默退回会出现「两个 runtime 写同一个会话」，会话日志是 append-only 的
  权威，双写会坏序号。
- **连接中途断 → 回合在 daemon 里继续**（daemon 是 owner）。客户端显示
  「连接断了」并可重连；重连后按 seq 补事实（会话日志是权威，ADR 0024）。
- **daemon 崩溃 → 未落盘的回合丢失**，已落盘的事实还在日志里，按 seq 补。
- **一个会话被两个窗口打开 → 拒绝第二个**，明确说「这个会话在别处开着」。
  不能静默双写。

### 诚实的收益边界

这一片**省不了每会话那份累积的状态**。按第一片的实测：刚启动的实例 45 MB
私有内存，跑久了 361 MB——涨的那 300 MB 是会话事实（TUI 侧一份、宿主渲染
产物一份、runtime 自己的日志一份），屏幕要画它们就得留着。

所以共享 daemon 省的是：

1. **每实例一份的 runtime 基线**（~45 MB）+ provider 客户端 + MCP 连接
   （两个项目用同一个 MCP 服务器时，今天是两个连接，共享后是一个）；
2. **线程**：一个 runtime 的线程服务所有会话，不是每个窗口一套；
3. **进程内缓存**（会话目录 247 条、provider 发现、模型卡）从 8 份变 1 份。

省不了的是**每会话自己的对话历史**——那本来就该在那个会话的进程里。

**结论**：这一片是「结构上正确」而不是「内存上省得多」。真要治那 300 MB，得
另外回答「屏幕滚远了以后要什么」，然后裁剪 `SessionView.events`——但那份数据
是屏幕画画的依据（ADR 0004「屏幕是不可逆块序列」），裁掉会让画面少块。**这是
另一个题，不该混在这一片里做。**

### 分步

1. 抽 `atomcode-runtime-host`（宿主实现）+ 解开上表七处耦合。cli 不改行为。
2. daemon 加两条下行流 + 两条上行端点。
3. cli 加 `--attach <daemon>`：不建本地 runtime，改连 daemon 产出一个远程
   `HostConnection`。**现有本地路径保持不变**——共享是新增的路，不是替换。
4. 判据：两个窗口连同一个 daemon，各跑各的会话；一个会话被两个窗口打开时
   明确拒绝；daemon 挂掉时客户端明确报错而不是静默退回本地。

## 先不做的

- **裁剪 TUI 的 `SessionView.events`**：那份数据是屏幕画画的依据
  （ADR 0004「屏幕是不可逆块序列」），裁掉会让画面少块。真要治，得先想清
  「屏幕滚远了以后要什么」——是另一个题。
- **LSP 的多实例共享**：`enabled` 默认已经是关的，不是主因。
- **把 daemon 当唯一 owner 的强制化**：现在 daemon 的 `/chat` 是无状态的
  （每请求新建 runtime），共享 daemon 是**新增**能力，不是把现有的换掉。

## 验证方式

第一片：

- 单开（k=1）→ worker 数 == 核数，与今天一致（断言在单测里）。
- 多开（k=8，24 核）→ worker 数 == 3（`ceil(24/8)`），即 8×3=24 个 worker
  压 24 核，而不是 8×24=192。
- `ATOMCODE_WORKER_THREADS=4` → 显式覆盖。
- 探测失败 → 退回核数。
- 门：`gates/compile.sh`、`cargo fmt --all -- --check`、
  `cargo nextest run -p atomcode`。

### 实测（2026-11-28，本机 24 核 / 8 个旧实例在跑）

用新构建的二进制起 daemon，量它的线程数：

| 场景 | 线程数 | 拆解 |
|---|---|---|
| 自动共享（8 个实例，24 核 → 每实例 3 worker） | **8** | 3 worker + 5 基础 |
| 显式 `ATOMCODE_WORKER_THREADS=10` | **15** | 10 worker + 5 基础 |
| `atomcode daemon`（server，保留全部核心） | **29** | 24 worker + 5 基础 |
| 旧安装包（未含本改动） | 26–35 | 24 worker + 基础 |

前两行相差 7，正好是 worker 数之差（10 − 3）——基础线程数是 5，多出来的是
tokio worker。旧的 26–35 里那 20 个 worker 就是被省掉的部分。

**server 不参与分摊。** `atomcode daemon` / `atomcode webui` 是服务器：它们服务
所有客户端，任何时刻都可能被要求干实事。把服务器的核心分给它服务的终端，
等于在服务器最该干活的时候把机器变窄了。所以 server 保留全部核心，只有
终端互相分摊。（独立二进制 `atomcode-daemon` 自建运行时，本来就不受这条
影响。）

实测三个 daemon 实例同时跑（系统上另有 8 个旧实例）：每个 28–29 线程 =
24 worker + 5 基础，私有内存 48 MB。**服务器在有别的实例占着机器时仍拿到
全部核心**——这正是上面那条设计要的。

启动开销：`--version` 连跑 5 次都是 50 ms（其中包含一次全进程扫描），
**可忽略**——扫描不构成启动期的可感延迟。

### 一处判断修正

第一版把 `ATOMCODE_WORKER_THREADS="4 "`（尾随空格）判为「不是个数」。**这是
错的**：尾随空白来自 `$(...)` 是常见情形（`ATOMCODE_WORKER_THREADS="$(echo 4)"`
会带回一个换行），拒绝它反而会坑人。真正该拒的是**另一个数**（`4.5`、`0`、
`abc`、`+4`）。现在接受首尾空白，拒绝不同的数。

### 已交付的三片

| 片 | 治什么 | 提交 |
|---|---|---|
| worker 数按实例数共享 | 线程争抢（卡） | `29ba16fbf` |
| TUI 读事实改为借用 | 每次读都深拷整个对话 | `b8b34291e` |
| daemon 侧按会话分片 | 多个会话不能同时活着 | `ed5ce7d26` + `6ae54bf0d` |

第四片（客户端）的设计见上面「第四片：TUI 客户端连 daemon」。

### 一处回归及其教训

daemon 侧分片后，`tui_bg` 的 67 项里坏了 7 项，症状是
`RuntimeRejected("Unbound")`——「共享的 runtime 打不开」。

原因：`install_live_view` 换视图时会改写 binding 的 `session_id`，而注册表
还指着旧会话，于是新 binding 按会话路由时找不到 hub，每个事件都被当作
`Unbound` 拒掉。注册表因此要在换会话时把新会话指到同一个 hub。

**教训**：按 session id 路由的东西，session id 变了就得重新指——绑定不是
创建时定死的。这一点在 registry 的接口上体现为 `attach_replacing`（连同
「当前」要不要跟着换）而不是 `attach`。

### 已知的既有失败（与这些改动无关）

`cargo nextest run -p atomcode` 在**干净树**上同样失败的两项，是既有问题，
不是这些改动引入的（用「暂存改动后重跑」验证过）：

- `browser_cmd::tests::old_bundled_browser_guidance_upgrades_but_local_edits_do_not`
- `atomcode::acp_end_to_end additional_directories_round_trip_and_validation`

`cargo nextest run -p atomcode-daemon` 同样有一项既有失败：
`tests::daemon_hash_path_matches_shared_project_bucket_naming`（哈希值与未改动时
一致）。

对照数据（同一台机器、同样 `CARGO_BUILD_JOBS=4`）：

| 树 | 测试数 | 耗时 | 失败 | 超时 |
|---|---|---|---|---|
| 干净树（无这些改动） | 712 | 57.8 s | 2 | 0 |
| 含这些改动 | 729 | 72.0 s | 2 | 0 |

多出的 17 项是新判据。**有一次跑出 168.9 s 且 1 项超时，那是机器上同时在跑
daemon 实测造成的负载**——重跑（无并发负载）即 60.1 s 无超时。教训：量测试
耗时时别同时干别的。



## 第五片：`SessionLog.events` 改为元数据索引 + 按需读盘（进行中）

用户裁决是**彻底版**：日志的权威在磁盘，内存只留元数据索引，载荷读时再取。
下面的顺序是被两层硬约束逼出来的，不是偏好。

### 为什么不能「每次读 71MB」

- `atomcode-kernel` 不依赖 atomcode 任何 crate（`gates/layers.sh`），所以在
  kernel 里 `project` / `derive_messages` **不能读盘**：读盘只能发生在 harness
  或更上层，并作为 seam 注入。
- `SessionProjections::advance` 每次提交都 `log.since(cursor)`（增量，没问题）；
  但 `logged_view` 在缓存键 `(id, last_seq, turn, round)` 失配时调
  `read_events(derive_messages_with_meta)`——**每次追加后的一次请求都会全量重投影**。
  只要这条全量重投影还在请求路径上，日志内容就必须常驻，否则每请求读盘一次。

所以顺序只能是：先把全量重投影从请求路径上拿掉（增量投影），再谈内容出内存。

### 状态 owner 与边界

- **磁盘日志是唯一权威**（`docs/adr/0024`），`SessionManager` 的
  `read_event_log_bounded` 是唯一读入口，已有大小上限（`MAX_JSONL_BYTES`=64MB、
  单行 `MAX_JSONL_LINE_BYTES`）和不跟随符号链接的校验。
- **内存里的 `SessionLog`** 将来只持：元数据索引（`seq`/`at`/`kind`/`turn`）、
  一段尾部内容窗口（当前回合 + 尚未落盘的追加）、以及积分投影结果。
- 内容加载器作为 harness 的 seam 注入（由 `session-store` 行实现，读的是同一个
  `read_event_log_bounded`），`SessionLog` 不知道路径。

### 失败语义

- 需要读盘才能投影而读失败时，**必须显式失败**，不得返回「内容被省略」的视图：
  模型少看到一条工具输出是静默的历史丢失，比一次可见的失败更糟。
  这要求 `read_events` 的同步闭包契约改为可失败（`Result`），或改为在
  `SessionLog` 内部先 materialize 再调用闭包、失败时把错误交给调用方。
- 增量投影只对**非追溯性**事件成立。`Compacted` / `Rewound` /
  `ToolResultsStubbed` / `MessagesRewritten` / `Interrupted{undone}` /
  记忆刷新会改写对已有事实的解释，遇到这类事实必须标记脏并整份重建（此时读盘
  一次，之后重新增量）。
- 重建失败不改写日志、不前进 cursor：与 `truncate_events` 的 fail-close 一致。

### 分步

1. **（下一步）kernel 新增纯增量投影器**：把 `project` 里的预扫描状态
   （summary / folded / rewritten / tool_names / undone / retained_sources /
   latest_memory / stubbed_through）提成可 `fold` 的状态，普通追加走增量，
   追溯性事实触发重建。判据：对现存的每一份真实日志，增量结果必须与
   `derive_messages_with_meta` 逐条相等。
2. coding 的 `logged_view` 改用该投影器，去掉每次请求的全量重投影。
3. harness 给 `SessionLog` 接上内容加载器 seam；`restore` 时只保留尾部窗口，
   其余按索引从磁盘取。
4. 前端（TUI/daemon）只读投影结果与窗口，不再各自持一份全量事实。
5. 门禁与实测：`gates/compile.sh`、`cargo fmt --all -- --check`，以及
   最大会话（71MB / 30511 事实）上的驻留内存对比。

### 与已交付部分的关系

图片侧车（#6）与打开时迁移（#9）已经把日志里最大的单块载荷移走；剩下的是
`reasoning`（123MB，跨全部会话）与工具输出 `content`（71MB）。这两块是模型/
展示都需要的，不能像图片那样只留数量，所以它们等第 3 步的内容加载器，而不是
单独做另一套侧车。

`reply_checkpoint` 的重复 reset 已在 #7 的路上先收敛（一回合一次尝试一个空标记，
九成不带内容）。

## 第四片的实际形状（已交付）

计划里写「下行带 `CodingRuntimeEvent`」，落地时发现它只 `derive(Clone, Debug)`、
不可序列化，而且前端本来也不消费它（TUI 说的是 `HostControl` 与 `AgentEvent`）。
所以下行带的是 `AgentEvent`：daemon 用宿主适配器**同一份** `translate` 翻好再发，
转换仍然只有一份，只是发生在服务端。

| 方向 | 载什么 | 端点 |
|---|---|---|
| 下行 | `AgentEvent` | SSE `/host/events` |
| 下行 | `HostEvent` | SSE `/host/host-events` |
| 上行 | `AgentCommand` | POST `/host/command` |
| 上行 | `HostCommand` → `HostReply` | POST `/host/host-command` |

事件泵由适配器拥有：`atomcode_runtime_host::attach` 接管运行时，daemon 在自己的
`HostServices::observe_runtime` 里把原始事件发布给 `LiveViewHub`（webui 仍要它），
换会话后的快照也在那里提交；绑定建立之前到达的事件先攒着按序重放。

**一个会话只归一个远程窗口**：承载窗口事件的长流占用它的会话，第二个窗口拿到
409 + `session_id`，不并进第一个、也不在这边另起运行时；流结束即释放。
不同会话互不影响——这正是共享 daemon 的目的。

### 尚未做的

- **同一会话被两个窗口打开**只有占用逻辑的单测与 409 接线，没有起真 daemon 的
  端到端判据（那需要一个能跑的 provider）。
- daemon 侧 `HostServices` 的 `browser` 明确报「这是终端宿主的命令」，`/webui`
  共享回调为 no-op：daemon 不共享给浏览器，那是 CLI 宿主的事。
