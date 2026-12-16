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
                 · 反向服务：fs / shell / 问答 / 审批 / 存储 / 按包授权的 llm（发布策略待 D6）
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
  只认证追加注入的用法。P1 尚不能执行 step 准入；一旦发现未认证的注册，侧车拒绝其整个 bundle，撤下该包的所有行，向插件管理界面报告原因。启动时和运行中注册适用同一规则。Rust 只持久化已接纳的工具策略，忽略旧 P1 写入的 step-admission 记录；已经登记的工具守卫仍按原规则处理。注册发生在 Node 模块加载之后，撤下行不能回滚模块自行发起的外部副作用。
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
  `storage/*`、`log`。开发构建使用 `llm/open`、`llm/next`、`llm/close` 传递模型流，发布默认策略待 D6 确认。

## 5. 安装、分发与信任

### 5.1 运行时与 profile

- dsh 运行时来源（D1）：由 atomcode 锁定一个经过一致性测试的组合（`@deepseek-ai/dsh-*`、
  对应的 `@deepseek-ai/cordis` 和依赖锁文件），首次启用时下载到
  `<product>/dsh/runtime/<version>/<payload-sha256>`。首版不提供用户覆盖版本的配置，认证范围只有这一个组合。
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

- daemon 按会话查询侧车的浏览器模块清单，由 Rust 复核当前 profile、内容授权和入口文件后分发客户端源码。
- WebUI 起一个 iframe 隔离 realm，加载 dsh 的浏览器 kernel（React + `ui-slots` +
  `ui-renderer`），宿主和 iframe 之间用 postMessage 桥。
- 只承接一份明确的 slot 名单（工具卡片、已结束回合的尾部卡片、右侧栏面板、设置卡片、输入框上方 band）。
- 正向验收：一个原版 dsh 工具卡片能显示、能交互，刷新页面后仍然指向正确的会话和调用。
  负向验收：名单外的 slot 显示 unsupported。

**P4 交付之前**，只有浏览器部分的插件在两个前端都标为「不支持（需要浏览器界面，尚未
实现）」，不标成「仅 Web」。P1 期间先用一张原版工具卡片验证宿主契约（见 §10）。

### WebUI 生态兼容的扩展验收

P4 的卡片验收覆盖了一组插槽。扩大兼容范围时，按锁定 DSH 版本的公开契约验证下列能力；每项记录实际通过的插件、版本、入口和仍缺的依赖。

| 能力 | 验收条件 |
| --- | --- |
| 平台模块 | 从该版本 Web shell 的 `PLATFORM_MODULES` 构建共享模块表。不同插件能在同一渲染环境中使用一致的 React、React DOM、Cordis 和上游 UI 库。 |
| 插槽与生命周期 | 覆盖根级、会话级、按键和列表插槽，以及第三方插件贡献的子插槽；验证排序、切换会话、卸载和撤销信任。`shell.overlay` 还须验证点击穿透、拖动和审批界面优先级。 |
| 浏览器服务与资源 | 按插件实际声明解析 locale、connection、remote、命令等服务；验证注册与释放、依赖缺失时的具体诊断，以及静态资源和受权插件路由。路由和消息只能到达对应插件、会话及当前侧车。 |
| 宿主服务 | 模型请求经 CodingRuntime 处理，核对用量、取消和重载；访问凭据单列授权与测试。占位服务不能计作已支持。 |
| 组合与升级 | 用原版工具卡片、跨包设置贡献、全局覆盖层三类用例验证，记录插件自己看到的事件及用户可见结果。锁定版与候选版分别运行；支持状态按功能区分。 |

`dsh-pet@0.4.9` 是覆盖层与跨进程服务的代表用例：验收用户安装、授信、拖动、真实回合状态联动、撤销后界面及路由移除。它的 Electron 桌面窗口、余额和聊天功能各自验收，其他插件通过公共契约接入。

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

两轮评审后的建议如下。D1、D2、D7 已确认，D4、D5、D6、D8 待确认：

| # | 问题 | 建议 |
|---|---|---|
| D1 | dsh 运行时来源 | **已确认（2026-11-22）**：atomcode 管理并锁定 dsh、对应的 Cordis 和依赖锁文件；首版不提供用户覆盖版本的入口，认证范围只覆盖这一个组合 |
| D2 | Node 依赖 | **已确认（2026-11-22）**：Node 24 是 dsh 功能的**可选**依赖，只在启用 dsh 时检查，atomcode 的常规启动不依赖它；P0 用已验证的 `24.22.3`；首版按需提示安装，不打包 Node |
| D4 | WebUI 浏览器部分 | 做。用户目标明确包含 WebUI；交付放在 P4，但在 P1 提前验证一张原版可交互卡片，避免最后才发现宿主契约不匹配 |
| D5 | Rust 侧代码落位 | 沿用现有 crate：传输与进程管理放 capabilities，runtime 接入放 coding，前端共享的插件配置契约放 host-api；不新建 leaf |
| D6 | 反向 `llm` 缝 | 开发构建默认关闭。已信任的包可按内容摘要单独授权使用会话模型；正式发布的默认策略仍待确认 |
| D7 | 插件事实的持久化格式 | **已确认（2026-11-23）**。仅在首次持久化中立扩展事实时提升该会话的读者版本。原分支使用 v16；集成 v5.3.0 后，v16 用于工具图片侧车，扩展事实使用 v17。用真实 v15、v16 读者分别验收同版本普通会话可恢复、扩展会话标为 `needs_newer_version` 并拒绝恢复。见 §4.3 |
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

### P1 交付后的自审与 P2 决策

P1 完成后，按上表及 §4.2、§4.4 核对产品入口和失败路径。自审须给出可复跑的证据，
单列仍依赖测试夹具或临时打包的项目，并记录未通过项及其用户影响。对实际交付的 diff
复查授权、侧车断线、工具替换、会话权威及双端行为。基于审查结果给出 P2 是否继续的
建议，留待用户决定。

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

**后续跨进程和 Loader 验证**

- Rust transport 的真实子进程用例覆盖反向请求、嵌套取消、并发请求隔离和断线。CodingRuntime
  验证了真实侧车执行、退出后撤回工具，以及启动或逐步解析失败时继续使用原生工具。
- CLI 的 npm install / uninstall 已走锁定版本的 DSH plugin-manager。独立临时产品目录的端到端测试
  从官方 npm registry 安装 `dsh-integrations-plugin@0.3.1`，验证内容授权，并在卸载后断言
  manifest 的依赖、bundle 选择与原授权记录都已移除。管理进程不装载用户行。
- 已安装的两个 npm 包用原版 profile patch 进入真实 Loader。集成测试逐个断言 ACTIVE、
  PENDING 和取消选择后的卸载状态。受保护行的组合检查另有回归用例。
- 产品运行时用真实 Node 侧车验证了同一插件的三次启动：未授权时没有导入，授权后插件被导入且其 prompt 到达模型请求，修改插件文件后再次启动不会导入。打包后的侧车握手可报告真实 npm 包的 active / pending 状态。
- 当前侧车为每个 selection 中的注册项签发仅该 selection 有效的实例 ID。执行按实例 ID
  定位，DSH 在实际调用前再次从原 selection 校验注册身份。测试在 pre-execute 等待期间
  替换同名工具，以及用同一 definition 对象重新注册，旧调用都无法执行替代实现。
- 原生 DSH pipeline 的 serviceAsk 在缺少 agent 时直接拒绝，即使提供 approval 服务也一样。
  独立 DSH 工具现在使用 pipeline 的 prepare / dispatch / complete。prepare 捕获 ask 并跑完
  单调守卫；Rust 使用现有审批请求展示工具、调用 ID、参数和原因。拒绝会丢弃准备好的调用，
  允许后按一次性 handle 调度。已验证拒绝和允许各只发出一次询问，以及 wrapper 无法替换
  已批准的参数。这里的 handle 属于侧车，只适用于在侧车执行的工具。

- Rust 与锁定侧车的跨进程测试 `pinned_pipeline_dispatches_a_host_grant` 已覆盖原生工具回调协议。Rust 只接受 grant ID；额外参数与重复消费均被拒绝。测试使用绑定到调用的 Rust 闭包。侧车单测另行验证了 post-execute 脱敏后只返回处理过的 content。
- `dsh_runtime_only_imports_the_approved_bundle_contents` 已覆盖产品原生工具。对工作区外的真实写入，原生审批与 DSH 询问合并为同一条请求，拒绝后文件不存在，批准后写入。原生读取的内容经过插件脱敏，再进入模型请求。侧车在实际读取后退出，模型收到结果未确认。同一 runtime 重新加载已批准的包后，下一次读取仍会脱敏；包内容发生未授权变更时，原必需策略继续阻断读取。
- `webui/scripts/dsh-management-e2e.mjs` 在本机 Chrome、认证 daemon、独立产品目录和公开 npm 源上走通了设置面板的安装、信任、撤销信任、卸载。TUI 与 daemon 从同一实现读取内容授权和当前进程内的运行时状态。
- 浏览器探针 `webui/scripts/dsh-card-e2e.mjs` 在真实 Chrome 中将两次工具调用依次交给 WebUI 的 iframe 宿主组件。原版 `dsh-devkit-plugin@0.3.0` 的 checks 卡片两次都可点击展开，显示各自的参数与结果。模块和调用数据由测试提供；daemon 分发及会话刷新仍待验证。

**仍未验证**

- 自定义影子 factory 已验证单请求驱动，见本节最后的 ACP 原型。创建事务回滚、并行输入、resume 和插件只初始化一次仍待验证。
- 信任覆盖安装包、核验过的依赖内容和用户配置补丁。通过 AtomCode 修改安装或信任时，先让正在使用该配置的侧车退出。用户自行修改正在运行的 Node 模块文件超出这项保证。
- CLI 已用临时 Git 仓库验证固定 commit 安装。首次安装报告待授权 key，脚本未执行；显式允许该 key 后脚本执行。远端 Git 托管和跨版本分发仍待验证。

### P1 自审与阶段决策（2026-11-23）

