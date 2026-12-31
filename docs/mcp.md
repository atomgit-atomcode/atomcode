# AtomCode MCP 集成说明

> AtomCode 实现了 **MCP（Model Context Protocol）客户端**：通过 `.mcp.json` / `~/.atomcode/mcp.json` 连接外部 MCP server，把它们的 **tools** 暴露成与内建工具一致的可调用工具（含审批链路）。
>
> 实现位于 **`crates/atomcode-capabilities/src/mcp/`**（L1 能力层，`mcp` Cargo feature，非 default），零 `atomcode-core` 依赖。

---

## 1. 用户如何添加一个 MCP server

### 1.1 `atomcode mcp add`（stdio 和 HTTP）

```bash
# 写进项目根 .mcp.json（默认当前目录）
atomcode mcp add playwright npx @playwright/mcp@latest

# 写进用户级 ~/.atomcode/mcp.json
atomcode mcp add --global playwright -- npx -y @playwright/mcp@latest

# 指定项目目录
atomcode mcp add playwright npx @playwright/mcp@latest -C /path/to/repo
```

默认使用 stdio。可执行文件带选项时，在命令前加 `--`，避免将子进程的参数当作 AtomCode 选项。

HTTP 示例（Bash / Zsh）：

```bash
atomcode mcp add --transport http --scope user atomoa https://oa.atomgit.com/api/mcp \
  --header 'Authorization: Bearer ${ATOMOA_TOKEN}'
```

- `--transport http`（`-t http`）接受一个 HTTP(S) URL。`--header`（`-H`）可重复传入多个不同名称的请求头，名称不区分大小写。
- 默认 `--scope project` 写入项目的 `.mcp.json`。`--scope user`（`-s user`）与 `--global` 等效，两者选一个即可。**同名服务会整段替换**，包括原有的授权和环境变量配置。
- 单引号让 shell 保留 `${ATOMOA_TOKEN}`。在启动 AtomCode 的环境中设置这个变量，加载配置时再展开。直接传入令牌会明文写入 JSON，也可能留在 shell 历史中。不要把令牌提交到仓库。
- 添加命令只写配置。已启动的会话可以用 `/mcp reload` 重新加载。

### 1.2 手写配置

项目根 `.mcp.json` 或用户级 `~/.atomcode/mcp.json`，顶层键 `mcpServers`（兼容旧键 `servers`）：

```json
{
  "mcpServers": {
    "postgres": {
      "command": "npx",
      "args": ["-y", "@bytebase/dbhub", "--dsn", "${POSTGRES_DSN}"],
      "env": { "NODE_ENV": "production" },
      "timeout_ms": 10000
    },
    "notion": {
      "url": "https://mcp.notion.com/mcp",
      "headers": { "X-Workspace": "${NOTION_WS}" },
      "auth": { "type": "oauth", "issuer": "https://mcp.notion.com" },
      "trust": true,
      "autoApprove": ["search"]
    }
  }
}
```

**支持 JSONC 注释**：`//` 行注释与 `/* */` 块注释都会在解析前被剔除（`config.rs::strip_json_comments`），字符串内容不受影响——`"https://…"` 里的 `//` 不会被误当注释。仓库根的 `.mcp.json.example` 可以原样复制使用。

两条限制：

- **尾逗号仍然非法**，这是注释容忍不是 JSON5。
- `atomcode mcp add` 和运行时「Always 放行」是读-改-写，会重新序列化整个文件。为了不抹掉你的注释，它们检测到注释时**拒绝改写并报错**，请手动编辑（或先移除注释）。只读加载不受影响。

### 1.3 远程 OAuth server

```bash
atomcode mcp add-github-oauth github --global    # 只写配置，不登录
atomcode mcp login github --client-secret-env GITHUB_MCP_CLIENT_SECRET
atomcode mcp logout github                       # 删除已存凭证
```

