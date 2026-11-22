# atomcode 接入 dsh 插件生态 —— 方案设计

> 状态：设计（未开工）。日期：2026-11-22。基线：`release/v5.2.9` @ `704d3ad18`。
> 参照：`deepseek-harness` @ `39163dd30f`（dsh `0.2.2-rc.3`，MIT）。
> 修订：同日按评审修正工具授权契约、插件事实提交协议、影子 agent 驱动控制和信任边界（§3–§5、§9、§10）。

## 0. 结论

1. **dsh 插件没有声明式清单可供翻译。** 一个 dsh 插件是 Cordis 插件：一段 TS/JS 模块
   `apply(ctx)`，用 `inject` 声明依赖，在运行时命令式调用 `ctx.tools` / `ctx.systemPrompt` /
   `ctx.commands` … 等服务（dsh 当前约 68 个服务缝、80 余个事件），可选再带一个浏览器端
   React 部分（`dsh.client`）。插件生态 = 「这套运行时 API + npm 分发」。
2. **dsh 处于 developer preview，每个版本都有破坏性变更**（`docs/upgrade-guide/` 下已有
   14 个版本的迁移说明）。在 Rust 里重写 dsh 服务 API 意味着永远追着 dsh 跑；而且
   `atomcode-plexus` 的插件是编译期链接，加载不了 JS。
3. 可持续的路线是：**运行真正的 dsh 包**。atomcode 起一个 Node 侧车，里面跑真实的 Cordis
   和 dsh 注册表包；atomcode 和侧车之间只隔一层 **atomcode 自己定义并版本化的窄协议**。
4. **兼容是分级的。** 替换引擎的插件（agent-loop、会话持久化、压缩、存储）不成立，因为
   runtime 所有者是 `CodingRuntime`；这类插件停在 Cordis 原生的 pending 状态，并报出缺的
   是哪个 `ctx.X`。dsh 兼容 Claude Code mods（`experimental/claude-code-mods`）用的是同样的
   办法。
5. **首版的安全承诺是「运行用户信任的 Node 代码」**，不是沙箱（§5.3）。

## 1. dsh 插件生态的事实（兼容对象）

| 维度 | dsh 的做法 | 对兼容的含义 |
|---|---|---|
| 插件形态 | Cordis 插件，函数 / 对象 / 类三种写法；`inject` 硬依赖；注册的一切都是 effect，卸载自动清理 | 必须有真实 Cordis 运行时（dsh vendored 版，`vendor/cordis`） |
| 分发单元 | **bundle**：npm 包，`package.json` 带 `dsh.bundle.patch` 指向 `cordis.patch.yml`（插入或覆盖插件行） | 安装产物 = npm 依赖 + 一层配置补丁 |
| 组合 | **profile**：有序 `dsh.profile.bundles`；叠加顺序为 bundles → profile patch → home patch → `--patch` | atomcode 需要一个专属 profile，并锁住宿主行（§5.4） |
| 安装 | `dsh plugin --profile <p> add <spec>`，底层是 pnpm；git 安装需要 `allowBuilds` 才会跑 `prepare` | 直接复用 |
| 兼容判定 | `engines.dsh` 优先，缺失时看 `@deepseek-ai/dsh*` peer | 交给真实 dsh 判定 |
| 配置 | Schemastery `Config`；不少插件**没有默认值**，由 dsh-base 的 patch 提供 | 桥接 bundle 要替 dsh-base 给出这些配置，或者不挂这些行 |
| 浏览器部分 | `dsh.client` → `client-modules` 打包，`/plugins` 按需加载；挂进 `ui-slots` | 只有 WebUI 可能支持 |
| 市场 | 插件索引 `format: 1` JSON | 可以直接读取 |
| 运行时 | Node `>=24.9.0` | 引入 Node 依赖 |

插件实际消费的缝：

- 贡献类：`ctx.tools`、`ctx.commands`（`list`/`find`/`execute` 都要传 Agent）、
  `ctx.systemPrompt`、插件配置、skills、MCP 配置。
- 工具管线：`tools/pre-execute`（allow/deny/cancel/ask，**授权发生在这里**）→ guard →
  `tools/execute`（包装执行，**只能替换 `exec.signal`，调用身份不可变**）→
  `tools/post-execute`（可替换结果）→ `tools/result`（只读）。
- agent 事件：`agent/created`、`agent/pre-step`（waterfall）、`agent/turn-stopping`、
  `agent/disposed`、`session/event`（只读）。
- 反向依赖：`ctx.llm`、`ctx.workingDirectory`、`ctx.fs` / shell、`ctx.userQuestions`、
  approval、`ctx.storage`、`ctx.credentials`。
- 引擎类（不支持）：`agent-loop`、`sessionPersistence` 后端、compaction 策略、`storage`
  后端、`llm` 适配器注册、gateway / 传输。

## 2. 方案选型

| 方案 | 描述 | 结论 |
|---|---|---|
| A. Rust 重写 dsh API | 在 plexus 里逐个复刻 `ctx.*`，再嵌一个 JS 引擎 | ✗ 追不上 dsh 的变更，语义只是近似 |
| C. dsh 作引擎，atomcode 作前端 | TUI / WebUI 通过 dsh SDK 或 ACP 驱动 dsh runtime | ✗ 违反 AGENTS.md 的单一 runtime owner、不得设引擎开关 |
| **B. Node 侧车 + 窄桥** | 侧车跑真实 dsh 包，桥接到 atomcode 已有的 plexus 缝 | ✓ |

