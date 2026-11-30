# WebUI 常驻服务 —— 方案设计

> 状态：P1 已实现（与设计的差异见 §10）。日期：2026-11-30。基线：`release/v5.3.0` @ `ea1a043b6`。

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
| macOS | `~/Library/LaunchAgents/com.atomcode.webui.plist`，`RunAtLoad` + `KeepAlive{Crashed=true}` | `launchctl bootstrap gui/<uid>`；日志到产品目录 |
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

## 10. P1 实现记录（与上文设计的差异）

- **服务进程就是现有的 `atomcode daemon`**：`daemon --port <P> --idle-timeout 0 --client webui`。
  它本来就只绑 127.0.0.1、端口被占直接退出不扫描、启动后把 token 写进
  `daemon-<port>.json`（0600，Windows 写失败即退出）、`/shutdown` 优雅退出时删文件，并且
  兜底路由提供 WebUI 页面。所以没有新增 `--serve-resident`，daemon 代码只多导出一个读文件
  函数（`atomcode_daemon::read_daemon_token_file`）。§4 的 `webui-resident.json` 改为复用
  这份文件。
- **识别服务不用 `/health`**：`/health` 首次调用会对自身可执行文件算 SHA-256，233 MB 的 debug
  构建要约 14 秒，会让刚启动的服务被误判为不存在。改为：`GET /project` 不带 token 必须 401、
  带文件里的 token 必须 2xx。版本号只在 `--service-status` 里另取一次 `/health`。
- **登录项**：新 trait `atomcode_schedule::login_agent::LoginAgent`（不并进 `OsScheduler`）。
  macOS 是 LaunchAgent `com.atomcode.webui`（`RunAtLoad`、`KeepAlive{Crashed=true}`），
  Linux 是 `systemd --user` 的 `atomcode-webui.service`（`Restart=on-abnormal`，重装时
  `restart`）。**Windows 改用 HKCU `Run` 键而不是任务计划程序**：`schtasks /SC ONLOGON`
  通常需要管理员。`Run` 项启动 `atomcode webui --resident-launch`，它以
  `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` 拉起 daemon 后退出。代价：登录时启动器会
  闪一下控制台窗口，崩溃后不会自动重启（要等下次登录或重新安装）。
- **登录项的环境**：只带 `PATH`、`ATOMCODE_HOME`、`LANG`、`LC_ALL`。代理变量不带，因为可能
  含凭据，而 plist / unit 文件对其他本机用户可读。
- **端口**：`--port` 可改，装好的端口记在 `<product>/service/webui.json`；之后不带 `--port` 的
  `atomcode webui` 用这个端口找服务。安装前若端口被非常驻服务占着（典型是前台的
  `atomcode webui`），直接报错退出。
- **`atomcode uninstall`**：在杀进程之前先卸载常驻服务，否则 launchd/systemd 会把被杀的
  服务再拉起来。
- **审查后的修正**：
  - 只在崩溃（信号）后重启，出错退出（典型是端口被占，exit 1）不重启，免得每 30 秒拉起一次、
    无限写日志和上报。
  - 登录项工作目录设为用户主目录（launchd 默认是 `/`，`Run` 键启动时是 `System32`）。行为上的
    变化：常驻服务不再像前台 `atomcode webui` 那样以「运行命令时所在的目录」为项目，项目在页面里切换。
  - 常驻服务不提供中继和手机扫码；找到常驻服务时提示另开一个前台的
    `atomcode webui --port 13458`。
  - 安装中途失败会撤销已注册的登录项和已复制的文件；卸载时登录项注销失败也照样停服务、删文件，
    最后再报错；停不下来（没有 token 文件或不响应）时按可执行文件路径结束服务进程。
  - `atomcode uninstall` 在用户确认之后、杀进程之前才卸载常驻服务；回答 N 不再有副作用。
  - 阻塞的系统命令和文件复制放进 `spawn_blocking`。
- **第二轮审查的修正**：
  - **归属**：服务发现原来只验证 daemon token，会把 IDE 或手动起的 daemon 当成常驻服务，安装 /
    卸载会对它发 `/shutdown`。现在还要求写 token 文件的那个进程（文件里的 `pid`）运行的正是
    `<product>/service/bin/` 下的服务副本；不是就当作没有常驻服务，绝不去停它。
  - **停服**：`/shutdown` 后端口先关、进程会因为未结束的事件流（`/live`、`/schedules/events`）
    继续活着，原实现把「端口关了」当成功。现在等这个已确认归属的进程退出，5 秒没退就结束它，再确认
    退出；Windows 上这样才能删掉被锁的可执行文件。
  - **安装是事务**：先检查目标端口（被非常驻程序占着就直接报错，不动旧服务），再停旧服务、把旧
    二进制挪成 `.prev`；以新服务在端口上应答为提交点。之前任何一步失败：有旧服务就把二进制、端口、
    登录项恢复并重新启动它，没有就撤销本次安装。
  - **产品目录**：所有平台都把安装时解析出的产品目录显式写成 `ATOMCODE_HOME`；Windows 的 `Run`
    项不带环境变量，由启动器从自身位置（`<product>/service/bin/atomcode.exe`）推出产品目录（第三轮
    去掉了 `--resident-home` 参数，见下）。
  - **`--port 0`**：常驻安装直接拒绝（daemon 会绑随机端口、按实际端口写 token 文件，安装器找不到）；
    前台模式照旧支持。