TUI 里等价的是 `/mcp login <server>` / `/mcp logout <server>`。token 存 `~/.atomcode/mcp_auth.toml`（0600），后续 HTTP 请求自动加 `Authorization: Bearer`；过期且有 refresh token 会自动刷新，刷新失败需重新 login。**后台连接不会自动弹浏览器**，必须显式登录。

### 1.4 ⚠️ 项目信任门（容易踩的一步）

终端首次打开项目时会问是否信任这个目录。项目自带 MCP 服务器、钩子、技能命令或放行规则时，会在同一屏列出，选「信任并继续」就一起授权。之后只有新增或改过的内容会在启动时再问一次，选「暂不启用」则不启动它们，内容再变之前不会重复问。

**授权按服务器的内容记录**：`.mcp.json` 里新增的、或命令、参数、环境变量、免审批设置改过的 server，在重新授权前不会连接，状态显示「尚未信任，未启动」（`mcp/trust.rs::partition_by_trust`）。启用、停用不算改动。在已信任的项目里用 `atomcode mcp add` 添加、在 `/mcp` 面板里启用的 server 直接算已授权。用户级 `~/.atomcode/mcp.json` 不受此限。

不经过启动界面时（网页、ACP、`-p`，或会话中途改了配置）：

```
/mcp trust        # 信任当前项目现有的 MCP 服务器
/mcp untrust      # 撤销
/trust revoke     # 取消对目录的信任，连同钩子、放行规则和 MCP 服务器的授权
atomcode trust    # 列出并授权项目自带的全部内容，包括 MCP 服务器
```

信任记录在 `~/.atomcode/mcp_trust.json`。旧版本只记录了目录的项目照常连接，下次在终端打开时补记各个 server。daemon 侧对应 `POST /live/mcp/trust`。

### 1.5 生效

改完配置**不用重启**，`/mcp reload` 即可（重新读两份配置并后台重连）。

---

## 2. 配置 schema

顶层 `{ "mcpServers": { "<name>": { … } } }`。每个 server 只写一种 transport；同时写 `command` 和 `url` 时**按 stdio 处理**，请勿双写。

| 字段 | 适用 | 说明 |
|---|---|---|
| `command` | stdio | 必填。可执行文件 |
| `args` | stdio | 参数数组 |
| `env` | stdio | 传给子进程的环境变量 |
| `url` | HTTP | 必填。Streamable HTTP 端点 |
| `headers` | HTTP | 自定义请求头；用户在此钉的头不会被客户端覆盖 |
| `auth` | HTTP | `{"type":"oauth", …}` 或 bearer/header 形式 |
| `timeout_ms` | 两者 | 单请求超时，默认 30000 |
| `disabled` | 两者 | `true` 时该 server 完全跳过 |
| `trust` | 两者 | `true` ⇒ 该 server 所有工具免审批 |
| `autoApprove` | 两者 | 按工具名白名单免审批（别名 `auto_approve`） |
| `allowedTools` | 两者 | 仅允许精确匹配的原始 MCP 工具名（别名 `allowed_tools`）；省略不限，空数组全部禁止，不支持通配符 |

`auth` 子字段：`type`（`"oauth"`）、`provider`、`issuer`、`resource`、`client_id`、`client_secret_env`、`scopes`、`bearer`、`header`。省略 `issuer` 时客户端先请求 MCP server，从 `WWW-Authenticate` 发现 resource metadata；省略 `client_id` 时尝试动态客户端注册（RFC 7591），授权服务器不支持则报错要求预注册 ID。

所有字符串支持 `${VAR}` 与 `${VAR:-默认值}` 展开，`command`/`args` 还支持 `~` 展开。

**同名 server 项目级覆盖用户级**。

---

## 3. 运行时行为

**单一装配路径**：TUI / 无头 / clix 都走 `McpRegistry::from_storage_background`（`atomcode-coding/src/parts.rs` 的 `prepare`，配置来源见 §3.1）——后台并行连接，不阻塞启动。区别只在要不要等：