dsh 作为**外部子代理**被调用属于 `2026-08-21-external-agent-subagent-drivers-spec.md` 的
范畴，和本方案正交。

## 3. 总体架构

```text
CLI / TUI / daemon(WebUI) / ACP
            │
            ▼
   CodingRuntimeHandle ──► CodingRuntime ──► kernel Agent
                               │
                 plexus 行 `dsh-host`（coding host_rows 里的一行）
                 · 每 (agent, step) 取 dsh 有效工具集，镜像为代理工具
                 · 工具授权：dsh pre-execute + atomcode 审批，Rust 绑定已批准的调用
                 · 钩子派发：pre-step、turn-stopping、agent 创建/移除、会话事件
                 · 插件事实：收、落盘、确认（§4.3）
                 · 反向服务：fs / shell / 问答 / 审批 / 存储（llm 待 D6）
                               │  atomcode-dsh-bridge 协议 v1
                               │  stdio，双向 NDJSON JSON-RPC，按 id 多路复用，可重入
                               ▼
              ┌──────── Node 侧车（每个 runtime 一个进程）────────┐
              │ @deepseek-ai/cordis Loader（dsh 发布的 vendored 版）│
              │ dsh 注册表包（真包）：system-prompt / tools /      │
              │   tool-executor-native / session /                │
              │   session-projection / agent / commands           │
              │ @atomcode/dsh-bridge bundle（受保护行，§5.4）      │
              │   · 影子 AgentFactory：驱动方法转发给 atomcode     │
              │   · 用 atomcode 实现填 dsh 缝                      │
              │ 用户安装的 dsh bundles（真实 npm 包，原样）        │
              └──────────────────────────────────────────────────┘
```

### 3.1 侧车里的组合

侧车用 dsh 的 profile 机制启动，第一个 bundle 是 `@atomcode/dsh-bridge`，不是
`@deepseek-ai/dsh-base`。dsh-base 自带的那些插件（`tool-todo`、`plan-mode` …）默认**不在**
组合里，只有用户的 bundle 显式插入时才会出现。

- **dsh 注册表 / 定义包（真包）**：插件 `import { defineTool } from '@deepseek-ai/dsh-tools'`
  解析到真实实现，作用域、变更事件、effect 清理原样保留。
- **桥接提供方（我们写，受保护）**：填 `workingDirectory`、`fs`、`shell`、`userQuestions`、
  approval、`storage`，调用都通过协议回到 atomcode。它们只约束**经由这些服务**发起的
  操作，不构成进程隔离（§5.3）。
- **影子 AgentFactory（我们写，受保护）**：见 §3.3。**不挂载 dsh 的 `AgentLoop`。**
- **用户 bundles**：按 `dsh.profile.bundles` 顺序叠加，但不能改动受保护行（§5.4）。

### 3.2 工具：按 agent 和 step 镜像，唯一执行方

**有效工具集按 (agent, step) 求值，不维护全局目录。** dsh 工具的可见性取决于 agent 作用域
（setup 里注册的工具只对该 agent 可见，spike 已验证）和 step 级激活条件
（`register(def, { when })`）。atomcode 在每个 step 准备时调用
`tools/resolve { agent, step, modelSelection }`；侧车调用 dsh 的
`ctx.tools.resolve({ agent, modelSelection, signal })` 得到 `ResolvedToolSet`，返回 schema
和一个 `toolSetId`。本 step 的执行都带这个 id，step 结束后释放。`tools/change` 只用来让
atomcode 丢弃缓存，不作为可见性的来源。这样 team 成员的作用域工具不会出现在 lead 的 schema 里。

**一个工具名只有一个执行方。** 和 atomcode 内置工具重名时按策略处理，默认是隐藏 dsh 的
那个，并在 `/plugin` 里报告：

| 策略 | 含义 | 适用 |
|---|---|---|
| `hide`（默认） | dsh 工具不进 schema，内置工具是唯一执行方 | 例如 `todo_write`：atomcode 已有 todo 及会话旁挂，不能出现两份状态 |
| `prefix` | 以 `dsh_<name>` 暴露 | 语义不同、确需并存的工具 |
| `replace` | dsh 工具替换内置工具 | 需要用户显式配置；内置工具的审批类别要沿用 |

其他贡献的落点：

| dsh | atomcode 落点 | 备注 |
|---|---|---|
| `ctx.commands` | coding `CommandsSvc`（`harness/src/seams.rs`） | 依赖影子 agent，所以在 P2 |
| `ctx.systemPrompt` 片段 | `SystemPromptSvc` 片段，固定 rank 区间 | 只走片段，不改前缀 |
| 插件 Schemastery 配置 | host-api 里新增「插件配置」契约，TUI 适配到自己的 `SettingsSvc`（`tui-settings`），WebUI 走 daemon API | `SettingsSvc` 属于 TUI，不是共享服务 |
| skills / MCP 配置 | 已有的 skills / MCP 行 | 不经侧车执行 |

### 3.3 影子 agent：身份由 dsh 承载，驱动权在 atomcode