**审查范围为 P1 的审批、故障恢复和双端管理。** 审查对象是基于 `46095d285` 的 `feat/dsh-p0` 工作树。P1 的工具执行与审批仍由 CodingRuntime 持有，检查工具是否实际开始使用现有会话日志。P1 没有引入影子会话或新的会话写入者。

| 范围 | 验收证据 |
| --- | --- |
| 安装与信任 | 真实 TUI 伪终端和 Chrome 设置页分别完成索引、安装公开 npm 包、信任、撤销、卸载。Chrome 经认证 daemon 读取测试进程提供的 HTTPS 索引。固定 Git 提交的安装另用本地仓库验证。 |
| 配置与工具 | 上游 Vitest 覆盖缺服务、引擎约束、受保护行、配置补丁和旧工具实例许可。即使用户补丁再次引用被拒 bundle 的模块，该层也会被拒绝。真实 runtime 测试在不同 step 检查工具新增和撤回后的模型 schema。 |
| 审批与结果 | 真实原生写入验证询问合并、拒绝和批准。读取验证文本和图片的脱敏；侧车在执行后退出时扣留原始结果，日志保留已发生的工具开始事件。 |
| 晚注册与撤销 | 策略发布以 Rust 记录必需角色、推进许可代次并确认作为生效条件。Rust 测试区分发布前取消和确认丢失，实际 Rust/Node 路径覆盖启动后注册、断线阻断和重新授权恢复。通过管理器撤销信任时，已装载该配置的侧车在命令返回前退出；后续步骤由同一 runtime 在退避窗口后重新核验配置并启动侧车。 |
| 驱动与浏览器 | headless 和 ACP 分别对本地模拟模型发起真实请求，请求同时包含插件 prompt 与工具 schema。原版 devkit 卡片在 Chrome 中两次展开并显示对应调用数据。卡片测试使用本地传入的模块与数据。 |

查询 `describe_self` 的 `operations` 时，DSH 宿主从当前 profile 读取包名，从本 runtime 的侧车状态区分实际已激活行的包，并给出 CLI 安装、授信和撤销命令。尚未授信的包仍可列出；查询本身不导入包代码。插件配置值与侧车错误原文不进入该回答。

**P1 验收边界。** 此阶段使用预先构建的锁定侧车。首次安装、归档校验与发布进展见下文「P5 每日一致性矩阵」，真实聊天历史中的卡片和刷新恢复见「P4 工具卡片浏览器内核」。Node 权限模式的默认值仍待兼容测试；信任插件意味着授权它运行 Node 代码。

**P1 复审修复。** 此前的实现在安装锁竞争、无关包更新、侧车退出、pre-step 分类和原生 wrapper 提前返回时都可能产生错误行为。修复后的验收如下。

| 项目 | 行为与回归 |
| --- | --- |
| 信任边界 | 授权绑定包内容、已解析的依赖边与内容、用户 profile 补丁。安装或移除第二个 npm 包后，第一个包继续受信任。旧实验版摘要需要重新确认一次。 |
| 跨进程管理 | Chrome 经 daemon 安装第二个公开包时，另一进程中的真实 TUI 保留同一会话历史，下一轮模型请求继续包含 DSH 工具。单独的 runtime 用例让另一进程持有安装锁，启动期间原生读取仍按 PreToolUse 的 updatedInput 执行。 |
| 策略恢复 | 有界退避，在后续 step 重连；generation 变化使旧许可失效。原生读取后侧车崩溃时只报告结果未确认，日志保留一次执行。已批准的策略恢复后，同一 runtime 的读取重新脱敏；未获重新授权的修改明确报出缺失策略所属包。 |
| 上下文注入 | 按包名和版本查认证清单，再校验入口路径、SHA-256 和加载函数身份。未认证的 step 监听器导致其所属 bundle 被拒绝。P1 缺少 agent 服务时 time-context 仍为 pending。 |
| 执行真实性 | wrapper 自行返回成功时，Rust 拒绝结果，未启动原生 body 的调用没有 ToolStarted；无适用策略的原生工具仍可复用已确认的执行结果。 |
| prompt 与审批 | step 装配从一次 RPC 取得目录变化和 prompt 片段，由当前作用域的 SystemPromptSvc 排序并渲染。DSH 强制询问的原因说明授权仅限本次调用。 |

**阶段结论。** 锁定组合已通过 P1 验收。此前三个 Rust crate 的 4419 项常规回归是在最后两轮修复前运行的。最后一个阻塞修复后，coding 与 capabilities 的常规 nextest 回归 4049 项全部通过，默认跳过 23 项，其中依赖预构建侧车的 5 项 DSH 测试另跑全部通过。harness 的 370 项由复核方另行跑通。DSH Vitest 通过 32 项，另有 3 项 P2 原型用例跳过；编译门和格式门通过。

P2 的首个产品验收用例为真实插件的 `followup(); await whenIdle()`。分别覆盖批准、拒绝、运行中取消，以 CodingRuntime 的事件日志核对回合数和终态，检查取消后同一会话能继续使用。持久化交付按 D7 的读者兼容性用例验收。

**保留的运行成本。** daemon 仍为每个启用 DSH 的 runtime 启动独立 Node 进程；装载受信任代码的进程保留配置变更监测。跨会话共享侧车涉及插件进程内状态隔离，当前阶段未验证该方案，也没有并发容量结论。

### P2 自定义 factory 单请求原型（2026-11-23）

锁定 DSH 的原版 headless 插件经真实 AgentRegistry 创建影子 agent，调用 followup 并等待 whenIdle。测试 factory 把已批准的文本请求发给实际 atomcode ACP 子进程；测试控制审批答案和本机模型响应。运行时的回合数由独立产品目录中的 AtomCode 事件日志核对。

| 场景 | 观察 |
| --- | --- |
| 批准 | 审批未决、模型未返回时等待均未提前结束。AtomCode 日志只有一次 turn_start 和一次 request_header，插件正常退出。 |
| 拒绝 | DSH 发出一次 inbox/discarded，插件结束等待；AtomCode 无回合、无模型请求。 |
| 运行中取消 | 模型收到请求后发送 ACP 取消，插件等到 aborted 终态。同一影子 agent 和 ACP 会话再批准一条输入，第二回合正常结束。 |

启动列表不含 DSH AgentLoop，影子日志也没有 step/start、request/header 或 assistant/attempt。原型复用上游 inbox 数据结构。它只验证一个在途输入，通过 ACP 显式映射到一个会话，使用测试控制的审批和最小回合投影。产品审批、生产侧车反向 RPC、并发、崩溃与持久化恢复仍需单独验证。本次含原型的 Vitest 共 9 个文件、31 个用例通过。

### P2 首段产品接入（2026-11-23）

新建且有持久化绑定的主会话可向受信任插件派发一次 `agent/created`。监听器拿到的影子 agent 支持纯文本 `followup`、等待其驱动请求结束的 `whenIdle`，以及取消自己发起的请求。审批经过真实 driver 请求通道；提交时由 CodingRuntime 检查 generation、目标会话和当前回合，只有实际的回合终态才能解开已开始执行的等待。只有该侧车发起的在途回合可由它取消。

首段保留只读会话标识，插件事实和历史投影在 D7 阶段接入。冷恢复和侧车重连期间暂不补发创建事件，避免重复触发启动请求。已有回合中的 followup 暂时返回 busy；排队、steer、成员和作用域工具均留待后续验收。

生产链路的回归位于 `runtime_criteria::dsh_followup_waits_for_approval_and_the_runtime_terminal`。用例通过临时受信任 bundle 挂载锁定源码中原版的 `command-goal`；测试适配器提供它依赖的命令与 goal 服务。三个场景分别检查用户拒绝、插件取消已进入模型的回合、取消后由上游命令发起下一轮。另测侧车在等待审批时退出，旧请求关闭、迟到的批准失效，原生输入仍能完成。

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

### P2 第二段：插件事实与冷恢复

主 agent 的影子会话现经反向 RPC 将插件事实追加到 harness 日志。会话租约下的同步写入成功后，宿主按序确认，工具派发才能返回。v5.3.0 集成后，首次写入扩展事实前先将索引的最低读者版本提升至 v17。若进程在索引提交后、日志写入完成前崩溃，该会话可能保守地保留 v17。普通旧会话保留 v15，新建普通会话采用含工具图片侧车的 v16。兼容验证从 AtomCode 提交 46095d285 和 ac04d5254 各自的锁文件编译 v15 和 v16 读者。它在更新索引后逐条核对普通会话恢复出的用户与助手消息；对插件事实和带扩展来源的注入分别核对目录标记及拒绝恢复的错误。旧版拒读后，当前读者再次打开会话并检查原事实。

冷恢复把撤回后仍有效的 DSH 扩展事实作为 seed 一次交给会话构造器，随后发布一次来源为 `resume` 的创建事件。测试入口及独立旧读者的构建方法见 `integrations/dsh/README.md`。该用例覆盖插件事实；下一节另列主会话原生事件的验收范围。成员会话仍待验收。

主会话的侧车换代按 resume 创建新影子。会话日志发布锁串行化撤销和旧代写入，插件事实只由当前代提交。跨进程用例把同一工具的第二条事实先发，再发第一条并重复提交第一条；宿主按原顺序各写一次。侧车在回传工具结果前退出，宿主记录调用失败，替换侧车读回两条事实，工具只执行一次，旧代请求被拒绝。侧车按调用回传 `factsThrough`，宿主扣留引用未确认序号的结果。另一个并发用例验证两个调用的归属和确认独立。同一用例从冷恢复的运行时执行 `undo_to_turn`，确认影子在下一条用户输入前已重建，撤回的事实从插件视图消失。

### P2 主会话的原生对话历史

侧车用宿主日志序号读取增量，空闲时等日志或 agent 状态通知。恢复时先依照日志顺序合并原生事实和插件事实，再构造 DSH 会话。原生镜像的同步发布不会触发反向提交。用户输入、注入文本、助手回复和部分回复、工具调用和结果、回合与 step 边界均有对应事件。请求头只投影日志中可确认的模型与系列信息。取消保留观察者可见的历史，以 `atomcode/interrupted` 记录该次输入是否撤回；针对会话的 rewind 仍会重建影子。