| 模式 | 是否等待 |
|---|---|
| TUI | 不等。每个 server `initialize` 成功后，`mount()` 原子发布该 server 的工具供下一轮使用 |
| 无头 / clix | `runtime.wait_mcp_ready(CONNECT_TIMEOUT)`（30s，`atomcode-cli/src/main.rs:2251`）等到初次连接尝试全部落定 |

单个 server 失败不拖垮进程；失败通过 `McpConnectEvent::Failed` 进入会话区，并保留在 `/mcp` 列表里显示为 `failed: <error>`。

MCP 总开关：`CodingRuntimeConfig.mcp` 默认 `true`。**没有命令行全局开关**——`--no-mcp` 是随 `atomcode-clix` 一起删掉的（2026-09-19），按 server 用 `"disabled": true`。

> **缓存红线**：MCP 工具定义属于 provider 请求的缓存前缀，所以连接在首轮之前发起、工具集不在会话中途由本端原地变更；`/mcp reload` 是重建（新前缀世代），不是原地改。例外只有两种，都由 server 引起、且是有意的新前缀：server 发来 `list_changed`，或首次连接失败的 server 重试成功。列表没有变化时不重新发布。

### 3.1 嵌入方自己保管用户级配置与令牌

用户级 `mcp.json`（`env`、`headers`、`bearer` 里有凭据）和 `mcp_auth.toml`（OAuth 令牌）是敏感文件。
以库的方式跑 `CodingRuntime` 的产品可以自己保管它们——加密落盘、放钥匙串、放数据库都行——
把它们作为 `DocumentStore` 交进来，内核只处理文本，不碰它们怎么存：

```rust
// atomcode_coding::host::{DocumentStore, DocumentResult}
impl DocumentStore for SealedFile {
    fn read(&self) -> DocumentResult<Option<String>> { /* 读文件、解密；没有就 None */ }
    fn update(&self, edit: &mut dyn FnMut(Option<&str>) -> DocumentResult<Option<String>>)
        -> DocumentResult<()> {
        /* 在自己的锁里：读、解密 → edit(明文) → 加密、写；edit 返回 None 表示删除 */
    }
}

let prepare = PrepareOptions {
    mcp_user_config: Some(Arc::new(SealedFile::new(user_dir.join("mcp.json")))),
    mcp_tokens: Some(Arc::new(SealedFile::new(user_dir.join("mcp_auth.toml")))),
    ..PrepareOptions::default()
};
```

- **为什么是 `update` 不是 `write`**：这些文档都是「读整份 → 改一条 → 写整份」。只有 `write` 的话，
  两个编辑者（同一进程里的两个运行时、命令行和 daemon）各写回自己读到的版本，后写的会冲掉先写的——
  刷新过的令牌丢了、「总是允许」没了。锁只有宿主知道是什么，所以内核把改法交给宿主，宿主在自己的锁里做完。
- **运行时哪些地方经过它**：启动与每次重建时连接 MCP、`/mcp` 面板列表、启用 / 停用、「总是允许」写回
  `autoApprove`、HTTP server 读取与刷新令牌、面板登出删除令牌。项目级 `.mcp.json` 始终是明文文件，不经过它。
- **读不出来是错误，不是空配置**：`read` 报错时，运行时的 MCP 和配置 JSON 解析失败时一样——`config`
  标为失败、什么都不连，`/mcp` 面板报出原因；写操作都先读，读失败就停下，宿主的文档原样不动。
- **兼容旧明文由宿主决定**：比如解密时发现是明文 JSON 就原样返回，下一次写就会以密文存回去。
- **不交就是现在的文件**：`<用户树>/mcp.json` 与 `<用户树>/mcp_auth.toml`，读写与之前逐字节一致。

