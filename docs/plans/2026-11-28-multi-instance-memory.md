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
私有内存 / 26 线程**，而 39040（跑了 816s）涨到 **367 MB / 34 线程**。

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

### 第二片：多实例共享 daemon（daemon 侧已交付，客户端另开 PR）

**状态 owner**：共享 daemon 进程是**唯一**的 runtime owner。多个 TUI 各自
持有一条到它的连接；每条连接对应一个 session id。

**目标边界**：TUI 侧的 `HostConnection` 三通道换成跨进程的；`RuntimeControl`
的**纯逻辑**下沉到能被 cli 与 daemon 共用的位置（cli 专属的那 8 处耦合留在
cli，用 trait 注入）。

**并发语义**：

- daemon 侧按 session id 寻址，一个 session 一条事实流（ADR 0022 §6 已经是
  这个决定）。
- 审批 / 提问这类「等一个人回答」的请求，**必须落在提问的那个连接上**，
  不能广播——否则两个窗口都弹审批框。这个是 `AgentEvent::Request` +
  `AgentCommand::Respond` 这一对（`event.rs:355` 说是为跨进程设计的）在管。
- 一个 session 被两个窗口同时打开 = 两个单写者。**要么拒绝第二个，要么明确
  说「这个会话在别处开着」** ——不能静默双写（会话日志是 append-only 的
  权威，双写会坏序号）。

**失败语义**：

- daemon 不可达 → TUI **明确失败并退出**，不是静默退回本地 runtime
  （静默退回会出现「两个 runtime 写同一个会话」）。
- 连接中途断 → 正在跑的回合在 daemon 里继续（daemon 是 owner），TUI 侧
  显示「连接断了」并可重连；重连后按 seq 补事实（会话日志是权威，
  ADR 0024）。
- daemon 崩溃 → 未落盘的回合丢失（已落盘的事实还在日志里，按 seq 补）。

**兼容边界**：现有 TUI 本地路径**保持不变**。共享 daemon 是**新增**的一条
路（`atomcode --attach <daemon>` 之类），不是替换。

**这一片的实际体量**：`RuntimeControl` 1112 行的 `call` 要能两边跑，
`LiveHub` 的单 `binding` 要改成按 session 寻址的 registry，
`HostConnection` 要有一套跨进程实现。这是**架构级**改动，按 AGENTS.md
「历史兼容面维护」与「Runtime 生命周期不变量」的要求，应单独出 PR。

> **已交付。** daemon 侧按会话寻址的 registry 已做好（见下面「已交付的三片」
> 的第三片）；`RuntimeControl` 的抽出与 `HostConnection` 的跨进程实现是第四片，
> 另行开 PR。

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

### 第四片：TUI 客户端连 daemon（daemon 侧已交付；客户端这一半另开 PR）

多窗口连同一个 daemon，两个窗口各跑各的会话；一个会话被两个窗口打开时明确
拒绝；daemon 挂掉时 TUI 明确报错而不是静默退回本地。

**daemon 侧的地基已经就位**（上面「已交付的三片」里的第三片）。下面是这一片当时的设想：

- `HostConnection` 的三个通道（`commands` / `events` / `control`）换成跨进程的。
- 词汇不用新造：`AgentCommand` 与 `AgentEvent` 都是 `Serialize + Deserialize`
  （`kernel/src/event.rs:162,354`，注释明写为跨进程设计），`HostCommand` /
  `HostReply` / `HostEvent` 同样（`host-api/src/lib.rs:49,497,1426`）。
- **daemon 现有的 `/live` SSE 流不能直接用**：它带的是**投影后**的形状
  （`text` / `tool_start` / `tool_result` …，`live_api.rs:811`），而 TUI 消费的是
  原始 `AgentEvent`。所以 TUI 客户端要一条新的 wire。

### 已交付的三片

| 片 | 治什么 | 提交 |
|---|---|---|
| worker 数按实例数共享 | 线程争抢（卡） | `29ba16fbf` |
| TUI 读事实改为借用 | 每次读都深拷整个对话 | `b8b34291e` |
| daemon 侧按会话分片 | 多个会话不能同时活着 | `ed5ce7d26` + `6ae54bf0d` |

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