原生 agent 的工作与停止状态经宿主状态变更通知传给插件。即使这轮由用户发起，工具中的插件也能观察到 `running`，其 `whenIdle()` 在原生回合结束后才完成。

真实插件验收比较普通工具回合及取消回合在运行中和冷恢复后的事件类型、内容、消息 ID、顺序和 surface 标记。原生事件的实时 envelope 由 DSH 在 append 时打时间戳，冷恢复使用宿主日志时间。图片当前以媒体类型标记显示，附件服务、压缩与消息改写后的 DSH 模型上下文投影仍待实现。

### P2 主会话工具作用域

共享工具目录按名称挂载代理。构造模型请求时，Rust 传入当前会话 ID，侧车用对应影子 agent 解析本 step 的工具；Rust 用解析结果中的描述和参数生成请求。准备、审批后复核和工具体执行沿用这次选择绑定的 agent 和实例。主会话可以用同名局部实现覆盖 DSH 全局实现。

判据覆盖真实侧车在主会话中向模型提供局部 schema 并执行相应实现。另一个侧车测试同时解析主会话和未挂影子的成员 ID，验证后者只拿到全局工具，同名调用执行全局实现。成员的真实团队回合见下一节。

### P2 成员会话的工具与日志

DSH 侧车在同一个 agent 注册表中为每个已挂载成员建立独立的会话、工具作用域和事实序号。两个 agent 可同时为同名工具提供不同的定义与实现。成员卸载时，其历史订阅和待执行许可随之失效。原生存储沿成员自己的会话租约追加事实，只有对应租约成功写入才能确认；成员移除后该确认也失效。

侧车按宿主的持久化 agent 实例挂载和卸载成员。宿主先订阅生命周期事件，再同步当前注册表，以覆盖 DSH 挂载前已经恢复的空闲成员。每步组装工具时，成员只能取得其角色允许且宿主当前已启用的名称；局部工具定义和执行实例由本 step 的 DSH 选择决定。成员事实使用独立序号和会话租约。成员影子的 `followup()` 在宿主界面按目标成员逐次审批。批准后由该成员的原生 agent 执行独立回合，`whenIdle()` 等到该请求结束。成员调用 `cancel()` 可以撤回等待中的审批或取消已开始的插件请求。真实侧车测试覆盖拒绝、撤回审批、运行中取消，以及取消后再次批准；同时检查成员输入和回合终态的日志归属。

影子 agent 的文本 `inject()` 现经 CodingRuntime 投递到对应原生 inbox。空闲时上下文留在队列；工具执行期间注入的内容，在同一回合的下一次正常请求前写入日志。成员端到端用例同时核对回合号、可见性与 provider 输入。DSH 发起的回合审批可以跨越前台回合结束，按请求 ID 关闭。

文本 `steer()` 使用独立的单次审批。主会话和成员空闲时，批准的输入启动新回合；在普通回合运行期间获批的输入可由下一步领取。主会话的真实侧车用例由插件监听第一条原生输入，再发第二条 steer，检查两条输入的回合号相同、provider 恰好被调用两次。成员用例分别覆盖空闲和运行中两种投递。未领取的输入可以单独撤回；已并入他人回合的输入不能借其回执取消原回合。上游的三个拒绝用例确认，被本次 step 领取的输入随拒绝结束；钩子运行期间后来进入队列的 steer 和 inject 留给下一次唤醒。真实宿主的 step 准入验收见下文。

真实侧车用例 `dsh_team_member_executes_a_private_tool_and_recovers_its_own_facts` 由 lead 派出两名 explorer。用例关闭内置 web 服务，由测试插件在成员作用域注册角色允许的 `web_fetch`，验证工具体执行、成员独立落盘、主会话看不到这一定义。停止其中一名成员后冷恢复，另一名成员能读到原事实、再次调用同一工具，已停止成员没有恢复。

### P2 已认证的 step 上下文注入

Loader 与影子工厂共享同一组隔离的 agent、会话和投影注册表。已认证的 `@deepseek-ai/dsh-time-context@0.2.2-rc.3` 能在首步和后续 step 的原生模型请求前追加文本。宿主检查回复、确认关联事实，将注入按「本次领取的输入、插件追加内容」的顺序写入原生会话。日志保留插件消息 ID 与 source，供投影恢复刷新间隔。v5.3.0 集成后，首条此类注入将该会话的读者版本提升至 v17。

真实侧车用例 `dsh_certified_time_context_reaches_the_model_once_across_resume` 安装已发布的插件，断言 UTC 时间文本出现在 provider 请求内，并验证冷恢复后的第二次请求仍只对应一条时间注入。缺少影子 agent 的宿主仍按 P1 规则拒绝注册准入监听器的 bundle。追加接口当前只接纳一块文本，附件沿用媒体类型标记。钩子失联或超时时跳过这次可选注入，每代侧车首次失败写诊断日志。

上游 `agent-loop/tests/contract-regressions.spec.ts` 还定义了两个 turn-stopping 判据。监听器在即将自然结束时调用 `steer()`，上游会继续同一回合；监听器抛错时，当前回合报错，后续回合仍可运行。宿主接入这一钩子时，需要区分监听器明确抛错和侧车失联，并验证人在结束边界批准或拒绝 steer 的时序。

宿主现通过原生 `TurnStopping` 在无需继续请求时派发 DSH 通知，按当前 agent 和回合等待监听器及关联事实确认。监听器明确抛错会让该回合以 `InternalError` 结束。宿主取消本回合时取消在途通知；观察接口断线或超时时继续原生结束流程。真实侧车用例覆盖最后一个 step 结束后的通知顺序、监听器抛错及随后的正常回合。结束监听器同步调用同一 agent 的 steer 时，宿主为当前会话与回合分配临时 ID。监听器正常返回且其事实得到确认后才显示审批。批准的输入经 CodingRuntime 加入该 agent 的队列后，原回合继续；拒绝则让它正常结束。回合取消、侧车断线或监听器抛错都会关闭这次等待。侧车通知的两秒超时只约束插件响应，用户可以在两秒之后作决定。主会话端到端用例分别检查批准、拒绝、取消后的回合日志和失效审批；成员用例检查追加输入与原输入的回合号、审批目标和成员自己的日志。

### P2 原生目录中的 DSH 文本命令

侧车加载锁定版本的 DSH commands 服务。它按影子 agent 解析命令，在注册变化时向 Rust 发布该会话的名称、说明、参数提示和实现实例编号。宿主只接纳当前影子代的更新，忽略迟到的旧目录版本。原生目录保留已有名称；成员局部命令只在该成员的目录中出现。使用目录订阅的前端会收到更新的 agent 描述。同名实现被替换后，旧命令引用执行会失败。

文本调用走 DSH 的 commands.execute。插件写入的 command/run、command/done 和处理器中的事实沿该会话的确认协议落盘。真实侧车验收覆盖两个成员调用同名私有命令、事实写入各自日志、热替换通知、已取得的旧引用失效，以及纯命令不调用模型。当前原生命令桥接只公布文本输入能力。WebUI 在同步会话中经 daemon 查询绑定主会话的插件命令。执行时同时核对会话、runtime 代次和命令实例，保留原始参数空白；失败原因显示在会话中。分层测试中，真实 DSH 侧车用例检查可见性、旧实例失效、日志和零模型调用；Chrome 通过模拟 HTTP 服务在桌面和手机宽度检查键盘、鼠标、替换时报错及重新选择后成功。整链用例在临时目录启动 TUI，先从终端执行命令，再用该 TUI 签发的登录链接打开 Chrome，在同一会话发现并执行真实插件。独立聊天模式在已有运行中回合时也能发现、执行命令；空闲独立会话的文本命令与审批边界见下文。

### P2 必需的 step 准入

有影子 agent 的宿主在握手时声明支持 step 准入。未获得追加注入认证的监听器必须参与当前 agent 的准入。Rust 在确认注册前持久记下包、行和角色。旧 P1 曾经误记的注册没有执行过，继续忽略。新记录使用独立角色。运行中新增的准入策略使此前取得的准入结果失效。宿主在调用模型前校验会话、回合、step、侧车代次和策略版本。

插件拒绝、抛错、超时、侧车断开或持久记录对应的监听器缺失时，该请求无法到达模型。侧车缺失时，已经接纳的守卫在冷启动后仍然生效。只安装认证的上下文注入器时仍沿用可选注入语义。当前支持保留已领取输入、追加文本和请求新的消息序列；改写已领取的输入会使该次准入失败。由于任意监听器可以根据 agent 动态决定是否拒绝，守卫失联时对整个已启用它的 profile 保守阻断。

真实侧车验收记录两种时序。启动时已注册的守卫能拒绝一次输入、放行下一次；抛错、超时、主动退出和冷启动缺失均保持模型调用计数不变。注册发生在 prompt 组装期间时，已经准备的请求会被阻断，后续请求由新守卫决定。缺少影子 agent 的宿主仍拒绝该 bundle，既有的原生工具照常运行。

### P2 独立 WebUI 的运行中命令

独立聊天的每次 `/chat` 请求都启动自己的 CodingRuntime，并在回合结束时关闭。daemon 的活动请求注册表按规范会话 ID 提供该 owner 的句柄。同步页面与独立页面分别指定目标，未绑定、已取消或结束的独立回合无法借用同步会话的句柄。标记为需要本人确认的审批，在独立客户端没有应答路径时拒绝；有应答路径时，即使当前模式是自动模式，也须取得本次答复。

真实 Chrome 用例在同一 daemon 中打开两个会话。第一个由 TUI 持有。第二个经独立 `/chat` 启动，在本地模型等待期间执行插件命令。使用第二个会话的实例调用第一个会话失败；第二个回合结束后再用该实例也失败。