不经运行时、自己管这两份文档的宿主（比如自己的 MCP 管理界面）用纯文本函数：
`parse_mcp_servers`、`set_mcp_server_disabled_in_text`、`merge_stdio_mcp_server_into_text`、
`merge_http_mcp_server_into_text`、`merge_http_oauth_mcp_server_into_text`、`add_auto_approved_tool_to_text`（读、解密 → 调函数 → 加密、存），
或用 `McpStorage::new(project_dir, user_dir).with_user_config(..).with_tokens(..)` 走同一套读写；
OAuth 登录要把令牌存进宿主的文档时用 `login_mcp_oauth_saving_to`。判据：
`crates/atomcode-coding/tests/mcp_hosted_storage.rs`、`crates/atomcode-capabilities/src/mcp/config.rs` 的
`hosted_tests` 与 `text_tests`。

---

## 4. 工具命名、审批与放行

- **工具名**：`mcp__{server键}__{远端工具名}`。例：`"mcpServers": {"github": …}` 且远端有 `get_issue` → `mcp__github__get_issue`。
- **名字会被 sanitize**：模型看到的 `function.name` 必须匹配 `^[a-zA-Z0-9_-]+$`，而真实 server 常声明带空格、点、冒号甚至中文的工具名（litellm 会直接 400 打断整个请求，#1289）。因此两段名字里的非法字符都会被替换成 `-`（`tool.rs::sanitize_name_segment`），例如远端 `search.docs` → `mcp__srv__search-docs`。**实际调用仍按真实的 server / tool 名路由**，sanitize 只影响对外可见的名字；反查、autoApprove 匹配、按 server 列工具都按 sanitize 后的形式对齐。
- **默认审批**：MCP 是外部不可信代码，适配器声明 `risk() = Risky`，每次调用都过审批。
- **免审批的三条路**：配置 `trust: true`（整个 server）、配置 `autoApprove: [...]`（按工具）、运行时选 "Always"（写回配置，`config.rs::add_auto_approved_tool`）。
- **权限键**：session grant / override 按**完整工具名** `mcp__server__tool` 记录，与内建工具一致，**不是** `mcp:server:tool`。
- **Plan mode**：服务器显式标注 `readOnlyHint: true` 且未标 `destructiveHint: true` 的工具，在计划模式下可执行；矛盾标注（两者皆 true）按不可读只处理，走审批（`types.rs::is_read_only`，与 codex 行为对齐）。

---

## 5. `/mcp` 与命令行

**TUI 斜杠命令**（`atomcode-tuix/src/event_loop/commands.rs::parse_mcp_subcommand`）：

| 命令 | 作用 |
|---|---|
| `/mcp` | 列出所有 server 及状态（含 `failed` / `blocked: untrusted project`） |
| `/mcp reload` | 重新加载两份配置并后台重连 |
| `/mcp tools <server>` | 列出该 server 的远端工具（等待上限 = 该 server `timeout_ms + 5s`，默认 35s） |
| `/mcp login <server>` / `/mcp logout <server>` | OAuth 登录 / 清除凭证 |
| `/mcp trust` / `/mcp untrust` | 信任 / 取消信任当前项目 |

**CLI 子命令**：`atomcode mcp add`、`add-github-oauth`、`login`、`logout`。

**daemon HTTP 端点**：`GET /mcp/status`、`POST /mcp/reload`、`POST /live/mcp/trust`。