spike 证明：用 dsh 的 `AgentLoop` 当 factory、配空 `llm` 注册表，可以造出身份并保持空闲。
但**插件只要调用 `agent.followup()`，空闲的 loop 就会自己跑一整轮**（p4 实测：写入
`turn/start`、`system/message`、`request/header`、`assistant/attempt`、`turn/end`，只是在
发模型请求时因为没有适配器而失败）。一旦 `llm` 被桥接，这就是第二个 runtime。
空 `llm` 注册表只代表没有模型适配器，不是生命周期控制。

因此采用**自己实现的 `AgentFactory`**：

- 它返回的 `Agent` 实现 dsh 的接口（`options`、`session`、`model`、`inbox`、`status`、`ctx`），
  但驱动类方法**全部转发给 atomcode runtime**：`followup` → `CodingRuntime` 的 submit，
  `steer` → steer，`inject` → 注入（只能追加到末尾），`cancel` → cancel，`whenIdle` → 等
  atomcode 的回合终态。`runMaintenance` 首版拒绝。
- `status` 由 atomcode 的 agent 状态投影过来，不由侧车计算。
- **同步 API 与异步审批的衔接。** dsh 的 `followup/steer/inject/cancel` 返回 `void`，
  `whenIdle()` 返回 Promise，插件可能写 `agent.followup(m); await agent.whenIdle()`。如果
  submit 还在等用户批准，而影子 agent 看到的状态仍是 idle，`whenIdle()` 就会提前结束。
  所以影子 agent 在本地维护一个**待处理驱动请求**计数：`followup` / `steer` 调用时**同步**
  加一，并在 atomcode 给出终态时减一。终态包括：批准后回合结束、用户拒绝、被取消、切换
  会话、runtime 关闭。`whenIdle()` 要等 atomcode 侧 idle **并且**计数归零才 resolve。
  用户拒绝时，这次驱动对插件表现为一次被取消的输入：`whenIdle()` 正常 resolve，同时发出
  dsh 的 `agent/inbox/discarded`。影子会话被销毁时，所有等待中的 `whenIdle()` 以错误结束。
- 转发要经过 atomcode 的权限判断：插件发起的 submit 带上插件身份，按 `on_plugin_submit`
  行配置决定是否允许（默认需要用户确认，因为这等于插件替用户发起一轮花钱的请求）。
- 代价：要实现 dsh `AgentFactory` 文档里规定的创建协议（会话准备与进入、作用域、setup、
  `agent/created` 串行通知、失败回滚和 dispose 配对）。这部分对 dsh-agent 内部约定的依赖，
  是适配层里最容易随 dsh 版本变化的地方，要用一致性测试守住（§7）。
- 在 P2 交付之前，**不向插件暴露任何 Agent**：P0–P1 只支持不需要 agent 的插件（独立工具、
  prompt 片段），需要 `agents` 的插件停在 pending。

### 3.4 钩子派发

| atomcode 时刻 | dsh 事件 | 模式 |
|---|---|---|
| agent 创建 / 移除 | `agent/created` / `agent/disposed` | 由影子 factory 按 dsh 协议发出 |
| step 前 | `agent/pre-step` | waterfall：可追加注入、可拒绝 |
| 工具调用 | `tools/pre-execute` → guard → `tools/execute` → `tools/post-execute` → `tools/result` | 见 §4.2 |
| turn 即将结束 | `agent/turn-stopping` | serial |
| 会话事实 | `session/event` | 影子会话追加时由 dsh 发出，只读 |

## 4. 桥接协议 `atomcode-dsh-bridge` v1

### 4.1 传输与版本

- stdio NDJSON JSON-RPC 2.0，**双向请求、按 id 多路复用、允许嵌套**（处理一个请求时可以
  反向发请求）。现有 MCP `StdioClient` 用 `request_lock` 串行化整轮请求，所以只复用它的
  进程管理、进程树终止和重启逻辑，不复用请求循环。
- `initialize` 交换 `{ bridgeProtocol, dshVersion, cordisVersion, capabilities[] }`。Rust 侧
  只判 major，字段只增不改，未知字段忽略；功能以 `capabilities` 为准，不按 dsh 版本号硬判。
- 取消：`$/cancelRequest` 双向传播，**只作用于被取消的那个请求 id，以及它派生出的、
  尚未完成的嵌套请求**（例如 `hook/toolExecute` 派生的 `tool/runNative`）。侧车把它转成该
  请求的 AbortSignal；atomcode 把它转成该请求自己的取消令牌，**不触发整轮 cancel**。同一
  回合里并行的其他调用不受影响。整轮取消只走显式的 `agent/cancel`。
- 代际：每个侧车进程有一个 `generation`，旧代际迟到的消息一律丢弃。

### 4.2 工具调用：授权在前，执行身份由 Rust 绑定

```text
1. atomcode 修复参数（RepairToolArgs）
2. hook/toolPreExecute(call)        → 侧车跑 dsh tools/pre-execute + guard
      deny / cancel → 结束
      ask           → 并入 atomcode 审批（同一个审批界面）
3. atomcode 审批（含 dsh 的 ask）
4. Rust 绑定 ExecutionGrant { grantId, agent, session, callId, toolSetId, toolInstanceId,
                             tool, args 的规范化字节 }
5. 有 dsh tools/execute 监听器时：hook/toolExecute(grantId)
      侧车跑 wrapper 链（只能换 signal：超时、重试、计量）
      链尾 → tool/runNative(grantId)  ← Rust 只认 grantId，按已绑定内容执行，
                                        不接收参数；同一 grant 只能执行一次
   没有监听器时：Rust 直接执行
6. hook/toolPostExecute(grantId, result) → 可替换结果（例如脱敏）
7. tool/result 通知（只读）
```