空闲独立会话在用户打开斜杠菜单时，按原工作目录恢复已有会话并取得原生租约。浏览器用菜单 ID、会话 ID 与插件命令实例执行一次。用户改发普通消息时，daemon 先等待闲置菜单释放租约，再接纳聊天。首次恢复后给侧车 3 秒发布命令；菜单最长保留 90 秒。WebUI 通过命令执行的 SSE 流接收审批，用户可批准一次、拒绝或取消整个命令。每项审批绑定菜单、会话、原生请求和 runtime 代次，答复消费一次。无互动通道的调用仍默认拒绝。插件命令获批启动的原生回合可以通过同一 SSE 流展示 `request_user_input`。每次答复还校验请求种类，结构化回答须匹配原生请求 ID。真实 Chrome 用例覆盖空闲执行、重发旧菜单失败和放弃菜单后继续聊天；执行纯文本命令前后的模型请求数相同。另一个用例在 bypass 模式下从空闲命令调用 `followup(); await whenIdle()`，确认无人应答时等待正常结束，模型请求数保持不变。


浏览器审批的端到端用例使用原生会话、真实侧车和计数的本地模型。插件调用 `followup(); await whenIdle()` 后，批准一次产生一个模型请求，页面从会话日志刷新并显示获批输入。拒绝、取消及等待期间的模型请求增量均为零。用另一会话 ID 答复或重发已消费的答复返回 HTTP 409。


空闲命令的结构化问答用例由受信任的 DSH 命令调用 `followup()`，经人批准后，本地模型调用原生 `request_user_input`。Chrome 在原有问答卡片填写单题、按顺序填写两题或跳过整组，再检查模型收到的工具结果。测试在正确答复之前分别发送错误会话、审批答复和错误请求 ID，正确答复后重发一次。插件直接调用 DSH 的 `ctx.userQuestions.ask()` 通过下述 P3 用例单独验收。

### P3 主会话的阻塞式问答

宿主在握手时声明问答能力。侧车在影子 agent 所在的 Cordis 作用域挂载锁定版本的 `dsh-user-questions`，通过它的 `user-questions/request` 监听器接原生问答。Rust 按主会话 ID、影子代次与 runtime 生命周期路由请求，会话级取消和单次 RPC 取消都能结束等待。返回插件前，桥接按照原问题 ID 组装答案，核对选项、数量及固定审批选项范围。用户跳过问题时，调用方收到 `ASK_CANCELLED`。

当前公布的能力为 `userQuestions.blocking`。每次支持一至四个不同 ID 的问题。带超时并允许事后补答的 `askTimed()`、无绑定会话的调用，以及委派成员向人提问均不在这一能力范围内。

### P3 插件的 domain 存储

受信任的 bundle 可以注入锁定版 DSH 的 `storage` 和 `storageDomain`，通过
`ctx.storage.domain.open(spec)` 打开命名 domain。DSH 负责打开时的 schema 校验、内存视图与变更通知；
AtomCode 通过 `storage/kv` 反向 RPC 读取或提交数据。每个 domain 在产品用户目录的
`dsh/storage/` 下有独立的数据文件与进程间锁。每次变更在锁内读回当前版本，合并后原子替换。
普通读取和删除不存在的记录保留旧版本戳。提交结果不确定时，当前 handle 报 `unknown-state`，
插件须关闭并重新打开后检查数据。

同一用户目录下的 TUI、daemon 和不同会话共享这些 domain。两个侧车写不同键时保留两份数据；
同一键以最后提交的值为准。已打开的 DSH domain 使用本地内存视图，重新打开才读到另一进程的变更。
插件数据独立于会话事件日志，rewind 会保留它。当前介质采用整单元版本和原子替换，
包括请求 `per-record` 布局的 domain。逐记录文件备份、替换存储后端、跨进程变更通知不在本次兼容范围。

可复验入口为 capabilities 的 `upstream_storage_contract`（Unix 上设置 `DSH_SOURCE`、
使用 Node 24 和已复制 spike 的锁定源码，启用 `dsh,plugin`），以及
`concurrent_domain_commits_keep_unrelated_records`。前者直接运行上游的 18 个 KV 契约，
并覆盖写入回执丢失；后者并发写入 32 个不同键后逐项核对。
端到端用例 `integrations/dsh/verify-web-command.py` 用同一个已信任插件，先在 TUI 写入
`tui`，同步 WebUI 命令检查该值并写入 `browser`，随后独立会话的空闲命令在自己的
runtime 打开该 domain、检查 `browser` 并写入 `idle`。

### P3 插件直接请求一次审批

主会话的受信任插件可在进行中的回合调用 `ctx.approval.request({agent,toolName,callId,reason,signal})`。
锁定版 `dsh-user-approval` 负责校验回合、应用 DSH 的 `ask/never` 策略并追加
`approval/asked`、`approval/decided`。交互决定交给 CodingRuntime 的原生 requester。
Cordis 会在服务被调用时切换到消费方的上下文，因此桥接把该服务的 request 绑定到宿主实例；
插件优先注册的 answerer 也无法代答这条宿主审批。

原生请求 ID 由 Rust 分配，DSH 的 callId 用于关联工具和审计。在回合结束、用户撤销或
侧车换代时，旧决定不能给后续调用授权。当前服务只向主会话派发，成员请求返回
`unavailable`。用户同意仅得到 `allowed-once`；显式拒绝为 `rejected`，插件通过 signal
撤回为 `cancelled`。工具返回前，成对的 DSH 审计事实通过会话写入屏障。此决定不携带
`tool/runNative` 许可。文件或 shell 服务仍须把实际参数交给 AtomCode 对应的工具策略检查。

运行时验收为 `dsh_direct_approval_reports_one_decision_and_commits_its_audit_pair`。
真实插件尝试优先代答，测试依次给出拒绝、允许记住、插件撤回和再次允许，核对每次均有独立请求，
模型收到对应结果，日志中的 ask 和 decide 具有相同 ID 且先于该调用的工具结果。

撤回沿用原生 runtime 的请求 ID。TUI 在请求关闭时撤下对应面板，包括没有独立原生
`Asked` 事实的面板。独立 WebUI 的 `/chat` 在等待 HTTP 答复期间也接收 runtime 的撤回通知，
注销旧路由并按原顺序处理已经到达的事件。浏览器只移除同时匹配 call ID 和 approval ID 的卡片。

### P3 工作目录读取

`workingDirectory.read` 提供 `ctx.workingDirectory.get(session)` 和 `ensure(agent, signal)`。
影子创建时，Rust 按原生工具使用的顺序选取目录：先取 agent 自己的 cwd，再取当前
CodingRuntime 装配的目录。DSH 会话头中的 cwd 使用原生会话头的原始绝对路径；
没有该字段时填入这次挂载的目录。同步的 `get` 只读当前绑定，`ensure` 通过反向 RPC
让该 agent 的原生文件系统确认目录存在，并在返回前核对影子代次。已撤销的 signal、
失效的会话对象、目录不可用各有回归用例。

AtomCode 的 `/cd` 仍由 CodingRuntime 执行；重建后的插件读取新目录。插件直接调用
`workingDirectory.set` 当前返回 `WORKING_DIRECTORY_UNAVAILABLE` 并提示使用 `/cd`。
生产跨进程用例为 `dsh_working_directory_follows_native_cd_and_is_independent_of_node_cwd`。
`p3-working-directory.spec.ts` 在测试宿主上运行锁定版原始 `working_directory` 工具，
核对主会话和成员各自的目录及撤销后的行为。此项只验收目录读取，文件内容读写与 shell 执行另行验收。
真实前端用例 `integrations/dsh/verify-web-command.py` 在 TUI、同步 WebUI 与独立 WebUI
三次执行插件命令，分别将读取和校验得到的目录与测试创建的项目目录比较。

### P3 文件读取的原生实现进度

原生 `FileSystem::read_byte_range` 从指定偏移读取至多指定字节数，保留二进制内容；
`read_bytes_bounded` 多探测一个字节，区分刚好读完和超限。原生 `read_file`
已使用此接口，即使文件在元数据检查后增长，解码器收到的数据仍受 64 MiB 限制。
回归覆盖零字节预算、恰好达到上限、跨 EOF、稀疏文件中间的窗口及工作区外路径。

启用文件读取的宿主与侧车协商 `fs.read-bytes` 和 `fs.read-text`。影子操作内
可以使用 `resolve`、`readBytes`、`readByteRange`、`readText`，以及下述 `stat` 和 `streamText`。目标绑定在当前会话和影子代次。
Rust 将显示路径、规范路径、读取方式和窗口交给该 agent 已挂载的原生 `read_file` 策略链；
执行时再次核对工具实例、文件系统和规范路径。嵌套读取的审批有独立的调用 ID。
模型会话和工具完成记录由外层调用维护。

结果过滤器看到 UTF-8 文本或转义后的二进制表示。原生工具返回成功且最终内容保持原样，
Rust 才通过 RPC 交付原始字节；经过替换的结果会让调用插件收到 `FS_PERMISSION_DENIED`。
策略插件与调用插件共享受信任的 Node 进程，这一返回值约定不提供进程内隔离。
整文件读取和单窗口读取均沿用原生 64 MiB 上限。文件变更和 shell 的覆盖范围见下文。

跨进程用例 `dsh_fs_bytes_require_native_approval_and_a_releasable_result` 覆盖
敏感文件拒绝、批准后二进制区间精确返回、审批期间取消并撤下面板、结果替换及超限错误。
`p3-filesystem.spec.ts` 覆盖 UTF-8 解码、二进制文本拒绝、撤销与旧目标失效。

真实前端用例 `integrations/dsh/verify-web-command.py` 从 TUI、同步 WebUI 和独立 WebUI
运行插件斜杠命令。命令从工作区读出 `A字B`，并核对“字”的 UTF-8 编码的前两个字节。