- `GET /mcp/status`：当前项目有 live 会话时，报告**该会话 runtime 自己的**注册表（`"source": "live"`），每个 server 的 `tool_count` 是此刻**已发布给模型**的工具数——`connected` 而 `tool_count` 为 0 表示连上了、工具还没挂到模型面前（切会话 / reload 会重建能力树并重连）。没有 live 会话时什么都没有连接（`"source": "daemon"`）：配置里的 server 逐个列为 `disconnected`、不带 `tool_count`；daemon 不再为了报状态另起一套连接（`/chat` 的回合各自在自己的 runtime 里连接）。
- 审批里选「始终允许」（`allow_persist`）：由发起审批的那个 runtime 用它自己的注册表执行——本会话立即不再询问该工具，并写入定义该 server 的配置文件（项目 `.mcp.json`，否则用户级 `mcp.json`）的 `autoApprove`；配置文件带注释时拒绝改写，本会话的放行照样生效。
- `POST /mcp/reload`、`POST /live/mcp/trust`，以及 `/live/switch_session`、切目录、新会话：都等 live 会话的 MCP 工具就位后再返回（最多 `CONNECT_TIMEOUT` 30 秒；超时照常返回，慢 server 的工具随后出现）。

---

## MCP 工具 schema 按需加载

大型 MCP server 的完整工具定义不必每轮全部发给模型。配置在用户 `config.toml`，
也可以在 `/config` 搜索 `tools.mcp.tool_search`：

```toml
[tools.mcp]
tool_search = "on" # 默认；也可选 "auto" 或 "off"
```

- `auto`：按工具定义的 JSON 字节数 / 4 估算 token；MCP 定义合计超过当前模型上下文
  窗口的 10% 时，改为按需加载。小目录继续完整提供定义。
- `on`（默认）：始终按需加载 MCP 定义；无需手动添加配置。
- `off`：恢复每轮完整提供 MCP 定义，不挂载搜索工具。

设置修改后经能力重载生效。CLI、TUI、WebUI/daemon、ACP 使用同一个 coding runtime
实现；没有 Anthropic 专有 API 或 `tool_reference` 依赖。

未配置该项（包括已有配置文件缺少该项）时使用 `on`；显式设置的 `auto` 或 `off` 保持不变。
模型需要先搜索再调用尚未加载的 MCP 工具，可能多一次模型请求；如发现工具搜索不可靠，
可显式设为 `off` 恢复全量定义。核心工具继续直接提供。

没有配置任何 MCP server 时不提供 `mcp_search`；server 正在连接或连接失败时仍提供。

按需加载时，模型先调用普通工具 `mcp_search`，用 server 名、工具名或描述中的关键词
查找工具；空 `query` 浏览目录，`offset` 翻页，`limit` 为 1–32（默认 8）。返回值只有工具名、短描述、
大小与加载状态，**不把完整 schema 写进对话**。下一轮 `tools` 数组才放入已选工具的完整
schema，模型按原 `mcp__<server>__<tool>` 名称调用，审批、plan mode 和执行路径照常。
每次成功搜索替换上次选择，默认返回 8 个匹配，可用 `limit` 调整（1–32）；完整定义合计仍限制在上述 10% 预算内，超预算的匹配不会加载；搜索失败
保留上次成功选择。无需为先前用过的全部工具持续付 schema 开销。

搜索只看调用方当前目录里未被排除或关闭的工具，子 agent 读取自己的受限目录。重连后的
定义取当前版本；撤销权限或关闭的工具不能被历史搜索结果重新加载。会话恢复从已配对的
搜索结果推导选择；若压缩移除了结果，模型可重新搜索。若策略禁止了 `mcp_search` 本身，
保留完整定义，避免全部工具不可发现；需要限制 schema 的受限角色应同时允许该搜索工具。

已知边界：大小是估算，不是实际计费 token；模型窗口未知时按 128k 估算。单个完整定义
超过加载预算时，会在结果中明确标为未加载并说明原因，不截断 JSON schema。可先尝试
`limit=1` 或更精确的查询；若单个定义仍超限，可调整 MCP server 的定义或显式关闭按需加载。
原生工具 schema、MCP server instructions、工具实际输出和历史对话不受这个预算控制。
该功能减少重复定义，不能保证任意会话都不超上下文。

---

## 6. 协议细节