- 用户批准的永远是第 4 步绑定的那次调用，后续环节改不了工具、参数、会话和调用 id。
- `tools/execute` 的 wrapper 想「重试」时，`tool/runNative` 对同一个 grant 拒绝第二次执行，
  返回明确错误。dsh 的重试语义因此只对 dsh 自己的工具（在侧车里执行）有效。
- dsh 自己的工具（侧车执行）走的是同一个第 1–4 步，第 5 步改为侧车用 grant 里绑定的参数
  执行，回传结果。
- **许可绑定到不可变的工具实例。** 侧车 `generation` 管不到同一进程内的插件热替换：审批
  等待期间插件可能被卸载重装，同名工具换了实现，generation 却没变。所以 `tools/resolve`
  除了 `toolSetId`，还给每个工具返回一个 `toolInstanceId`（侧车为每次 `register` 分配，
  对应 dsh 那次注册的 effect）。许可同时绑定这两个 id；执行时侧车按 `toolInstanceId` 找
  实现，找不到就拒绝，**不按名字回退**。
- **许可失效**：以下任一情况发生时，所有未消费的许可立即作废，执行时返回明确错误：
  对应注册被卸载或被同名替换；所属 `toolSet` 被释放（step 结束）；所属调用或回合被取消；
  侧车换代。

### 4.3 插件事实：可靠提交

插件会往影子会话写领域事件（spike 里 `tool-todo` 写了 `todo/write`，命令写了
`command/run` / `command/done`）。atomcode 的事件日志是唯一权威，所以这些事件必须进
atomcode 日志：

- **身份、顺序与归属**：侧车在影子会话追加时给每条事实分配 `factId`（UUID），连同
  `agent`、`type`、`data` 一起发 `fact/commit`，另带三个字段：
  - `shadowEpoch`：影子会话实例的代数。每次影子 agent 重建（resume、rewind、侧车换代）
    时递增；atomcode 只接受当前代的提交，**旧实例迟到的提交一律拒收**。
  - `shadowSeq`：该影子会话内的追加序号，单调连续。atomcode 按 `shadowSeq` 顺序落盘；
    收到乱序的就先缓存，等缺口补齐后再写，超时则视为侧车故障（换代处理）。所以日志里的
    顺序就是影子会话里的顺序，与确认到达的先后无关。
  - `origin`：这条事实属于哪个调用（`{ grantId }` 或 `{ commandId }`），或者是调用之外的
    独立事件（`{ listener }`）。侧车用 dsh 的 initiator 作用域
    （`AsyncLocalStorage`，见 dsh-agent README）判断归属。
- **提交点**：atomcode 在 runtime 持有的会话租约下，把事实作为一条事件同步追加进
  `<id>.events` 之后才回确认。追加失败沿用 `session-store` 现有规则：上报 uncertain
  commit，runtime fail-close，之后不再写入。
- **屏障**：侧车返回一次工具调用或命令的结果时，带上 `factsThrough`：该调用 `origin`
  下最后一条事实的 `shadowSeq`。atomcode 等到 `shadowSeq ≤ factsThrough` 的事实全部落盘
  后，才把这个调用视为完成。所以 atomcode 看到「工具成功」时，这次调用产生的插件状态已经
  落盘。两个调用并行时，**各自独立等待自己的提交确认，但共享日志仍受前序缺口约束**：
  因为 Rust 按会话级 `shadowSeq` 连续落盘，A 的第 10 条事实没到时，B 的第 11 条也必须
  等待。所以并行调用不会互相串结果，但前面的缺口会拖慢后面的调用；缺口超时按侧车故障处理。
  监听器在调用之外产生的事实单独提交，失败同样 fail-close。
- **去重**：`fact/commit` 幂等，`factId` 已在日志里就直接确认，不重复写。确认丢失后侧车
  重发是安全的。
- **恢复**：resume 时**不重放事件触发监听器**。影子 factory 走 dsh 的 resume 语义：从
  atomcode 日志投影出完整的 dsh 事件序列（核心事实翻译成 dsh 词汇，`dsh` 事实原样），
  作为已持久化的日志一次性装进影子会话，再按 dsh 协议发**一次** `agent/created`
  （`source` 为 resume）。投影装入期间侧车不发 `fact/commit`，`session/event` 也不派发，
  所以插件只初始化一次，也不会回传重复事实。这需要在 P2 用真实插件验证。
- **rewind / 撤销**：atomcode 追加 `Rewound` 后，目标点之后的 `dsh` 事实视为撤回。影子
  agent 销毁后按新状态重建，插件从投影里折出的状态随之回退。**插件在会话之外产生的副作用
  （写文件、网络请求、`ctx.storage`）不会回退**，这一点要在文档和 `/plugin` 里说明。