`fs.stat` 通过当前 agent 的原生 `read_file` 策略链返回元数据。目标不存在或路径中间经过
普通文件时返回 `undefined`。权限错误和取消向上传递。版本包含文件身份、长度、修改和状态变更时间，
同样大小、同样内容的新文件也会使旧版本失效。真实侧车用例校验文件替换、目录和两种路径缺失。
锁定版 `agent-instructions` 的 `findProjectRoot` 已用桥接服务验证向上查找和权限错误传播；
该用例覆盖项目根发现。读取正文使用 `streamText`。首次迭代时经过原生策略读取完整快照
（上限 64 MiB），随后按 64 KiB 分块解码 UTF-8。提前结束迭代会停止交付后续文本；
未开始迭代时不读取文件。首次读取仍需要整份快照的内存，以便策略识别跨块敏感内容。

影子 agent 支持插件编辑 `inbox.nextStep`。修改写入会话的扩展事实，下一次原生
step 提取待注入消息，原生日志确认了对应注入后才算消费。插件申请新回合仍走
`followup` 审批。真实侧车用例从锁定版源码构建原版 `agent-instructions`，
验证项目 AGENTS.md 正文进入模型请求，恢复会话后不会重复注入。该验收覆盖项目基线指令；
动态访问文件后重新选择指令及 npm 发布包安装仍需各自验证。

`fs.listDir` 经原生 `read_file` 策略读取直接子项名称，再分别解析目标、读取版本化元数据。
返回值按 DSH 的名称排序规则排列。文件条目包含字节数，目录条目只有类型和版本；
子项在枚举期间消失时返回 `other`。链接保留显示路径，后续操作会复核规范目标。
父目录或任一子项的结果被策略扣下、枚举出错或请求取消时，调用方收到错误。
该实现逐项检查原生策略，目录越大，往返次数越多。

### D8 锁定组合的权限模式实验

Node 24.22.3 下，运行时与 profile 要分别部署到同一产品目录的不同子树。
仅给读取权限时，Cordis 无法在 profile 的 `.cordis` 中生成 ESM 解析辅助文件，
随后从运行时一侧解析包名，已安装的插件会显示为 inactive。若测试把运行时放进
profile 本身，Node 沿父目录查找依赖即可命中，会掩盖这个问题。

`verify-pre-step.mjs --permission` 的测试宿主只授权运行时、profile 和已安装包的读取，
并授权 profile 的 `.cordis` 写入，验证已发布的 time-context 返回时区上下文。
宿主进程设置 `ATOMCODE_DSH_NODE_PERMISSION=1` 后，CodingRuntime 在启动插件侧车时直接传入 Node 权限参数，允许读取锁定运行时与当前 profile，只授权 profile 下的 `.cordis` 写入。显式设为 `0` 关闭。前端测试通过这个产品入口验证插件没有直接写项目及启动子进程的权限。domain 存储通过 Rust 服务持久化。发布默认值仍由 D8 决定。

### P3 路径条目元数据

`ctx.fs.lstat(path, {cwd}, signal)` 由当前 agent 的原生 `read_file` 策略授权。
Rust 解析并检查父目录，在工具实际执行时复核条目路径，然后读取最后一个路径分量自身的类型、大小和版本。
有效链接与悬空链接均返回 `symlink`；普通文件的版本与同一文件的 `stat` 一致。缺失返回
`undefined`，结果被策略扣下时向插件返回 `FS_PERMISSION_DENIED`。POSIX 路径中的
`link/../file` 保留物理父目录语义。使用原版 `tool-present` 的侧车用例覆盖拒绝链接、
接受普通文件，以及只为成功交付追加 `deliverables/presented`。

macOS 前端验收在 Node 权限模式下从 TUI、同步 WebUI 和独立 WebUI 各运行一次插件命令。
三者均使用原生元数据识别有效链接和悬空链接，并用 `resolve` 与 `lstat` 检查物理父目录
指向同一文件。Windows 的不跟随链接分支已交叉编译；Windows 实机链接行为尚未验证。

### P3 文件创建

支持创建的宿主单独协商 `fs.create-if-absent`。原版 `str_replace_editor` 的
`create` 命令使用 `writeText(target, content, {kind:'createIfAbsent'}, signal)`。
Rust 绑定显示路径、规范目标、正文和写入意图，经过当前 agent 挂载的原生
`write_file` 审批与结果策略。拒绝后目标文件仍不存在。

原生文件系统在目标目录暂存完整内容并同步，在发布前复核写权限、规范目标与取消状态，
通过不可覆盖的发布操作竞争文件名。已存在的普通文件使创建返回 `FS_NOT_OBSERVED`。
成功回执的版本取自已发布的文件句柄，正文按 DSH 契约返回 LF 行尾，磁盘保留原始字节。
发布已经完成而结果被过滤时，插件会收到错误；应重新观察目标，宿主不会自动重试。

在 Node 无项目写权限的 macOS 前端验收中，TUI、同步 WebUI、独立 WebUI 的命令
各自通过宿主创建一个文件，重复创建收到冲突。测试从宿主文件系统读取三个文件，核对
第一次写入的内容。原版编辑器的 `create` 行为另用侧车 fixture 验证。

### P3 按版本替换文件

宿主单独协商 `fs.replace-if-version`。插件用上一次观察到的版本调用
`writeText(target, content, {kind:'replaceIfVersion', version}, signal)`。
原生 `write_file` 审批绑定目标、版本与新正文。等待审批时用户修改了文件，即使后来
批准，调用也返回 `FS_STALE_VERSION`，保留用户的修改。

本地文件系统暂存新内容，锁住原文件，发布前再检查路径与版本。在采用这套锁协议的
桥接写入者之间，同一版本只允许一次替换。Unix 发布操作保留普通权限位。其他编辑器
可以忽略该锁，在最后一次版本检查和重命名之间写入，因此不能保证与任意外部进程
竞争时都能发现冲突。Windows 的替换路径仍待实机验收。

差异回执的旧正文通过当前 agent 的原生读取策略取得。旧正文不可读、被策略扣留、
版本不匹配或超过差异大小限制时，旧正文字段为 null；写入仍需通过自己的审批与
结果策略。验收覆盖两个插件调用竞争同一版本、审批期间外部修改和读取策略扣留旧正文。
原版编辑器的 `str_replace` 和 `insert` 用侧车与模拟宿主验证；macOS 上的 TUI、同步 WebUI 与
独立 WebUI 使用真实宿主验证创建、按版本替换、旧版本被拒和最终磁盘内容。

显式传入 DSH sandboxPolicy 的写入在读取差异或调用宿主前返回 `FS_SANDBOX_DENIED`。

### P3 文本编辑与补丁

侧车在宿主支持版本化替换时发布 `fs.edit-text` 和 `fs.patch-text`。两者通过
原生读取策略取得完整文件，并以读取时的版本提交到原生写入审批。即使调用方未指定
版本，审批期间的修改也会使这次提交过期。被拒绝的读取不能成为编辑的输入；被扣留的
写入结果不能成为插件的成功回执。编辑沿用宿主整文件读取上限。

`editText` 支持唯一匹配和全部替换，替换文本中的美元符号按字面写入；
`patchText` 复用锁定版 DSH 的 `applyHunks`。两者按 DSH 的换行采样规则写回，
回执中的修改前、修改后正文使用 LF。全部 hunk 匹配成功后才发出一次文件写入。

侧车测试运行原版 `tool-fs` 的 `edit` 和仅更新文件的 `apply_patch`。失败用例覆盖
过期版本、多个匹配、找不到旧文本、补丁不匹配、二进制输入和被扣留的写入结果。
macOS 的 TUI、同步 WebUI、独立 WebUI 均在 Node 权限模式下经真实宿主依次编辑和
应用补丁，测试从磁盘核对最终内容。

### P3 无版本整文件写入

原版 `tool-fs` 的 `write` 在没有观察策略时调用 `writeText(target, content, undefined, signal)`。
桥接单独协商 `fs.write-text`。原生 `write_file` 的审批参数明确标为
`overwriteOrCreate`，绑定显示路径、规范目标和完整正文。批准该意图允许覆盖审批时
已经改变的同一目标，审批期间规范路径改变则拒绝。需要保留其他修改的调用方应传
`replaceIfVersion`。

宿主在实际发布时区分创建与覆盖。两个采用桥接协议的写入者争用同一空路径时，
第一个成功者报告创建，第二个报告更新。每次覆盖返回被替换的版本供宿主核对，
只有原生读取策略允许且版本仍匹配，回执才附旧正文。批准时文件已改变，或结果策略
扣留了读取内容，旧正文均为空。只有确定发生在发布之前的竞争会在同一授权下重试；
发布后发生错误时，宿主保留未确认结果，不再写第二次。

### P3 删除普通文件

宿主和锁定侧车协商 `fs.delete-file`。插件通过 `ctx.fs.deleteFile` 提交解析过的目标和可选版本；原生 `write_file` 调用的参数明确标记 `write_intent=deleteFile`。工具策略、工作目录、规范路径、目标实例和审批一起生效。删除需要针对该调用的一次明确答复，Auto 模式也会询问；已有工具审批可同时承载插件守卫与删除原因。拒绝或审批期间取消会保留文件。文件层只删除普通文件，与其他桥接写入共用原文件锁；带版本的请求在等待审批或文件锁之后重新检查，遇到新版本返回 `FS_STALE_VERSION`。此锁在各桥接进程之间协调，并非外部编辑器共同遵守的文件系统事务。

返回的 `before` 只有在原生读取获准、结果获准释放且匹配实际删除版本时才包含规范化的文本。缺少可用的差异基线时返回 null；删除后结果被守卫扣留时，插件收到错误，宿主不重试删除。真实侧车回归覆盖 Auto 下六次独立审批、拒绝、取消、审批期间修改、读取脱敏及删除后扣留结果。

### P3 文件移动

通过 `fs.move-file` 协商的 `ctx.fs.moveFile` 在读取源文本、应用可选补丁后，将源和目标分别交给原生 `write_file` 审批和工具策略。源审批展示两条路径及拟写内容，Auto 模式也需一次明确答复；目标的独立策略仍可拒绝。任一结果守卫扣留回执时，插件收到错误，宿主不重复执行移动。