- **协议修订**：`initialize` 请求 `2025-11-25`（`types.rs::MCP_PROTOCOL_VERSION`），并接受服务器协商降级到更早修订。
- **`MCP-Protocol-Version`**：HTTP 传输在握手之后的每个请求（含 `notifications/initialized` 与会话 DELETE）都回显**服务器同意的**修订；握手本身不带、空值不带、用户自钉该头时不覆盖。
- **客户端能力**：`initialize` 声明**空** `capabilities: {}`——我们不实现 roots / sampling / elicitation。（历史上曾错误地声明 `{"tools": {}}`，`tools` 是服务器能力。）
- **方法**：`initialize`、`tools/list`、`tools/call`。
- **Server instructions**：读取 `initialize` 响应中的可选 `instructions`，以 `<mcp-server-instructions>` 不可信边界包裹（不得复用权威 `<system-reminder>`），边界之前附上如何读它的规则（没有指引时两者都不发），作为**系统提示词的一个片段**（`SystemPromptSvc`，与 harness 自带 `mcp` 行同一槽位 `mcp`/62）随每轮渲染——不是对话里的一条消息，模型不会把它当成待回复的输入；内容不变时每轮字节相同，前缀缓存不受影响。由 `mcp-host` 行在发布 / 撤下 MCP 工具时刷新：只有该 server 至少一个工具已挂载到当前 runtime 时才出现；`/mcp reload`、撤销（untrust / logout）后随工具一起移除。（不能用请求期 hook 改 system 消息：宿主只保留 hook 追加在末尾的内容，对前面消息的改动会被整体丢弃。）该内容不写入 session 快照，并被明确限制为该 server 的工具使用指引，不能覆盖 system、用户、项目、安全、权限或审批规则。每个 server 最多 4000 字符，单次请求合计最多 16000 字符；当前没有独立开关。**未声明 `instructions` 的已挂载 server 也以最小占位（仅 server 名，标注 "mounted, no instructions"）出现**——占位同样计入单次请求 16000 字符上限，让模型知道该 server 存在（其工具经 `mcp_search` 按需加载）。
- **MCP 指引预算顺序**：先为各已挂载 server 的名称和最小内容预留空间，再用剩余预算填充使用指引，避免长指引挤掉后续 server 的存在提示。名称本身超限时按稳定顺序保留，并提示省略；标题、占位、指引、截断提示和外层边界都计入总预算。
- **stdio 帧**：标准 NDJSON（一行一条 JSON-RPC）；额外兼容读取旧式 `Content-Length:` + 正文；对启动期打到 stdout 的非协议日志行有容忍（上限 100 行）。
- **stdio 断线重连**：进程退出 / EPIPE 等可恢复错误触发一次自动重连（generation 计数避免并发重复重启）。**已发出的 `tools/call` 不会自动重放**——副作用不明时宁可报错，不重复执行。
- **首次连接重试**：网络不通、超时、HTTP 408 / 429 / 502 / 503 / 504，或本地命令的错误输出里有 `EAI_AGAIN` 等网络错误时，初始连接结束后在后台重试 3 次（2、10、30 秒），不推迟就绪；其他失败不重试。人对该 server 做了重连或停用后不再重试。
- **工具列表变化**：收到 `notifications/tools/list_changed` 后只重列该 server 并更新已发布的工具；重列失败时保留原列表。stdio 在请求期间读取通知，空闲时每 3 秒读一次；HTTP 只能从请求的响应流里收到（没有单独的 GET 监听流）。反复通知却没有变化的 server 会被逐步放慢到每分钟一次；在 `/mcp` 停用的 server 等重新启用后再更新。
- **HTTP 取消**：调用被停止或超时，尽力向 server 发送 `notifications/cancelled`；不等待送达，也不代表 server 已停下。stdio 直接结束进程。
- **HTTP**：默认 `Accept: application/json, text/event-stream`（用户未自定义时），响应支持单 JSON 或 SSE 帧；捕获并回送 `Mcp-Session-Id`（Figma Dev Mode 等有状态服务器要求），析构时尽力发 DELETE 释放会话。
- **`params` 省略**：不需要参数的方法不会发 `"params": null`（部分 JS SDK 服务端收到 `null` 会卡住，如 `tools/list`）。