- **持久化格式**：新增一个中立的事件种类「扩展事实」`{ ns: "dsh", factId, agent,
  origin, type, data }`，进入 `session` 词汇表。版本记录要注意：现在会话头写的是全局
  `SESSION_FORMAT_VERSION`（`kernel/src/session.rs` 的 `SessionHeader::new`），而
  `write_index_unlocked` 每次写索引都会执行 `format_version.max(SESSION_FORMAT_VERSION)`
  （`capabilities/src/session/events.rs`）。**如果直接提升这个全局常量，没用过 dsh 的新
  会话也会带上新版本号，已有会话只要更新一次索引也会被抬到新版本**，旧版本 atomcode 就
  再也打不开它们。所以要改成**按会话实际用到的格式记录最低读者版本**：会话第一次写入
  扩展事实时才提升它的 `format_version`，全局常量只代表本构建能读到的最高版本。验收要用
  旧版读者分别打开普通会话（必须能打开）和扩展会话（必须标 `needs_newer_version`）。见 D7。

### 4.4 钩子失联时的行为

按钩子在授权中的角色固定分类，不提供统一的 fail-open 开关：

| 类别 | 钩子 | 侧车不可用 / 超时时 |
|---|---|---|
| 执行前授权 | `tools/pre-execute`、guard | **阻断**：工具调用以明确错误结束，不执行 |
| 结果处理 | `tools/post-execute` | 工具**已经执行**（可能已经改了文件），日志里如实记录这次执行；但**不交付未经处理的结果**，模型只收到「结果处理插件不可用，结果已扣留」的错误，脱敏前的内容不会发给模型 |
| step 准入 | 注册时声明为必需策略、可能返回 `reject` 的 `agent/pre-step` 监听器 | **阻断**：这个 step 不进入，回合以明确错误结束 |
| 上下文注入 | 其他 `agent/pre-step` 监听器（只追加注入） | 跳过注入，在界面上给出一次性提示 |
| 观察 | `agent/created/disposed`、`turn-stopping`、`session/event`、`tools/result` | 跳过 |
| 执行中断线 | 第 5 步 `tool/runNative` 已经开始后侧车断线 | 原生执行照常完成，结果标记为「结果未确认」交给模型，**不自动重试** |

- **必需策略由 Rust 记住。** 侧车崩溃时 dsh 的注册会跟着撤销；如果 Rust 只看当前注册，
  就会把「守卫失联」误判成「没有守卫」，工具反而被放行。所以 `dsh-host` 在 Rust 侧持久
  保存一份**必需策略清单**：哪些插件提供了执行前授权、结果处理和 step 准入钩子，作用于
  哪些 agent / 工具。插件激活时登记，用户卸载或禁用插件时才删除；侧车崩溃不删。清单上
  有条目而侧车不可用时，就按上表阻断，直到侧车恢复、对应钩子重新注册。
- 一个 `agent/pre-step` 监听器属于「step 准入」还是「上下文注入」，由插件在
  `@atomcode/dsh-bridge` 的认证清单里声明；没有声明的插件按 step 准入处理（更严）。首版
  只认证追加注入的用法，返回 `reject` 的监听器需要显式声明为必需策略。
- 行配置只能把某类钩子收紧（例如观察类也阻断），不能放松授权类。

其他失败语义：侧车崩溃时撤销全部 dsh 贡献（必需策略清单保留）；在途的 dsh 工具调用以
明确错误结束；pending 的问答和审批 fail-closed；按退避重启，重启后重新 `initialize`。

### 4.5 方法族

- 目录：`tools/resolve`、`tools/release`、`catalog/changed`（只作失效通知）、`plugins/status`。
- 工具：`hook/toolPreExecute`、`hook/toolExecute`、`hook/toolPostExecute`、`tool/runNative`、
  `tool/execute`（执行侧车里的 dsh 工具）。
- 钩子：`hook/preStep`、`hook/turnStopping`、`agent/created`、`agent/disposed`。
- 驱动转发（侧车 → atomcode）：`agent/submit`、`agent/steer`、`agent/inject`、
  `agent/cancel`、`agent/whenIdle`。
- 事实：`fact/commit`。
- 反向服务（侧车 → atomcode）：`fs/*`、`shell/run`、`user/ask`、`approval/request`、
  `storage/*`、`log`；`llm/complete` 待 D6。

## 5. 安装、分发与信任

### 5.1 运行时与 profile

- dsh 运行时来源（D1）：由 atomcode 锁定一个经过一致性测试的组合（`@deepseek-ai/dsh-*`、
  对应的 `@deepseek-ai/cordis` 和依赖锁文件），首次启用时下载到
  `<product>/dsh/runtime/<version>`。首版不提供用户覆盖版本的配置，认证范围只有这一个组合。
- profile 目录 `<product>/dsh/profiles/atomcode/`，由 `ProductDirs` 给出。安装和卸载调用
  dsh 的 plugin-manager，pnpm、`engines.dsh`、`allowBuilds` 都沿用 dsh 的真实逻辑。
- Node 缺失或版本不够时，dsh 插件功能整体不可用，`/plugin` 说明原因和修复办法。

### 5.2 前端入口

TUI `/plugin` 和 WebUI 插件页加一个「dsh」源，和 CC marketplace 并列；可以读取 dsh 插件
索引（`format: 1`），安装前确认来源（npm registry 或 git commit）。

### 5.3 信任边界：运行受信任的 Node 代码