原生文件层按规范路径顺序取得两个原文件的锁，核对源版本，以及目标的仅创建、按版本替换或无条件覆盖意图。它先在目标目录发布完整文件，再删除源；这两步之间没有异步取消点。目标已经发布、源删除失败时，回执保留目标版本与内容，并返回 `sourceDeleted: false` 和 `sourceFailure`。移动同一文件被拒绝。macOS 验收覆盖源目录拒绝删除、目标内容或源内容在审批期间改变、CRLF 文本打补丁和源文件权限位。锁协调遵守本协议的写入者；Windows 的权限继承和文件占用行为仍需平台验证。

### P3 文件监听

`ctx.fs.watch(target, changed, signal)` 经 `fs.watch` 协商，由原生文件系统注册操作系统监听。现有目录内的文件可在创建前订阅；目录订阅覆盖直接子项。注册成功后，初始化信号的取消不再影响监听，调用方可等待异步关闭。多个底层事件可以合并为一次失效通知。

每次订阅属于一个影子会话与侧车代际。注册和交付都经过同一原生 `read_file` 的路径、工具守卫和结果过滤；守卫扣留的通知以权限错误结束。原来的回合结束后，监听回调通过独立的工具集完成这些检查，回调要读内容时再走一次原生读取。关闭订阅会丢弃尚未进入插件回调的通知。成员退役或侧车断开时，宿主释放相应订阅。

macOS 实测观察缺失文件的创建、守卫拒绝通知，以及符号链接改指围栏外后的拒绝。两版的原版 `WorkspaceChangeFeed` 还通过了侧车契约用例：等待 ready、重新读取变化后的版本、关闭订阅；该用例模拟原生 RPC。当前要求被监听文件的父目录存在；Linux 和 Windows 的实机通知语义仍待验证。批量 shell 服务见下节。

### P3 shell 原型与批量命令

rc.3 和 rc.5 的原版 `LocalBashExecutor` 均可在 Cordis 的隔离作用域中挂载，只向外提供 `shell`。原型给它一个可控的 `subprocess` 实现，验证原版执行器传入的 argv、工作目录、stdin 和 env，及运行中增量读取、独立观察位置、非零退出和结束后的 kill。用例见 `integrations/dsh-spike/p3-shell.spec.ts`，其中没有启动本地子进程。

原生 Shell 现有 `spawn_batch` 接口供已批准的调用使用。调用方给出子进程环境与可选 stdin，LocalShell 复用原生进程组管理和独立的 stdout/stderr 管道。macOS 实测 512 KiB 以上输入、NUL 字节、关闭标准输入、子进程提前以 7 退出，以及输入管道阻塞时取消并回收子进程。产品通过 `shell.batch` 向影子会话提供当前工作目录下的批量命令。每次调用经原生 bash 工具审批，结果守卫放行后才发布 stdout/stderr。每个流溢出后保留按字节截取的尾部。原始输出每流最多 64 MiB，可供审查的溢出内容在同一调用内共享 64 MiB 编码预算。只有完整内容经结果守卫放行，宿主才在影子会话的临时目录发布原始字节文件；超限或建文件失败时仍返回尾部与截断标志。影子会话退役时清理文件。默认装配的实时输出仍待接入。Windows 批处理 shell 以挂起状态创建，加入 Job Object 后才允许运行。Windows CI 用独立的系统句柄观察 PowerShell 及其子进程，要求取消返回时二者均已退出。Windows 实机结果和批量输入认证仍待验证。

rc.3、rc.5 的真实侧车用例分别核对 stdout、stderr 的完整文件、截断尾部、字节偏移、目录清理和只出现在被截前缀中的守卫条件。嵌套原生调用返回给插件的是协议回执；面向模型的长度裁剪和 `fetch_output` 归档在外层工具结果上执行。结果替换、审批及凭据策略仍对内层调用生效。

两版上游的断言都确认：原始 shell spec 保留 sandboxPolicy；到达 subprocess.spawn 时，该字段已经消失，普通 env 与 dshEnv 也已合并。因此接入时必须在调用原版执行器前核对约束并绑定本次授权。原版句柄允许进程结束前同步读取输出，有结果过滤策略时必须保证所有读取入口都只返回允许释放的内容。真实侧车用例覆盖拒绝、批准、非零退出、输入与环境绑定，以及进程写出内容后结果守卫扣留输出。在 macOS 上，等待审批时取消会撤回该调用，结果中的退出信号为空。在进程运行期间调用 kill() 时，插件的 result() 等待原生端回收 shell 并观察进程组变空。测试在结果返回后立即探测 shell 和子进程的 PID。宿主最多等待三秒来确认退出，无法确认时返回错误。主动脱离进程组的程序不在这项保证内。正常退出后继续运行的后台程序仍沿用原生 shell 语义。

插件调用 shell 时可以省略 `signal`。若父操作被取消，或原生端先确认本次调用已取消，侧车都将这一终态投影到原版执行句柄。rc.3、rc.5 的执行器测试分别检查这两条路径：等待 `done` 后状态为 `killed`，`result()` 返回 `aborted: true`、`timedOut: false` 和空退出码，读取不到未释放的输出。

实时输出验收还须覆盖整份结果决定是否放行的策略。真实 shell 用例先输出 stdout 前缀及独立的 stderr，再等待插件读取两个观察器和消费游标。测试随后向进程提供后缀；结果守卫仅从完整 stdout 识别需扣留的内容。两版侧车上，等待期间两个字节偏移均为零，消费游标不提供内容或文件路径，最终结果被扣留。Rust 侧 `execute_nested` 还会经过 `ToolsExecute`，其中 `MiddlewareBridge` 可调用原生中间件的 `after`。因此，即使没有 dsh 的 post 钩子，也不能仅凭 dsh 策略清单放行在途字节。实现实时读取前，需要为这次执行绑定完整结果处理链的放行条件。

Plexus 的 waterfall 可以登记只做前置判断的监听器。这类监听器可改输入或提前返回；一旦委托执行，它拿不到下游结果。终端可查询这一次实际进入的链上是否还有能包裹结果的监听器。普通 around 监听器默认计入，显式跳过的监听器不执行。已迁移参数修复；结果裁剪和输出归档沿用已有的嵌套调用豁免。回归用例在调用中途撤销一个包装器，核对本次仍执行旧链、下次才看到撤销。这个判据只涵盖 Plexus waterfall；发布在途字节前还需处理终端中的工具分派包装器。

工具分派服务也绑定到本次准备调用时解析的实例。宿主在终端接到调用时、实际工具体开始时和整条 waterfall 返回后重新核对该服务；若服务更换或撤销，停止执行或扣留结果。回归在旧分派器等待工具体之前和取得结果之后分别撤销它，核对实际执行次数为零和一次，两种路径均返回对应调用 ID 并扣留内容。原生审批行已迁入前置判断接口，拒绝仍提前返回，批准后该行无法修改结果。同一服务也能在原生工具执行后、外层监听器返回前启用新策略。对于准备时无须包装的调用，终端记录实际交给工具分派的实例，结果交付前逐一核对当前策略；只要新策略适用就扣留整份结果。回归在外层回调中启用策略，核对工具只执行一次、调用 ID 保留，原始结果没有交给调用方。

侧车支持对在途 `shell/run` 请求接收 `$/progress` 通知。通知绑定该连接发起的请求 ID；请求取消后立即忽略后续通知，终态后移除接收器。每个通知携带一个已放行流的有界原始字节尾部和累计字节数。两版原版执行器在模拟宿主上均验证了 stdout 和 stderr 的独立观察游标、丢弃旧快照、截断提示和最终回执不重复显示。Rust stdio 传输可在当前 `shell/run` 的宿主回调里发布已放行的快照。每个连接最多两份进度帧排队或写出，写完前占用配额；来不及发送的样本跳过，由下一份快照或终态补齐。跨进程回归让两个并发请求各自收到对应进度后回调 Rust，再由 Rust 返回终态。原生 bash 在采集字节时已接入此通道。harness 只在通过调用门、进入指定的嵌套工具体后提供本次调用的输出许可；实际 waterfall 有结果包装器或已挂载工具分派服务时，终端不给许可。每次采样还检查该调用与取消状态，并核对当前上下文仍无分派服务。在 macOS 上，一个真实 bash 进程先打印 `early`，等 Node 读到这些字节并反调 Rust 后才打印 `late` 并退出；同一测试为调用链加上可检查结果的监听器，Node 的在途通知数变为零，终态仍含完整输出。这个正向验证使用最小 harness 装配。默认 CodingRuntime 的 DSH supervisor 本身提供可变的工具分派服务，当前仍对外声明 `shell.batch`。

coding 与 harness 的凭据 shell、写入审批、bash 工作区、Git 索引审批、敏感路径、委派权限、打开文件的工作区判断、静态权限规则、两种计划模式行以及 Quality 的并发准入都只在执行前作决定。它们通过前置接口登记，拒绝会终止调用，放行后不持有下游结果。默认重复工具守卫则根据工具名、参数及完整结果计算重复次数，达到阈值后追加提醒或替换结果。分派器和这类结果监听器都必须纳入实时输出判定。

### P5 每日一致性矩阵

`.github/workflows/dsh-compat.yml` 分别选择产品锁定提交、npm latest 和预发布渠道。
每个渠道的 `dsh-source.json` 记录选择依据、源标签或固定引用、版本和完整提交。已发布候选另记 npm 元数据中的包摘要与可选的 `gitHead`；若声明的提交与标签不一致，矩阵在检出前报错。rc.5 没有声明 `gitHead`，报告保留空值。
各任务使用所选源码自身的冻结依赖，安装两个固定版本的第三方插件，跑侧车 fixture，
构建生产侧车和测试 bundle，并经真实 CodingRuntime 运行 DSH 集成测试。升级指南的
原始 diff 与逐文件 JSON 报告作为任务产物；报告按接口名称提示可能影响的桥接面，
没有命中关键词的指南仍逐条保留，供人工复核。