---

## 7. 未实现 / 已知限制

- **Resources / Prompts**：无 `resources/*`、`prompts/*`，MCP prompt 不映射为斜杠命令。
- **通知 / 订阅**：只处理 `notifications/tools/list_changed` 和 `notifications/progress`；HTTP 无 GET 监听流；无 sampling、无 elicitation、无 roots。
- **工具结果**：支持 **text** 和 **image** 内容块（每次最多 4 张 PNG / JPEG / GIF / WebP；单张 base64 超过 4 MiB 时按原尺寸重新压缩，仍超限或合计超过 8 MiB 则拒收并说明；当前模型不支持图片时不发送图片，改为告诉模型）；resource 等其他类型被忽略，`structuredContent` / `outputSchema` 未支持。
- **HTTP 重连**：会话过期（404）时新建一次；已连接后的其他网络错误直接报给该次调用，不重试。
- **OAuth**：仅覆盖 HTTP MCP；无 `iss` 校验（RFC 9207）、DCR 不带 `application_type`、凭证未按 issuer 绑定——均为 `2026-07-28` 修订新增的 SHOULD/MUST。
- **`2026-07-28` 修订整体未支持**：该修订删除 `initialize` 握手改用 `server/discover`，本客户端不会说；同时新增的 Tasks / MRTR / `subscriptions/listen` / 缓存提示均未实现。
- **插件捆绑 server**：未实现。

替换为官方 Rust SDK（`rmcp`）以一次性解决上述协议层落后的可行性评估见 **[mcp-rmcp-feasibility.md](./mcp-rmcp-feasibility.md)**。

---

## 8. 代码布局

`crates/atomcode-capabilities/src/mcp/`（feature `mcp`）：

| 文件 | 职责 |
|---|---|
| `mod.rs` | 导出 + `register_mcp_tools` + `CONNECT_TIMEOUT` |
| `config.rs` | `.mcp.json` 解析、两级合并、env/`~` 展开、`add_auto_approved_tool`；纯文本版本的读与改；`McpStorage`（宿主保管的用户级配置与令牌，见 §3.1） |
| `types.rs` | JSON-RPC / initialize / list / call 类型、`MCP_PROTOCOL_VERSION`、`initialize_params()`、`ServerStatus`、工具注解判定 |
| `client.rs` | `McpClient` trait + `McpToolInfo` |
| `registry.rs` | `McpRegistry`：后台并行连接、trust 分区、`tools/list`、`call_tool`、状态、`McpConnectEvent` |
| `transport_stdio.rs` | stdio 子进程、NDJSON 读写、重连、Windows `.cmd` 包装 |
| `transport_http.rs` | Streamable HTTP、SSE 帧解析、会话 id、协议头、OAuth token 注入 |
| `oauth.rs` | OAuth 登录/刷新、token store、GitHub 特例、metadata discovery |
| `trust.rs` | 项目信任存储与判定 |
| `tool.rs` | `McpToolAdapter`：远端工具 → kernel `Tool`，风险等级与审批 |
| `util.rs` | 本地 home/config-dir 与控制台辅助 |

消费侧：装配在 `atomcode-coding/src/parts.rs`；`/mcp` 斜杠命令在 `atomcode-tuix/src/event_loop/commands.rs`；CLI 子命令在 `atomcode-cli/src/main.rs`；daemon 端点在 `atomcode-daemon/src/lib.rs`。

---

## 9. 测试

### 9.1 内置 `mcp-test-server`