- **侧车不是沙箱。** 桥接提供方只约束经 `ctx.fs` / `ctx.shell` 等服务发起的操作；插件
  直接 `import 'node:fs'`、`node:child_process` 或发网络请求时，拥有侧车进程的全部权限。
  所以首版对用户的说法是：**安装 dsh 插件 = 在本机运行这个 npm 包的代码**，和安装一个带
  hooks 的 CC 插件、或者 `npm install` 一个依赖是同一个信任级别。
- 内容 hash 信任门（复用 `plugin/hook_trust.rs`）用来确认用户信任的是**哪个版本**：首次
  激活要确认，内容一变就重新询问。它不能强制该版本的 I/O 都经过 atomcode 审批。git 源的
  `prepare` 等于安装时执行代码，需要单独显式允许。
- 可选加固（D8，不作为安全承诺）：用 Node 的 permission model 启动侧车，例如
  `--permission --allow-fs-read=<runtime 与 profile 目录> --allow-fs-write=<插件存储目录>`，
  不给 `--allow-child-process` / `--allow-addons` / `--allow-worker`。它能挡住插件意外越界，
  但 Node 官方不把它当作防恶意代码的边界，而且不限制网络。
- P3 的验收因此只针对「经由桥接服务的操作」：经 `ctx.fs` / `ctx.shell` 的操作走 atomcode
  审批和凭据门，不能绕过。不承诺「插件无法绕过」。

### 5.4 受保护行

`@atomcode/dsh-bridge` 里这些行 id 受保护：桥接提供方（`workingDirectory`、`fs`、
`shell`、`userQuestions`、approval、`storage`）、影子 factory、`session` 与
`session-projection`、`tools` 与执行器。atomcode 在组合配置时检查每个用户 bundle 的
patch：对受保护 id 的覆盖、删除或禁用一律拒绝，整个 bundle 不激活，并在 `/plugin` 里说明
原因。用户自己的 profile patch 同样不能改动这些行。

## 6. 前端

**TUI**（跑不了浏览器部分）：支持命令、插件配置表单（经 host-api 契约，渲染到 TUI 的设置
面板）、工具结果的文本、`user/ask` 和审批（复用现有 modal）、插件状态。

**WebUI（preact）**，P4：

- daemon 把 `/plugins/*` 反代到侧车里 `client-modules` 的 host 部分。
- WebUI 起一个 iframe 隔离 realm，加载 dsh 的浏览器 kernel（React + `ui-slots` +
  `ui-renderer`），宿主和 iframe 之间用 postMessage 桥。
- 只承接一份明确的 slot 名单（工具卡片、右侧栏面板、设置卡片、输入框上方 band）。
- 正向验收：一个原版 dsh 工具卡片能显示、能交互，刷新页面后仍然指向正确的会话和调用。
  负向验收：名单外的 slot 显示 unsupported。

**P4 交付之前**，只有浏览器部分的插件在两个前端都标为「不支持（需要浏览器界面，尚未
实现）」，不标成「仅 Web」。P1 期间先用一张原版工具卡片验证宿主契约（见 §10）。

## 7. 长期兼容靠什么

在 dsh 1.0 之前，「dsh 怎么改都不用管」做不到。能兑现的承诺是：

1. **认证过的组合可复现、可回滚**：随 atomcode 发布的 dsh runtime 组合经过完整一致性测试；
   升级失败可以回到上一个认证组合。
2. **破坏尽量集中在一层（设计目标，不是承诺）**：dsh 改 API 时，目标是只改
   `@atomcode/dsh-bridge`（TS），桥接协议和 Rust 侧不动。影子 factory 依赖 dsh-agent 的
   创建协议，是最可能需要连带改动的地方。
3. **提前发现**：
   - 一致性矩阵 CI：fixture 插件集（每个支持的缝一个，加上热门第三方插件快照）×
     {锁定版本, dsh latest, dsh next/rc}，每天跑。断言写死预期状态（见 §11），不只看能否
     加载。
   - 跟踪 dsh 的 `docs/upgrade-guide/*`（带结构化 front matter），自动 diff，对照本方案
     支持的缝清单。
4. **降级是 Cordis 的原生行为**：缺服务的插件停在 pending，`plugins/status` 点名缺的 `ctx.X`。
5. **对外只承诺分级表 + 协议 v1**，不承诺「dsh 全部 API」。

## 8. 需要你来定的决策

两轮评审后的建议如下。D1、D2 已确认，其余待确认：

| # | 问题 | 建议 |
|---|---|---|
| D1 | dsh 运行时来源 | **已确认（2026-11-22）**：atomcode 管理并锁定 dsh、对应的 Cordis 和依赖锁文件；首版不提供用户覆盖版本的入口，认证范围只覆盖这一个组合 |
| D2 | Node 依赖 | **已确认（2026-11-22）**：Node 24 是 dsh 功能的**可选**依赖，只在启用 dsh 时检查，atomcode 的常规启动不依赖它；P0 用已验证的 `24.22.3`；首版按需提示安装，不打包 Node |
| D4 | WebUI 浏览器部分 | 做。用户目标明确包含 WebUI；交付放在 P4，但在 P1 提前验证一张原版可交互卡片，避免最后才发现宿主契约不匹配 |
| D5 | Rust 侧代码落位 | 沿用现有 crate：传输与进程管理放 capabilities，runtime 接入放 coding，前端共享的插件配置契约放 host-api；不新建 leaf |
| D6 | 反向 `llm` 缝 | 首版关闭；P3 验收用量归属、取消和 provider reload 之后再开放 |
| D7 | 插件事实的持久化格式 | 接受中立的扩展事实；按会话实际使用的格式提升版本（§4.3），影响范围经旧版读者验证后再写进发布承诺 |
| D8 | Node permission model | P0 里可选开启；发布时的默认值由锁定环境下的兼容测试决定（至少验证 Loader、原版 npm 包和插件存储在该模式下可用）；试验期间对外仍按「运行受信任的 Node 代码」描述 |