锁定渠道额外打包生产入口、管理入口、浏览器资源和上游许可。清单收录版本、
上游提交、pnpm 锁文件及逐文件 SHA-256，归档另附整体 SHA-256。矩阵将归档解包，
用解包内容跑最后的 TUI 与 WebUI 验收，通过后才上传 CI 产物。
宿主内置未压缩 tar 的 SHA-256，首次安装插件或读取 DSH 市场时从本产品对应
版本的发布地址取得归档，校验后在独立临时目录解包并原子发布到按摘要区分的
缓存。并行首次启用共用安装锁。正式构建在内部执行。主检出的本地参考脚本 `scripts/build-official.sh` 会覆盖私有 crypto crate、构建 WebUI，并以 `atomcode/codingplan-crypto` feature 生成 `target/release/atomcode`。该脚本受 Git 忽略，DSH worktree 中没有副本。脚本止于本机构建和清理；多平台发布由 `release.sh` 与平台交叉编译脚本组装。
内部发布先运行 `scripts/build-dsh-runtime.sh "$output_dir"`，使用锁定的 Node、上游源码和冻结依赖生成平台无关归档。设置 `DSH_RUNTIME_ARCHIVE` 后运行 `scripts/release.sh`，或预先将归档放入对应版本目录。正式组装遇到归档缺失、版本目录与 Cargo 版本不符或摘要错误会立即失败。每次发布须将 `dsh-runtime.tar.gz` 与该版本的二进制一同上传到更新镜像，并用空产品目录及该版本正式二进制执行 `plugin install-dsh-runtime` 验证下载。跨平台验收在内部执行；GitHub 工作流可作为手动升级验证的参考。
空产品目录的 CLI 回归使用回环镜像：普通插件列表零下载，错误摘要不写安装目录，
并发读取 DSH 市场只下载一次正确归档，之后离线复用缓存。另一个空目录直接安装固定提交的插件，安装完成后仍须用户授信。侧车正在导入配置时，修改信任的操作最多等待五秒取得独占锁；超时会报错并保留原信任状态。
长驻 runtime 启动时挂载休眠宿主。首次安装并授信后，下一模型步骤或浏览器模块查询即可激活侧车；已有会话、请求和审批继续由原 CodingRuntime 持有。若浏览器在原生审批期间先激活新工具守卫，旧审批在执行前因策略改变而失效；若守卫直到下一步才激活，原审批可照常完成。两个顺序均用真实侧车核验目标文件及模型收到的结果。宿主升级后如
payload 摘要改变，CLI、TUI 和 WebUI 的插件列表提示当前版本的运行时缺失。在 WebUI 插件设置中点「安装 DSH 运行时」，或显式运行 `atomcode plugin install-dsh-runtime`，可单独获取新归档，保留已安装包、既有信任和旧版运行时目录。此时直接卸载也会先获取锁定管理器；摘要校验失败时保留原包和信任。

本地在 macOS 复现两份独立源码：锁定的 rc.3（39163dd30f）和发布的 rc.5
（9c2670d3bc，当次 latest 与 preview 指向同一提交）。每份源码的无宿主 Vitest 运行有 61 个用例通过、21 个用例等待宿主；矩阵另用真实 CLI 跑 factory 的批准、拒绝、取消三种情形，并用 Rust 存储 socket 跑 18 个上游 KV 用例和 1 个写入结果未确认用例。headless 与 ACP 各自执行受信插件注册的工具，在下一次模型请求中核验调用 ID 和返回内容。两份源码也分别通过 31 个 Rust 与真实侧车的集成用例，其中两个覆盖 shell 的逐次审批、结果过滤和严格凭据策略。文件移动用例覆盖源文件的一次性审批、目标写入策略拒绝，以及目标发布后未能删除源文件的回执。
两个源码树之间的英文升级指南有 22 项变更。CI 文件仍在工作树，GitHub Actions
的 Linux 运行及每日调度须等合入默认分支后核实。产品继续锁定 rc.3。

### P4 工具卡片浏览器内核

`integrations/dsh/browser/build.mjs` 从所选 DSH 源码构建 iframe 内核，生成
`dist/browser/tool-card.js` 与 CSS。内核使用 DSH 的 Cordis、client-modules、ui-renderer、
会话作用域插槽和真实的会话事件定义注册表。当前承接的插槽为
`tool.call.toolview`、`conversation.chat.turnTail`、`settings.section`、`sidebar.right.pane.tab`、`conversation.input.dock`、`conversation.input.overlay` 与 `shell.overlay`。构建器直接读取所选上游版本的 `PLATFORM_MODULES`，从其工作区引入各模块的导出，并按对应模块系统的启动格式注册。依赖注入服务与插槽的支持范围单独验收。

宿主先验证就绪消息来自本卡片的 opaque iframe，核对文档令牌和已注册的工具名，随后
只通过该文档交回的 MessagePort 发送这一条调用的数据。替换会话、调用或模块会关闭旧端口。
卡片未加载、未声明对应工具或渲染失败时保留宿主的原生行。

单包 iframe 的插件可以用 `fetch('/路径', init)` 调用本包注册的 HTTP handler 或资源。
WebUI 根据调用方的窗口与文档令牌绑定会话、侧车代次、包名和内容摘要。daemon 校验
当前授信，再由侧车按包匹配路由。每个请求有独立端口和取消信号；卸载路由、
销毁视图或侧车换代会终止相应响应流。多个包共用一个 iframe 的组合视图暂不提供此接口。
macOS 端到端用例覆盖插件 POST、响应状态与正文、撤销信任时中断流、重新授信后拒绝旧代次。
根级 `shell.overlay` 项按 id 与优先级选出，再按 order 显示。宿主按插件元素在视口中的矩形裁剪 iframe，区域外保持原生交互。
同一项中同时含装饰与可点击内容时，裁剪仍以矩形为单位，透明像素可能落入点击区域。
原生审批和模态框打开期间隐藏插件悬浮层，卸载或撤销信任时移除对应视图。
单包 iframe 通过上游的 `connection` 和 `remote.commands` 查询并执行当前会话的命令。宿主绑定模块摘要、会话和侧车代次，并核对命令实例。请求取消传到插件处理器。多包共享视图的命令调用仍待接入。

已打开的 WebUI 原生斜杠菜单在会话有已授信浏览器模块时，通过同一会话和侧车代次的 `watch` 请求跟踪 lead 的命令目录。目录变化后重新读取当前 runtime 的有效命令；关闭菜单或切换会话会取消请求。macOS Chrome 联测验证了同一菜单中动态注册和撤销条目。单包 iframe 也可通过上游网关的 `remote.$on('commands/change')` 订阅目录失效通知，再读取有效命令。多个 frame 可以合并同一会话、代次、目录版本的等待；每个 frame 收到版本前按自己的授信绑定复查。其他远端事件仍待接入。

进程内用例 `p4-command-session.spec.ts` 在 rc.3 和 rc.5 上复用了上游 `WebController.follow`、`ClientSessions`、`InputTriggerService` 与 `CommandUiRuntime`。打开命令时能读到 AtomCode 事件投影的已有用户消息，之后也能收到追加的回合结束事件。选择选项后，回调和输入框的 token 消费请求归属同一会话；释放会话后旧作用域失效。上游要求影子会话头带工作目录，缺少时读取返回 `session/not-found`。此用例在进程内提供命令目录。WebUI 宿主已有单独的鉴权接口读取历史页或跟踪增量；会话地址由宿主绑定推导，读取在扩展事实获确认后才交付。macOS 的 TUI 与 Chrome 联测核对了同游标的快照和分页内容，并用实际命令回执核对后续事件 ID；错误会话、错误摘要和撤销信任前的旧代次均被拒绝。普通卡片的消息端口只接收调用相关数据。宿主为用户选中的命令弹窗单独开放这条会话读取路径，并在打开前核对命令实例。

macOS Chrome 的组件用例加载原版 `dsh-pet@0.4.9` 浏览器模块。rc.3 的浏览器组件用例要求其激活并实际注册 `pet` 命令装饰。宿主入口也已通过真实 stdio 在 Node 权限模式开关两种情况下加载。侧车为缺失的平台 peer 提供锁定的宿主模块导出，CodingRuntime 把当前配置的默认模型交给上游 `agentDefaultModel` 服务。每个 Web 包已接入独立的上游 `connection` 注册表，受信任包的 `credentials` 服务按包持久化显式保存的凭据。单独安装宠物时，原版宿主行还在等待 `llm`。挂载提供本地测试模型的第二个包后，原版宿主行可以激活，能返回包内 PNG、读取配置、执行聊天并读回历史。macOS 的真实 TUI 和 Chrome 已验证动画解码、`/pet` 选择的成功回执和刷新后重新加载。AtomCode 会话模型的接入、真实回合状态联动仍需验收。

macOS Chrome 已在 rc.3、rc.5 分别加载原版 `dsh-devkit-plugin@0.3.0`，验证
同一 iframe 从运行中更新到结果、切换调用、页面刷新后按恢复的 ID 展开结果，以及未注册
工具回退。矩阵中的组件测试使用模拟目录；另有真实 TUI、同步 WebUI、侧车和临时
profile 的端到端测试。它从已有工具调用展开测试插件的卡片，在浏览器刷新后核对
会话 ID、调用 ID 和已持久化的结果。未知会话得到空目录。