源码 `crates/atomcode-capabilities/src/bin/mcp-test-server.rs`，提供 `echo` 工具（参数 `message`）。**需要 `mcp` feature**（`required-features = ["mcp"]`）：

```bash
cargo build --release -p atomcode-capabilities --features mcp --bin mcp-test-server
```

产物：`target/release/mcp-test-server`。最小配置：

```json
{
  "mcpServers": {
    "test-server": {
      "command": "target/release/mcp-test-server",
      "timeout_ms": 5000
    }
  }
}
```

对话中调用 `mcp__test-server__echo`，参数含 `"message": "Hello MCP!"`。

### 9.2 自动化测试

```bash
cargo test -p atomcode-capabilities --features mcp
```

`tests/mcp.rs` 用上面这个真实子进程覆盖连接/发现/调用、状态检测、重连与并发失败路径；各模块另有内联单测。

### 9.3 真实生态 server

```bash
cat > ~/.atomcode/mcp.json << 'EOF'
{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
      "timeout_ms": 10000
    }
  }
}
EOF
```

（放用户级可绕开项目信任门；放项目级记得先 `/mcp trust`。）

---

## 10. 服务专项文档

- [GitHub MCP OAuth 使用说明](./mcp/github.md)

### 检查实际输入占用

请求发送前，INFO 日志中的 `provider input size breakdown` 记录最终请求的大小分类：

- `parts_json_bytes` 按系统消息、用户消息、助手消息、工具结果、核心工具 schema、MCP schema 和封装字段划分；各项之和等于 `request_json_bytes`。
- `tagged_text_bytes` 是另一个视角：按文本标记识别项目/用户指令、技能目录、记忆和 SessionStart hook，记录原始 UTF-8 字节数。标记分类只用于诊断，不影响权限或请求内容，也不能与 JSON 分类相加。
- `largest_core_tools` 列出当前最终请求里最大的十个非 MCP 工具（工具名及单个定义的 wire JSON 字节数），用于定位剩余常驻开销。它是 `tools_core` 的子集视图，不能再加到分类总和中。
- 日志只记录分类、工具名、数量和大小，不记录提示正文、工具描述、参数内容或凭据。完整 wire dump 仍需显式开启。

`MCP schema projection decision` 同时记录模式、模型上下文、schema 预算、MCP 大小和是否启用按需加载。默认 `on` 不依赖目录大小触发；显式选择 `auto` 时预算随上下文增大：1M 上下文对应约 400KB，42KB 的 MCP 目录不会触发。用 `off` 恢复全量发送，或选择 `auto` 使用比例阈值策略。设置按现有配置加载机制生效，已运行会话不会因编辑文件自动改变。

`Tool schema projection result` 记录投影前的 `admitted_tools` / `admitted_schema_bytes`、实际保留的 `retained_tools` / `retained_schema_bytes` 和被隐藏的 `hidden_tools` / `hidden_schema_bytes`，用 `catalog` 区分 `builtin_search` 与 `mcp_search`。已挂载的 `auto` 投影无需延迟加载、或搜索入口被策略禁用时，保留全部、隐藏为零。显式关闭搜索时沿用原先不挂投影处理的行为，此时查看 provider 输入统计。这里统计中立 ToolDef JSON，不含 provider 封装与后续参数装饰，应与最终 wire 统计分开比较。

这些是字节计量，不是分词器或计费 token 数。比较时应保持同一模型和工具配置，分别检查新会话首轮与搜索加载后的请求；真实 token 以 provider 返回的 usage 为准。

## 内置华为云沙箱集成

`atomcode cloud enable` 可启用预置的华为云沙箱预览适配器；`cloud status`、`cloud doctor` 和 `cloud disable` 管理本地状态。默认关闭，启用后复用本节的 MCP 搜索和审批机制。账号在本机配置，首版不向模型暴露凭据读写及通用云资源写入工具。安装要求、预览流程和范围见 [华为云 V1](huaweicloud.md)。