原来的 D3（钩子失联默认行为）已由 §4.4 的分类表取代，不再需要决策。

## 9. 与 AGENTS.md 约束的一致性

- **单一 runtime owner**：`dsh-host` 是 `runtime::mount` 行清单里的一行。侧车里不挂 dsh 的
  `AgentLoop`；影子 agent 的驱动方法全部转发给 `CodingRuntime`（§3.3）。不引入第二套装配，
  也不加引擎开关。
- **会话日志是唯一权威**：影子 dsh 会话只是 atomcode 日志的投影；插件事实经 §4.3 的协议
  进 `<id>.events`；侧车不持久化会话。resume 从日志投影，`agent/created` 只发一次。
  rewind 是追加事实，不重写日志。
- **runtime 生命周期不变量**：每个转发的 submit / steer / cancel 走 runtime 已有的命令和
  终态；侧车代际防止迟到消息污染替换后的 runtime；pending 问答和审批在 cancel、reload、
  切会话、shutdown 时 fail-closed。
- **审批与安全边界**：用户批准的调用由 Rust 绑定（§4.2）；授权类钩子失联即阻断（§4.4）；
  受保护行不可被 bundle 改动（§5.4）。
- **凭据不进行配置**：侧车需要的凭据由宿主注册持有凭据的插件实例再 `swap` 过去；协议里
  `credentials` 只传引用；`describe_self` 不输出凭据。
- **产品目录**：只通过 `ProductDirs` / `product_dirs(ctx)` 取。
- **`describe_self`**：由 `dsh-host` 行通过 `self_knowledge::describes_live` 登记「装了哪些
  dsh 插件、怎么装 / 启用 / 信任」；dsh 工具自己的 description 不重复。
- **前缀缓存**：dsh prompt 片段只走 `SystemPromptSvc` 片段并稳定排序；pre-step 注入只能
  追加到末尾，而且不能插在 tool_calls 和对应结果之间。
- **依赖方向**：capabilities 里的侧车客户端不依赖 coding 或前端；协议类型放在
  capabilities 模块里，没有跨进程 schema 生成需求之前不拆协议 crate。

## 10. 分阶段路线

**P0 完成标准（已确认）**：无持久化副作用的 dsh 工具经 `CodingRuntime` 正常执行；取消正在反调 Rust 的 A 时，B 仍成功、回合仍可用；杀掉侧车后，在途调用明确结束，下一次模型请求不再包含该工具。

| 阶段 | 内容 | 验收 |
|---|---|---|
| P0 | 侧车进程管理（复用 MCP 的进程与进程树管理）；新的多路复用双向 JSON-RPC；握手；独立工具（不需要 agent）的按 step 解析与执行，只用**没有持久化副作用**的工具 | ① Rust 调 JS，JS 返回前反调 Rust，此时取消：两边都以取消结束，没有残留的 pending 请求；② 并发多个调用，结果不串；③ **A、B 同时运行，A 正在反调 Rust 时取消 A：B 照常成功，回合保持可用**；④ 杀掉侧车：工具从下一次请求的 schema 里消失，在途调用明确报错 |
| P1 | prompt 片段；安装 / 信任 / `engines.dsh`；受保护行检查；插件索引；`/plugin` 的 dsh 源和状态；授权链 §4.2（pre-execute、ask 并入审批、grant 绑定工具实例）；§4.4 失联分类和必需策略清单；**提前验证一张原版 dsh 工具卡片能在 WebUI 里显示和交互**（为 P4 探路） | 缺服务的插件报 pending；`engines` 不满足被拒；碰受保护行的 bundle 被拒；wrapper 无法改变已批准的参数；同一 grant 不能执行两次；**批准旧工具后替换同名插件，旧许可不能执行新实现**；侧车崩溃后，有必需守卫的工具调用仍被阻断（不因注册撤销而放行）；post-execute 失联时工具执行被记录、未处理的结果不交给模型 |
| P2 | 影子 AgentFactory（驱动转发与待处理计数）；commands；pre-step、turn-stopping；插件事实提交协议 §4.3；按会话记录格式版本；resume / rewind；子代理与 team 成员 | 插件调 `followup` 进入 atomcode 的 submit 路径，影子会话里不出现 dsh loop 产生的 `request/header`；**`followup(); await whenIdle()` 在批准和拒绝两种情况下都在正确的时刻结束**；**两个并行调用各自写事实，中间插入一次断线或 rewind，最终日志和 resume 后的顺序正确，旧影子实例的迟到提交被拒收**；工具返回成功时其事实已落盘；重复 `fact/commit` 不重复写；resume 后插件只收到一次 `agent/created`；**旧版读者能打开普通会话，打开扩展会话时标 `needs_newer_version`**；成员作用域工具不出现在 lead 的 schema 里 |
| P3 | 反向缝：fs、shell、问答、审批、storage；Node permission model（待 D8） | 经 `ctx.fs` / `ctx.shell` 的操作走 atomcode 审批和凭据门；不承诺直接调 Node API 的代码被拦住 |
| P4 | WebUI 浏览器部分 | 见 §6 的正向和负向验收 |
| P5 | 一致性矩阵 CI；upgrade-guide 跟踪 | 每天对 latest / rc 跑 fixture 集，断言见 §11 |

