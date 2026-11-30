# WebUI 常驻服务 —— 方案设计

> 状态：设计（未开工）。日期：2026-11-30。基线：`release/v5.3.0` @ `84e98c30f`。

## 0. 问题与结论

用户只想用 WebUI，不想开 TUI。网站给的入口是
`npx @atomgit.com/atomcode@latest webui`，它是**前台一次性进程**：关掉终端窗口（Windows 的
PowerShell）服务就停了。

现状事实：

- `atomcode webui` 起服务后阻塞在 Ctrl+C / 服务自停（`crates/atomcode-cli/src/main.rs`
  `Commands::Webui` 分支），没有后台、detach 或服务注册选项。
- npx 包装 `packages/npm/bin/atomcode.js` 用 `spawn(stdio: "inherit")` 起二进制并转发
  SIGINT/SIGTERM/SIGHUP；关窗口 = 杀子进程。这是正确行为，不改。
- token 每次启动新铸（`atomcode_daemon::launch_webui` → `WebuiTokenStore::new()` +
  `mint()`），只在进程内存里；重启后旧链接失效。
- 端口被占时 `bind_scanning_with` 递增扫描另起一个，不会发现「已有一个 WebUI 在跑」。
- 系统调度器注册已有现成实现：`atomcode-schedule/src/os.rs` 的 `OsScheduler`
  （launchd / systemd / schtasks，`CommandRunner` 可注入测试），目前只给定时任务用。
- daemon 已有 0600 token 文件的写法：`atomcode-daemon/src/daemon_token_file.rs`。

结论：

1. 新增**用户级常驻服务**：`atomcode webui --install-service` / `--uninstall-service`，
   登录后自启、固定端口、关闭 idle 退出、只绑本机。
2. **`atomcode webui` 默认行为变为「有常驻服务就打开它，没有就照旧前台跑」**。网站那条
   npx 命令不用改：装过服务的用户运行它就是秒开浏览器。
3. **token 不持久化**。token 仍随进程生命周期，常驻服务启动时把当前 token 写进 0600 文件，
   打开浏览器时由 CLI 读文件拼 URL。泄露后重启服务即作废，安全性与现状一致。
4. 服务进程**不能跑在 npx 缓存里**；安装时把二进制复制到产品目录下的固定位置。

## 1. 用户可见行为

```
atomcode webui                       # npx 同理
  ├─ 检测到本机常驻服务（§4）  → 读 token 文件，打开浏览器，立即退出 0
  └─ 未检测到                   → 现状：前台运行；额外打印一行
                                   「关闭窗口服务会停止；常驻运行：atomcode webui --install-service」

atomcode webui --install-service     # 复制二进制 → 注册用户级自启 → 立即启动 → 打开浏览器
atomcode webui --uninstall-service   # 停止 → 注销 → 删除副本与 token 文件
atomcode webui --service-status      # 已注册/运行中/端口/版本/二进制路径
atomcode webui --rotate              # 重启常驻服务（= 作废旧 token、旧 cookie）
```

参数约束：

- `--install-service` 带非 loopback 的 `--host` 时直接报错，常驻服务**只允许 127.0.0.1**
  （§5）。端口默认 `WEBUI_PORT`（13457），`--port` 可改，写进服务定义。
- `--no-open` 对「打开已有服务」同样生效：只打印本机地址（带 token，供脚本使用）。
- `--local` / 中继：常驻服务首版**不连中继**。手机扫码仍走 TUI `/webui` 或前台
  `atomcode webui`（一次性 token）。理由见 §5。

## 2. 二进制落点（npx 兼容）

npx 的二进制在 `~/.npm/_npx/<hash>/…`，`@latest` 变化或清缓存后路径失效，不能写进服务定义。

- 安装时把 `std::env::current_exe()` 复制到 `ProductDirs` 下固定路径，例如
  `<product>/service/bin/atomcode[.exe]`，原子替换（先写临时文件再 rename；Windows 上若旧
  副本正被常驻进程占用，先停服务再替换）。
- 服务定义只指向这份副本。
- 升级：再次运行 `npx …@latest webui --install-service` 即覆盖副本并重启服务。
  `atomcode webui` 打开已有服务时，若发现 `health.version` 低于当前 CLI 版本，提示一行
  「常驻服务是 vX，运行 `… --install-service` 升级」，**不自动替换**（避免打断正在跑的回合）。
- 若当前二进制本身已在稳定位置（`npm i -g`、安装脚本、Homebrew），仍复制一份：单一规则，
  不让服务依赖包管理器的目录布局。

## 3. 服务注册

复用 `atomcode-schedule::os` 的 `CommandRunner` 与平台分支，但常驻服务不是「按日历触发」，
所以新增一个独立的 trait 而不是往 `OsScheduler` 里塞：

```rust
pub trait OsService {
    fn install(&self, spec: &ServiceSpec) -> anyhow::Result<()>;
    fn uninstall(&self) -> anyhow::Result<()>;
    fn status(&self) -> InstallState;   // 复用已有枚举
    fn restart(&self) -> anyhow::Result<()>;
}
pub struct ServiceSpec { pub program: PathBuf, pub args: Vec<String>, pub log_dir: PathBuf }
```