聊天视图按会话取得浏览器模块；每个模块先在不含对话数据的 iframe 登记其工具名。
daemon 只分发对应活动 runtime 提供的模块，经 Rust 核对当前选中、已授权的包和
实际返回的入口文件字节。只有历史、没有活动 runtime 的会话目前显示原生工具行。
已发布的 `dsh-devkit-plugin@0.3.0` 浏览器入口也已进入真实 TUI → 同步 WebUI 路径。
在原生会话中产生一次 `checks` 工具调用后，Chrome 展开原版卡片，并在刷新后核对
同一调用的参数和结果预览。用例在临时工作目录放置项目自己的 dsh-checks.json，由发布包的 checks 工具运行 typecheck 配方。它分别核对同步 WebUI 的审批、命令产生的文件、模型收到的完整结果，以及浏览器卡片展示的缩略文本。
原版 devkit 的另一个插槽 `conversation.chat.turnTail` 依赖结构化展示数据和已结束回合的时间线。新增的 `p4-turn-tail.spec.ts` 使用 AtomCode 的历史事件投影、上游 ConversationNodeAssembler 以及 npm 发布包提供的事件定义和 React 组件。rc.3、rc.5 的用例均通过侧车运行发布包自己的 checks 工具，再把它返回的 presentationMeta 交给历史投影，按原始调用渲染出 Project checks。换成另一调用 ID、只传模型文本、或把结果标为错误，均不渲染。文件和 shell 服务由用例提供；结果从 RPC 响应到历史记录的传递仍由测试代行，组件在 Node 中渲染。侧车的 prepared.run 已支持宿主显式请求 presentationMeta，作为独立于模型内容的返回字段。原样通过的结果和守卫整体替换后的值可提供展示数据；内容替换（即使文本相同）、拒绝、错误，以及自定义内容投影或收尾的工具均不提供。Rust 的 DSH 工具代理在具有受信插件的模型工具批次中请求该字段。批次结束、宿主写入最终工具结果后，按成功状态、结果文本摘要、图片、取消状态与策略代数核对，再以独立扩展事实记录展示数据。事实引用同一会话中结果的日志序号、调用 ID 和工具名。能从工具注册确定发布包时，Rust 随事实保存该包在启动时获准的内容摘要。daemon 的会话详情只投影可见的展示事实，重新加载历史时，WebUI 仅向包名、内容摘要均匹配的原版工具卡片传递元数据。rc.3、rc.5 的 Chrome 组件测试用同名 checks 卡片核对三种情况：匹配包及摘要时能读到展示字段，换版本或换包名时只能读到普通工具结果。rc.3 和 rc.5 均通过真实 TUI 到同步 WebUI 的端到端验证：从 TUI 发起调用，在浏览器批准项目命令，收到模型结果后检查原版回合尾卡片，刷新后仍可找到同次调用的 typecheck 结果。Chrome 组件用例也会挂载原版回合尾部卡片、展开五项检查并刷新核对调用 ID。宿主从日志读取回合起止及工具调用和结果的位置；iframe 仅收到与其中获准的包和版本匹配的调用，不接收用户消息或其他包的工具结果。当前覆盖已结束回合中的工具展示。
设置页按当前会话显示工具卡片和从 Cordis 活动 effect 识别出的插槽请求。
浏览器入口因缺少必需服务而等待时，设置页列出服务名；模块加载或激活失败单独标记。rc.3 和 rc.5 的 Chrome 用例同时加载缺服务的模块、初始化抛错的模块和已发布的 devkit 卡片，核对三者状态并展开正常卡片。
设置页按发布包登记的 section ID 加载根作用域的 `settings.section`。设置 iframe
只接收 section ID，关闭操作经该 iframe 的独立端口回到宿主弹窗。rc.3、rc.5 的
Chrome 测试均加载了原版 `dsh-integrations-plugin@0.3.1` 的 Integrations 页面，
验证已授权的另一个包通过 `integrations.tab` 提供可交互的标签内容。宿主从设置
section 的注册条目取得它直接声明的子插槽，按会话匹配请求该插槽的包，将这些
包和 section 所有者加载到设置 iframe 的同一 DSH 注册表。工具调用数据仍只发给
对应工具卡片。撤销贡献包的信任会替换设置 iframe，保留原版 Integrations 页面，
移除已撤销的内容。信任变更会关闭旧侧车；浏览器按会话和产品目录查询仍挂载的
supervisor，由它按当前 profile 版本恢复目录。查询不提交模型回合，过期版本不能
撤掉已经启动的新侧车。当前覆盖直接子插槽，更深的跨包嵌套未验证。

WebUI 工作区的导航会列出活动会话已授权的 `sidebar.right.pane.tab` 注册项。
面板的选择按会话、包名和注册 key 保存，正文使用独立 iframe。正文经 DSH 的
`useTabInfo()` 取得当前标签、页面地址、停靠位置和全屏状态。`actions.close()`
回到工作区首页；正文可通过 `bindCommands({refresh})` 注册自己的刷新操作。
目前覆盖停靠的页面正文；资源导航、浮动窗和插件绘制的标签标题仍待接入。
输入框的 `conversation.input.overlay` 是会话作用域的列表。WebUI 在输入框顶边为获选项挂载隔离 iframe，弹窗可用高度取输入框到视口顶部的距离。透明区域保留宿主点击；弹窗可交互时，宿主页面的指针按下会告知弹窗点击发生在输入框内还是外，供上游菜单执行关闭逻辑。原版 `PopupSelectController` 与 `PopupSelectView` 的 Chrome 用例由测试插件直接打开弹窗，检查过滤、选择、会话归属与点击外部关闭。WebUI 的裸命令提交已接入 `commandUi.decorate` 的 `popupSelect`。同一插件在列表中相邻的获选浮层复用一个隔离文档。只有一组获选 shell 浮层的命令装饰在该实例内打开原版弹窗，宿主传入输入框位置，并按每次打开核对命令实例和回执。该路径只需要会话 ID。Chrome 用例让原版 dsh-pet 浮层从模拟的配置路由读入宠物，关闭并重新打开选择器，点选后核对原插件发出的命令、会话与宠物 ID。宿主服务仍需单独验收；设置页和工具卡片各有独立实例。

活动会话的空闲输入框上方可渲染 `conversation.input.dock`。宿主按
DSH 的 priority、order 排列条目。每个条目的 iframe 只在确认当前文档、包、
插槽和会话后收到草稿与编辑版本号。跨会话保留的非空草稿在新会话里不可见；
混合两个会话的编辑后，两个会话都要等输入框清空才恢复发布。
输入法草稿与原生文本框同步。粘贴图片后，插件收到有序的运行时附件 ID；
移除图片保留其他 ID，图片内容留在原生编辑器。与 DSH 一致，单独增删附件
不会改变文本编辑版本。若输入框内仍有其他会话的图片，整份投影暂停。
回合运行时，输入区继续展示当前编辑内容，并通过 `session.running` 反映状态。
独立 WebUI 已排队的纯文本按原顺序投影成 DSH 用户消息，保留 ID 直至移除或送出。
独立聊天每回合新建 runtime。daemon 将已有的 kernel `TurnStarted` 投影成聊天
SSE `turn_started`；页面收到本次请求的事件后重新查询该会话的浏览器目录。
这样即使首次查询发生在挂载之前，回合中也能显示插件。
含图片的排队消息、跨会话来源、未确认的 steer 及历史浏览暂不提供这个插槽。当前只投影可用的
会话字段。原生会话引用通过 `input.occurrences` 暴露给插件，使用编辑框中的
原始引用文本、显示标签、UTF-16 偏移与长度。重复引用分别持有 ID；在引用前编辑、
点选移除其中一个时，其余引用保留 ID。宿主没有提供 DSH 的引用解析与打开服务，
文件路径仍是普通文本。输入框中的普通斜杠文字属于 plain；用户从目录选中
本会话的 DSH 命令实例后，输入区显示 claimed 与命令 token。执行中显示 submitting
和提交时的草稿；若原生输入框开始下一份草稿，插件随之显示新草稿。独立空闲
会话打开或释放命令菜单时会按会话刷新浏览器目录。普通
消息发送后在原生回执到达前显示 sending；同步聊天使用 HTTP 的 submit/steer
回执，独立聊天使用本次请求的 kernel TurnStarted 事件。原生问询与审批仍独占
输入区。引用打开与输入控制器写接口仍待接入。

rc.3 和 rc.5 的本地 TUI → Chrome 联调均用测试插件核对会话 ID、页面地址、
全屏切换、刷新回调和关闭操作。输入区用同一测试插件核对草稿、连续编辑时递增的
版本号和撤销信任后的卸载。两版都在 Chrome 粘贴两张图片并移除，检查剩余 ID
和文本版本号；让独立聊天的模型停在真正在途的请求，排队一条文本、核对 DSH
用户消息并撤回，检查该回合中的输入区同步更新。rc.3 使用打包后解出的运行时。
独立 Chrome 组件用例在同一页面从 A 切换到 B，
保持 A 的输入投影时断言旧 iframe 已卸载，收到 B 的投影后才显示 B 的草稿。
原生工作区的浏览器与移动刷新回归也通过。


### 锁定 rc.3 的会话模型与 WebUI 资源验证（2026-11-25）

在 macOS 的临时 TUI 会话中，原版 `dsh-pet@0.4.9` 通过 npm 安装并单独获得模型授权，Chrome 中的插件能播放动画、执行选择命令并收到本地测试模型回复。Rust 使用会话绑定的 provider 并记录独立请求用量。另一项端到端测试从 WebUI 粘贴 PNG，由命令读取历史附件引用，调用模型并回答工具请求，模型服务逐字节核对图片并在第二轮核对调用 ID 与结果。Rust 回归覆盖历史重放和撤销后的引用失效。

单包 iframe 的 HTML 媒体地址、响应式图片候选、内联样式和已挂载样式表内的 CSS 资源通过该帧绑定的插件路由加载。Chrome 用例验证图片解码、嵌套音频源、动态插入的 CSS 规则、WOFF2 字体加载和卸载后的 Blob URL 回收。命令及适用范围见 [DSH 集成说明](../../integrations/dsh/README.md)。

### WebUI 同步分屏的并发验证（2026-11-27）

在仓库根目录运行 `node webui/scripts/dsh-split-transport-probe.mjs` 可复现 Chrome 实验。两个独立的沙箱 iframe 同时请求最后一个窗格，宿主能按顺序裁决，但调用栈返回前两边均收不到 postMessage 回执。插件若立即使用返回的窗格 ID，宿主无法通过这个回执满足上游契约。

现有 CSP 会拦截测试端点的同步 XHR。实验单独放行该端点后，同步请求能让一个调用拿到 ID，并拒绝已撤销的授权。但 Chrome 禁止给窗口的同步 XHR 设置超时，服务端延迟 220 毫秒时，调用帧的定时器也一直等到请求返回。该端点只存在于实验脚本。产品仍支持手动分屏和定向打开；同步 split 的验收需覆盖并发、立即用返回 ID 打开页面以及宿主失联。