每个阶段都覆盖 TUI 和 daemon / WebUI 两类入口；ACP 和 headless 共用同一个 runtime，只补冒烟验证。

## 11. 验证结果（2026-11-22）

环境：dsh `39163dd30f`（`0.2.2-rc.3`）本地克隆到 scratchpad，Node `24.22.3`，
`pnpm install --frozen-lockfile`，用 vitest 直接跑 dsh 源码，没有改动 dsh 的文件，也没有
构建 `lib/`。spike 在克隆的 `tmp/atomcode-spike/p{1,2,3,4}-*.spec.ts`，6 个用例全部通过，
观察项都写成了断言（不是只打印），可以作为升级回归门的起点。

**p1：不加载 dsh-base，只挂注册表包**（`system-prompt + tools + tool-executor-native`）

- 按教程写法的插件注册工具和 prompt 片段；`schemas()` 拿到完整 JSON Schema。
- `tools/change` 通知；插件卸载后工具消失。
- 不带 agent 独立执行工具；`tools/pre-execute` 守卫返回 `isError` 和拒绝原因。
- 注入未提供服务（`llm`）的插件停在 PENDING，`apply` 不执行。

**p2：用真实 AgentLoop 当 factory 的影子 agent（loop 未被唤醒的情况）**

- `agent/created`、`session/event`、桥接层派发的 `agent/pre-step` 和
  `agent/turn-stopping`，事件顺序断言为精确序列。
- agent 作用域工具只对该 agent 可见；dsh 命令通过影子 agent 执行并写入
  `command/run` / `command/done`。
- 影子会话里只有一个 `step/start`（atomcode 镜像的那个），没有 `request/header`。

**p3：真实插件原样挂载**（配置取自 dsh-base 的 `cordis.patch.yml`）

- 状态断言：`time-context`、`tool-call-timeout-policy`、`tool-todo`、`plan-mode`、
  `repeat-tool-reminder` 为 ACTIVE；`agent-instructions` 为 PENDING（等 `workingDirectory`）。
- 工具集断言为 `['exit_plan_mode', 'todo_write']`，命令为 `['plan']`。
- `time-context` 的 pre-step 注入了时间消息；`todo_write` 执行后影子会话的事件序列断言为
  `['turn/start', 'todo/write']`。

**p4：插件唤醒影子 agent（反证）**

- 插件调用 `agent.followup()` 后，空闲的 `AgentLoop` 自己跑了一整轮，状态经过 `running` →
  `idle`，影子会话里出现 `turn/start`、`system/message`、`request/header`、
  `assistant/attempt`、`turn/end`；只是因为没有 `llm` 适配器才报
  `no adapter registered`。这直接导致 §3.3 改为自己实现驱动转发的 factory。

**仍未验证**

- 跨进程双向可重入 RPC 和取消（P0 验收 ①②③）。
- **自己实现的影子 factory 目前只是设计**：p4 证明了必须放弃真实 `AgentLoop`，但 6 个通过
  的用例不能证明自定义 factory 可用。它能否满足 dsh 的创建 / resume 协议、resume 时插件
  只初始化一次、`followup(); await whenIdle()` 的语义，都要在 P2 验证。
- `ask` → atomcode 审批，以及 grant 绑定下 dsh wrapper 的行为（P1）。
- 从 npm 安装第三方 bundle 并经 Loader 按 patch 挂载的完整流程；受保护行检查。
- Node permission model 下常见插件能否正常运行（D8）。
- dsh 浏览器部分。

## 附：调研锚点

- dsh 插件开发：`docs/user/develop/basic/{index,tool,config,publish}.md`
- dsh 兼容判定：`docs/upgrade-guide/v0.2.1-alpha.3/plugin-engines-dsh/`
- dsh 插件索引：`docs/user/guide/plugin-market.md`
- dsh 服务与事件：`docs/capability-seams.md`、`docs/event-producer-consumer.md`
- dsh 工具管线契约：`packages/core/tools/src/events.ts`
- dsh agent factory 契约：`packages/core/agent/src/index.ts`（`AgentFactory`）
- dsh 兼容 CC mods 的先例：`packages/experimental/claude-code-mods/README.md`
- dsh 浏览器部分：`packages/client/{modules,ui-slots,script-realm-iframe}`
- atomcode：`docs/plexus-plugin-architecture.md`、`crates/atomcode-harness/src/seams.rs`、
  `crates/atomcode-capabilities/src/plugin/`、`crates/atomcode-capabilities/src/mcp/transport_stdio.rs`、
  `crates/atomcode-tui/src/plugin.rs`（`SettingsSvc` = `tui-settings`）