| 平台 | 机制 | 要点 |
|---|---|---|
| macOS | `~/Library/LaunchAgents/com.atomcode.webui.plist`，`RunAtLoad` + `KeepAlive{SuccessfulExit=false}` | `launchctl bootstrap gui/<uid>`；日志到产品目录 |
| Linux | `~/.config/systemd/user/atomcode-webui.service`，`Restart=on-failure` | `systemctl --user enable --now`；无 user bus（容器/SSH 无 linger）时明确报错，提示前台运行 |
| Windows | 任务计划程序，`/SC ONLOGON`，**用户级、不需要管理员** | 必须**无控制台窗口**启动（否则又是一个能被关掉的窗口）：Windows 子系统入口或 `CREATE_NO_WINDOW` 的小启动器，实现时二选一并实测 |

服务启动参数：`webui --serve-resident`（内部参数，不在帮助里展示）。与前台模式的区别：
不打开浏览器、不连中继、不响应「已有服务则打开」分支、端口被占时**报错退出而不扫描**、
写 token 文件与 pidfile。idle 看门狗本来就是关闭的（`idle_timeout_secs: 0`）。

`atomcode uninstall` 需要把常驻服务纳入清理（`crates/atomcode-cli/src/uninstall/`）。

## 4. 发现常驻服务

`atomcode webui`（非 `--serve-resident`）启动时：

1. 读 `<product>/webui-resident.json`（0600，内容 `{pid, port, token, instance_id, version}`）。
   不存在 → 未安装或未运行，走前台。
2. `GET http://127.0.0.1:<port>/health`（`/health` 免认证，已有），要求
   `service == "atomcode-daemon"` 且 `instance_id` 与文件一致。不一致 → 视为陈旧文件，走前台
   （不删文件：可能是另一个用户/另一个产品目录，删除由服务自身负责）。
3. 一致 → 打开 `http://127.0.0.1:<port>/?token=<token>`，退出 0。

前台模式下若 13457 被占且第 2 步校验通过（例如服务刚起、文件稍后才写），同样转为「打开」，
不再递增扫描另起一个。

## 5. 安全边界

前提：WebUI 认证后即可驱动 agent 执行命令，等价于本机用户权限的远程执行。

- **token 不持久**：生命周期 = 常驻进程生命周期。`--rotate` = 重启服务。
- **只绑 loopback**：常驻服务拒绝非 loopback 的 `--host`。暴露到局域网（明文 HTTP）或中继
  （外网可达）时，长时间有效的 token 风险显著放大，首版不支持；这两种场景继续用一次性前台
  模式。若以后要支持，需要单独的短时 token 与显式开关，另行设计。
- **token 文件**：沿用 `daemon_token_file` 的写法（Unix 0600 创建即设权限；Windows 走
  `atomic_write`）。实现时核实 Windows 上文件 ACL 仅当前用户可读（产品目录在用户 profile
  下，默认继承即为仅本人 + SYSTEM/Administrators），否则显式设置。服务退出时删除。
- **URL 中的 token**：保持现有 `?token=` → 302 → HttpOnly + SameSite=Strict cookie 的交接
  （`serve_webui_index`），地址栏与历史里不留 token。cookie 维持会话 cookie，不加 `Max-Age`。
- **路径**：token 文件、二进制副本、日志全部经宿主交入的 `ProductDirs`，不在库里写
  `.atomcode` 字面量或读 `ATOMCODE_HOME`（AGENTS.md 约束；`daemon_token_file` 现用
  `Config::config_dir()`，新代码不照抄这一点）。

已知代价：PWA / 书签直接打开会因无 cookie 而进不去，需要经 `atomcode webui` 或桌面快捷
方式进入。若后续确有需求，再评估持久 token（须同时具备 loopback 限定、可作废、cookie 有限
期三项）。

## 6. 与现有组件的关系

- 不新建 crate。服务注册放 `atomcode-schedule`（已有平台调度代码与测试替身），或抽出到
  其旁的模块；CLI 入口在 `atomcode-cli`。
- 服务进程本体就是现有 `atomcode_daemon::launch_webui` 路径加上 resident 选项，不另造
  server、不改 runtime 生命周期。
- 与 VSCode daemon（13456）、TUI 内 `/webui`（进程内 server）互不抢端口：TUI `/webui` 发现
  常驻服务在跑时，同样可以直接打开它（可选，二期）。

## 7. 测试

- `OsService` 各平台实现：注入 `CommandRunner`，断言生成的 plist / unit / schtasks 参数，
  与 `OsScheduler` 现有测试同法；非本平台实现以 `cfg(any(test, …))` 编入。
- 发现逻辑：纯函数 `classify(file, health) -> Open(url) | Foreground`，覆盖文件缺失、health
  失败、instance_id 不符、版本较旧提示。
- `--serve-resident` 端口被占时报错退出（不扫描）。
- `--install-service` + 非 loopback `--host` 被拒。
- token 文件权限（Unix 0600）。
- 真机：macOS / Windows / Linux 各一次「安装 → 关终端 → 重新登录 → `atomcode webui` 秒开
  → 卸载干净」。Windows 重点验无控制台窗口与 npx 安装路径。

## 8. 分期

1. **P1**：`OsService` + `--install-service/--uninstall-service/--service-status` +
   `--serve-resident` + 发现并打开 + 前台模式的一行提示 + uninstall 接入。
2. **P2**：`--rotate`；版本落后提示；TUI `/webui` 复用常驻服务；网站与 `docs/zh/webui`
   增加「常驻运行」说明。
3. **待需求**：持久 token / PWA 直开；常驻服务接中继。

## 9. 待定

- Windows 无窗口启动采用独立 GUI 子系统启动器还是 `CREATE_NO_WINDOW` 自拉起，需要实测
  任务计划程序下的表现后定。
- 二进制副本是否放进现有 updater 的自动升级范围（目前倾向不放，由用户显式重装）。