- **第三轮审查的修正**：
  - **互斥**：安装与卸载共用二进制、`.prev` 备份、`webui.json` 和登录项，现在全程持有排他锁；第二个
    操作立即报错退出（锁的位置第五轮改到用户缓存目录，见下）。
  - **兜底停服要确认**：没有 token 文件、探测失败或停服超时时按路径结束进程；现在反复结束并检查，
    直到没有进程在运行服务副本才动文件，5 秒后仍有残留就报错、不删目录（Windows 会锁文件，Unix 会
    从已删除的文件继续运行）。安装前和回滚时用同一套。
  - **首装回滚如实报告**：注销登录项或删目录失败不再被吞掉，而是报「撤销时出错」并提示手动清理。
  - **`Run` 值长度**：Windows 只读 `Run` 值的前 260 个字符。去掉 `--resident-home`，参数只在含空格
    时加引号；命令仍超过 260 字符就拒绝安装，不写进注册表。
- **第四轮审查的修正**：
  - **登录项按产品目录命名**：原来登录项名固定为 `webui`（每个系统用户一个），锁和文件却随
    `ATOMCODE_HOME` 变，两个配置目录能各拿各的锁去改同一个登录项，用 B 卸载会注销 A 的服务。
    现在登录项名是 `webui-<产品目录规范路径 SHA-256 前 8 位>`（`com.atomcode.webui-…` /
    `atomcode-webui-….service` / `AtomCode-webui-…`），锁、归属、登录项是同一个标识。两个目录都装在
    同一端口时，后装的被端口预检拒绝。
  - **`atomcode uninstall` 遇服务卸载失败即停**：`remove_if_installed` 返回错误，入口打印后以
    部分失败退出码结束，不再继续删程序和数据，也不进入通用的杀进程流程。
  - **回滚还原原登录项**：`LoginAgent` 新增 `saved()` / `restore()`，取回并原样写回 plist、unit 或
    `Run` 值。重装在改动任何东西之前先存一份（读不到就不装），失败时原样恢复，而不是用新版本的
    参数重建（旧副本可能还依赖 `--resident-home` 这类已移除的参数）。
- **第五轮审查的修正**：
  - **早期版本的固定名登录项**：c3982a368–e50e0866f 注册的登录项叫 `webui`。安装、卸载、状态都会读它，
    只有定义里写的程序正是本产品目录的服务副本时才认作自己的；重装时和新登录项一起保存，新登录项装上时
    注销它，失败回滚时原样恢复；卸载时一并注销。读取失败按失败处理，不当成没有。
  - **Windows 读登录项改用注册表 API**：`reg query` 的退出码 1 既表示值不存在也表示失败。`RunKey` 改经
    `RunValues`（实现用 `winreg`），只有 `NotFound` 才算不存在，其他错误一律报错：重装不会在没备份的情况
    下继续，卸载不会误报已注销。
  - **整机卸载全程持锁**：锁文件移到用户缓存目录 `atomcode-<登录项名>.lock`（产品目录会在持锁时被删，
    Windows 删不掉打开着的文件），`atomcode uninstall` 一开始就取锁并持有到结束，没有装服务时也一样；
    取不到锁直接退出，不做任何清理。
- **第六轮审查的修正**：
  - **标识只定一次**：配置目录还不存在时，原来按原始路径算哈希，创建后改按规范路径，首装过程中锁和
    登录项的名字会变。现在规范化时取最深的已存在祖先再拼上其余部分（目录建出来前后结果相同），并在取锁
    时算一次、由锁携带，整个安装 / 卸载 / 回滚都用这一个名字。
  - **旧登录项按程序字段判归属**：不再全文子串匹配。`LoginAgent::program_of` 读各平台的可执行字段
    （plist 的 `Program` 或第一个 `ProgramArguments`，去 XML 转义；unit 的 `ExecStart=` 第一个词，去
    `\\ \" %% $$`；`Run` 值的第一个词），再按规范路径比较（程序已删时按字面比较）。
  - **卸载先读归属**：`--uninstall-service` 在注销、停服、删文件之前先确定早期登录项是否属于本配置；
    读取失败直接报错，不做任何改动。
- **第七轮审查的修正**：
  - **相对配置路径**：`ATOMCODE_HOME=profile` 这类相对路径在目录创建前规范化不出绝对路径，不同进程会算出
    不同的锁名。现在先按当前目录锚定成绝对路径（`std::path::absolute`）再规范化；而且是在取产品目录处
    就做，写进服务的 `ATOMCODE_HOME` 也是绝对路径（服务在主目录启动，相对路径会指到别处）。
  - **旧登录项无法判定时中止**：读得出定义但解析不出程序时，原来与「属于其他配置」一样当作不是自己的，
    卸载会继续删服务副本。现在区分不存在、属于其他配置、无法判定三种；无法判定是错误，安装、卸载、
    整机卸载都在改动前停下。
- 未做（留在 P2）：`--rotate`、版本落后提示、TUI `/webui` 复用常驻服务、网站与文档。
- 验证：login_agent 7 个单测（plist / unit / Run 键渲染与命令序列），webui_service 6 个单测
  （probe 的四种情况、参数、环境白名单），CLI 参数互斥测试，token 文件读回测试。本机手动验证
  了「daemon 启动后 0.2 秒内 `atomcode webui` 即识别并退出 0」、token 被篡改时回落前台、
  `/shutdown` 退出码 0 且删文件、非 loopback 安装被拒。**没有在真机上注册过登录项**
  （LaunchAgent / systemd / Run 键都只有单测），Windows 也没有实际编译 CLI crate。
