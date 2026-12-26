# AtomCode 更新日志

<!--
给编辑这份文件的人看的，这一段不会展示给用户。

- 每个版本一节，以 `## vX.Y.Z` 开头，后面可以跟同源版本和日期：
  `## v5.2.2（v5.2.0） (2026-10-10)`。
- 新版本加在最上面（顺序写错也没关系，展示时按版本号排）。
- 每节分三段，用这三个小标题（`/changelog` 里按页签展示）：
  - `### 概览`：一两段话，说这一版的核心是什么。显示在「概览」页最上面。
  - `### 更新内容`：功能与修复的列表，接在概览下面显示。里面还可以再用别的小标题分组
    （如 `### 修复`），都算更新内容。
  - `### Issues`：这一版关联的 issue，一行一个：`- [#1182 Windows 终端二维码显示异常](链接)`。
    界面上只显示「#编号 标题」，点击打开链接。有这一段才会出现「Issues」页签。
  - 三个小标题都不写也可以，整节当作更新内容。
- 升级后首次启动的一行提示，取「更新内容」前 3 条**顶层**列表项的加粗标题，
  所以把最想让人知道的写在前面，并给它一个加粗的短标题：
  `- **网页端按服务商管理模型**：……`
- 这份文件编译进二进制；改完要重新构建才看得到。
- Issues 段可以直接从 AtomGit 里程碑整理：正式发布默认只列已关闭的 issue；待发布版本经确认可包含标记 fixed 的未关闭条目，并注明收录范围。按编号排序，标题照原文。
- 英文版在 `CHANGELOG.en.md`，按同样的版本号逐节对应（小标题用 Overview / Changes）；
  英文界面读它，某个版本没有英文节时显示这里的中文节。Issues 只写在这份里，英文界面也显示这里的。
-->

## v5.3.2

### 更新内容

- **项目自带的放行规则须先授权**：项目里 `.claude/`、`.atomcode/` 下 `settings.json`、`settings.local.json` 的 `permissions.allow` 不再自动生效，打开别人的仓库不会再被它替你免掉审批；在项目目录运行 `atomcode trust` 查看并授权后，开新会话生效，文件一改动就要重新授权。`deny` 规则始终生效，用户目录和 `config.toml` 里的规则不受影响。以前在审批时保存到项目的规则也需要授权一次，之后新保存的会自动授权。（#1861）
- **登录服务短暂不可用时不再中断请求**：令牌临近过期而刷新遇到网络或服务端故障时，继续使用仍有效的令牌；已经过期则按退避自动重试，不再一次失败就结束回合。（#1920）
- **旧恢复工具留下的会话重新可见**：以前这类会话的元数据缺少来源摘要或类型不认识时，整场会话会从 `/resume` 列表消失；现在可以正常列出和恢复，对话内容不变。（#1343）
- **命令超时后转到后台继续跑**：以前命令跑到时限（默认 60 秒）就被停掉，已经跑的部分作废，模型往往再从头跑一遍。现在命令不停，转成后台任务，已有输出保留，结束后自动告诉模型；转后台后连续 30 分钟没有输出会停止，也可以在 `/work` 里手动停止。退出 AtomCode 或关闭终端窗口时，还在运行的命令（包括后台任务）会一并停止，不再留在系统里。想恢复原来的行为，在 `/config` 里把「命令超时后」设为 kill，或在 `config.toml` 写 `[coding] bash_timeout_action = "kill"`。`-p` 和质量模式下仍然到时限就停止。（#1692）
- **编辑服务商和设置不再丢掉内联写法的配置**：`config.toml` 里写成 `a = { api_key = "..." }` 这类单行形式时，以前新增或编辑账户会清掉其他账户、密钥和手写字段，删除则没有效果；现在都在原处修改。两处同时改配置时，刚删除的账户也不会再被写回来。在终端里重复添加同一个模型会直接提示已存在，旧格式账户改用 Ollama 时会一并去掉原来的密钥。（#1879）
- **历史很多的项目重新可以跨会话回忆**：一个项目的会话记录累计超过 512 MB 后，模型每次回忆其他会话都会失败；现在从最近的会话开始找，一次最多读 2 GB，没找完会说明还有几场没搜，可以按时间或会话缩小范围。查找时占用的内存也不再随历史增长。（#1915）
- **长会话退回早先位置和压缩更快**：以前会话的回合越多，退回很早的位置或压缩时等得越久，上百回合、几十 MB 的会话可能要好几秒；现在基本只随会话大小增长，结果与以前一致。（#1915）
- **查看或撤销长会话时不再挡住其他操作**：以前打开、撤销或压缩一个很大的会话时，改名、用量记录和回合收尾都得等它读完，磁盘慢时可能等到超时，用量记不上，甚至让正在运行的会话停下；现在互不影响。撤销涉及扩展注入的内容时不再卡 10 秒后报“会话被占用”，对话内容超过 64 MB 的会话也能撤销和压缩了。（#1915）
- **`/resume` 打开长会话更快**：以前选中一个会话要把它的完整记录反复读四遍，还会重读正要离开的会话；现在只读一遍。几十 MB 的会话打开时间约为原来的三分之一，网页端切换会话同样受益。
- **停止任务后不用再手动重连 MCP**：以前在 MCP 工具运行时按停止，那个服务就一直不可用，要到 `/mcp` 里手动重连；现在这一轮结束后自动恢复。被停止的调用不会重发，模型会知道它的结果未知、需要先核实；远程（HTTP）服务也会收到取消通知，支持的服务可以停下手上的工作。
- **MCP 连接更稳**：工具较多、分页返回的服务不再只显示第一页工具；HTTP 会话过期后自动新建，不再一直报 404；服务已给出答案但没关连接时，立即返回，不再等到超时；刷新登录令牌时不再卡住其他操作。
- **MCP 工具自动跟上变化**：服务在运行中增减工具后会自动更新，不用再重连；启动时网络不通或服务暂时不可用，会在后台自动重试 3 次，连上后工具直接可用。
- **MCP 长任务和启动失败处理更好**：工具持续上报进度时不再到 30 秒就中断，最长可到 10 分钟；本地服务启动失败时直接显示它输出的错误（例如缺少模块或密钥），不再只有一句 `Broken pipe`。
- **MCP 服务换了程序会重新询问**：以前对某个 MCP 工具选过“总是允许”后，把同名服务改成另一个程序，新程序会直接沿用这次允许；现在只要命令、参数、地址、环境变量或请求头变了，就会重新询问，配置没变的重连不受影响。在网页端修改或删除服务会立刻断开原来的程序，任务进行中也一样；启用或重连做不了时，会说明是任务正在进行还是 MCP 已暂停。
- **网页端可以使用插件命令和自定义命令**：在网页对话、`atomcode -p` 和定时任务里发送 `/插件名:命令 参数` 或 `/命令 参数`，会按命令文件的内容执行；以前模型只收到命令名，不知道要做什么。
- **技能文件的编码问题**：带 BOM 的 `SKILL.md`（部分 Windows 编辑器会这样保存）现在能正确读出名称和描述；不是 UTF-8 的文件会提示改存为 UTF-8。
- **大项目里搜索代码更快**：`grep` 现在同时读取多个文件（最多 8 个线程，不超过 CPU 核数），几万个文件的项目里要扫完全部文件的搜索明显变快，结果内容和顺序不变。机械硬盘上如果反而变慢，可以把 `[tools.search] threads` 设为 1。
- **插件能知道正在等你审批**：Hook 新增 `PermissionRequest` 事件，工具调用等待审批时触发，带上工具名和参数，可用来点亮状态灯或发提醒；自动模式和已放行的调用不触发。它只负责通知，不能替你批准或拒绝。（#1327）
- **插件可以直接给你发提示**：Hook 输出 `systemMessage` 时，内容只显示给你，不发给模型，例如提醒缺少依赖；也接受 `suppressOutput`。以前会话开始时的 Hook 输出这类 JSON，会被原样塞给模型。Hook 用退出码 2 拒绝、同时输出不含决定的 JSON 时，拒绝现在也会生效。（#1331）
- **编辑器可以通过 ACP 接入**：`atomcode acp` 现在会出现在命令帮助和补全里，并有了中英文文档，说明怎样接入 Zed、cc-connect 等支持 Agent Client Protocol 的客户端，以及支持范围。该功能仍是实验性的。（#1399）
- **看不了图片时说清原因**：当前模型不支持图片时，`read_file` 会说明这是图片、当前模型看不到，并让模型建议你换用支持图片的模型；图片超过 4 MB 时会说明是太大。以前都只说是无法显示的二进制文件。
- **PDF 直接读取**：`read_file` 直接提取 PDF 文本并标出页码，照常分页，不用先装转换工具。扫描页等文字不可靠的页会列出页码，并要求模型不要依赖上面的数字、先和你确认；加密、损坏或超时的文件会给出原因。解析在独立子进程中进行，遇到畸形文件也不会让会话退出。
- **对话右侧可以按提问快速跳转**：每条提问对应右侧一个刻度，鼠标移上去预览这一轮的提问和回复开头，点击跳过去，当前在读的那条会高亮；也可以用 `Alt+↑` / `Alt+↓` 在提问之间跳转。终端没有把鼠标交给 AtomCode、窗口不足 60 列或打开了滚动条时不显示刻度，也可以在 `/config` 里用 `ui.turn_rail` 关闭。
- **终端可以显示 AtomCode 的运行状态**：支持 OSC 7501（程序状态协议）的终端，现在能知道每个窗格里的 AtomCode 是空闲、工作中、等你处理（审批、回答问题或输入密码）、已完成还是出错，不用再自己配 Hook。只上报状态和等待的原因，不带命令、路径或对话内容；你主动停止的任务不会报成已完成。不支持该协议的终端不受影响，tmux 里暂不支持。
- **Herdr 终端版里显示名字并能恢复会话**：在 Herdr 的窗格里运行时，列表会显示 atomcode 和它的状态（工作中、等你处理或空闲），不用配置；Herdr 重启后会自动用 `atomcode --resume` 打开原来的会话（需要 Herdr 0.9.2 或更高版本）。
- **tmux 里不用设置就能用滚轮**：tmux 没开鼠标时，AtomCode 所在窗口只有它一个窗格（或窗格已放大）就会自动接管鼠标，滚轮直接翻对话，不再翻出旧消息；旁边有其他窗格时仍把鼠标留给终端，方便拖选那边的文字。拆分、关闭窗格或修改 tmux 的鼠标设置后自动切换，不用重启。`Ctrl+G`、`--no-mouse` 和 `[ui] mouse = false` 照旧有效。
- **鸿蒙 PC 上 `/desktop` 能打开已安装的桌面端**：以前装了也提示下载，现在直接启动。应用启动较慢时最多等 3 秒，新旧两版都装了也只打开新版；没能启动又无法确认是否已安装时，同时给出原因和下载地址。
- **调整窗口大小时不再丢失阅读位置**：往上翻看历史时缩放或拖动终端窗口，正在看的内容会留在屏幕上，来回拖动也不会越偏越远；停在底部时照常跟随最新输出。（#1458）
- **长会话打开更快、占用内存更少**：打开会话时不再反复读取同一份记录；加载完成和每轮对话结束后，会把用完的内存还给系统（Linux）。会话越长越明显，新会话不受影响。
- **意外退出后恢复会话不再丢失进度**：回复到一半时程序被关闭或崩溃，再打开这个会话会找回已保存的那部分回复，并提示上一轮没有正常结束、哪些工具结果未知，模型也会知道这一点。
- **修复两处可能让程序崩溃的问题**：终端窗口被压到只剩几列宽、输入框里有中文时，按上下键或点击不再崩溃；模型给出的文件编辑参数缺了冒号时，会按参数错误处理，不再让程序退出。
- **终端界面空闲时更省电**：没有任务在跑时，画面从每秒重算约 9 次降到 1 次；有任务时的动画和计时不变。
- **长任务压缩上下文时不再丢掉刚读的内容**：上下文快满时先总结较早的对话，不再抢先折叠全部工具输出；模型还没看过的结果会保留，单条大到放不下时才截断。长任务后接一句“继续”，也会保留最近的工作内容。给回复预留的空间改为实际请求的大小，减少因超长被拒后的重试。
- **Windows 安装脚本会校验下载的程序**：下载内容与发布的 sha256 不一致时不再安装；没有公布校验值的旧版本仍可安装，会给出提示。
- **日志不再越写越大**：网页服务等长期运行的进程，现在运行中也会检查日志大小，超过 5 MB 就轮转，只保留最近一份旧日志；以前只在启动时检查。多个进程共用日志时会一起切换到新文件。
- **网页端界面改版**：侧栏、对话、输入框和设置重新整理。「新建对话」放在最上面；工具调用收成安静的一行，只突出失败和仍在运行的；代码块标出语言，复制按钮跟随界面语言；设置合并成一个带左侧导航的面板，切换时不会丢掉没保存的模型配置。
- **网页端可以查看会话信息**：对话右上角新增「会话信息」，集中显示目录、分支、任务、团队成员和上下文用量；窗口够宽时默认显示在对话旁边，不挡文字，关掉后不再自动出现。自动化任务、技能和 MCP 都改成独立页面，技能按插件分组、每个一行，可以搜索，MCP 的错误原因完整显示。侧栏、浏览器标签页和安装到桌面的图标换成和官网一致的 Logo；新建对话页重新排版，输入框固定在正中，下方是三个常用的开始方式。
- **网页端的设置和侧栏更直接**：点齿轮直接打开设置，不再先弹菜单；设置占满整个窗口，左上角可返回应用。模型页按服务商分组，点模型前的圆点即可设为默认；改了一半的表单，关闭前会先确认。主题、语言、正文字号、界面缩放和过程详细程度都在「通用」一页，正文默认 14px，可选 15 或 16。侧栏里正在运行的会话用橙色圆点标出。
- **网页端对话更清爽**：连续的读取、搜索、修改收成一行，说明做了什么，点开看每一步；等待确认、失败和仍在运行的步骤不会被收起。对话右上角的「过程」可选简洁、标准、详细。代码按语言着色，运行命令时直接显示命令本身。
- **网页端工作区改成标签页**：文件、变更、每个打开的文件和终端各占一个标签，打开的文件占满整个面板。代码和差异带行号并着色，编辑时也一样，复制时不会带上行号。文件列表改为可展开的目录树，并可按文件名搜索整个项目（不含被 .gitignore 忽略的文件）。终端跟随浅色或深色主题；「变更」在较窄时改为上下排列。工作区默认占对话区宽度的 46%，可拖动调整，最多 70%。
- **网页端输入框重新排版**：模式移到左侧，与终端同步打开时有底色；模式和模型菜单改成同一样式，当前选项打勾。输入 / 先列出常用命令，带图标和名称；继续输入可搜索全部命令和技能，不再一打开就铺满技能。「＋」菜单里的技能改为打开技能页，选中后加在已写内容前面，不再清空草稿。
- **网页端审批和提问更好读**：审批卡直接显示要运行的命令，修改文件时显示路径和改动，其余参数逐项列出；会伪装内容的不可见字符会标出来。提问时整行都能点，编辑收成行尾的小图标。
- **网页端选模型不再多点一次**：选了不支持调整思考强度的模型后，再点模型名会直接打开列表。英文界面下，输入框和对话顶部的按钮不再重叠。
- **网页端的三个弹窗重新整理**：「按模式选模型」每个模式一块，模型和思考强度并排。「切换工作目录」只留一个主按钮；手动输入路径后直接确认，会切到输入的目录，以前会停在旧目录。「源代码管理」把提交框固定在底部，差异带颜色和行号，远端和凭据默认收起，点弹窗外面不会丢掉写了一半的提交信息。
- **网页端报错和文字更好读**：后台没有说明原因时，会写清楚是什么情况、可以怎么做，不再显示一串接口地址。报错、按钮、时间等文字和背景的对比更清楚。
- **网页端同步会话更可靠**：服务刚启动时直接打开同步会话，不再报错并一直停在「检查连接中」；刚打开会话就发消息，这条消息和回复不会再从页面上消失；按模式绑定的思考强度，发消息后继续有效，以前会被悄悄换回模型自己的设置；配置没变时，发消息也不会再无故重新加载模型。
- **按模式选模型在对话后也能切换**：给 Plan 或 Build 绑定了模型时，以前在终端里聊过一轮，再切换模式会一直提示「先停止当前任务」，同步的网页也切不了；现在回合结束后就能切换。
- **新建对话后可以马上打字**：以前网页端点「新建对话」后页面会闪一下，这时输入的字可能丢失；现在不再闪动，光标也留在输入框里。
- **网页端会话内搜索不再被挡住**：打开「会话信息」时，按 Ctrl+F（macOS 为 ⌘F）出现的搜索框会让到面板旁边，上一条、下一条和关闭按钮都能点到。
- **网页端可以管理 MCP 和技能**：MCP 页可以添加、编辑、停用、删除用户级服务（本地命令或 HTTP），也能粘贴 JSON 批量导入，导入和编辑后的服务默认停用；技能页分成已安装、技能市场和自定义，可以自己写技能，也可以从 SkillHub 查找、安装、更新和卸载插件。只改你自己的用户配置，不动项目里的文件；需要启用令牌认证，否则只能查看。
- **更新插件失败时保留旧版本**：更新用户级插件会先下载好再替换，网络中断或取消都不会弄丢已装好的插件；插件在市场里换了位置时，更新会自动跟过去。
- **网页端提示统一**：通知、警告和错误用同一种样式，都能看清是什么、能做什么；不再弹浏览器自带的提示框和确认框。
- **网页端更稳更快**：长回复输出时不再反复处理已写完的部分；某个界面出错时只影响它自己，可以就地重试；通过局域网 http 地址打开时也能复制。
- **网页端加载和思考有了反馈**：启动时不再白屏，深色主题不会先闪一下白；会话和列表加载时先显示轮廓，很快就能加载好时不会出现；思考时用会转动的 AtomCode 标识表示仍在进行。系统设置了减少动态效果时动画会关闭。
- **图片和附件更好查看**：输入框里的图片发送前就能点开检查；对话、附件和工作区里的图片共用一个查看器，多张可用方向键切换，点图片在适合窗口和原始大小之间切换，也能下载。
- **网页端打开更快**：页面脚本和样式压缩传输并由浏览器缓存，再次打开几乎不用重新下载；公式渲染改为用到时才加载。用手机或通过远程地址打开时最明显。
- **图片可以直接拖进网页端**：拖到页面任意位置就会加入输入框；以前浏览器会离开对话去打开那张图。
- **桌面端不再显示「运行环境」页**：它安装的插件只能在 Android 应用里运行，在电脑上只会报错，还会扫描整个用户目录。Android 上不变，从电脑浏览器连接手机时也仍可使用。
- **上下文总结失败不再反复等待**：总结服务超时、限流或故障时，不再换一种方式重发，同一轮里也不再每次请求前都重试；超时只等一次。5 分钟后或下一轮会重新尝试，手动 `/compact` 不受限制。
- **小窗口模型的长任务不再提前中断**：上下文窗口较小（如 48K）时，会先总结较早的内容再继续，不再直接报错；确实放不下时，会说明是上下文空间不足，不再提示联系服务商。
- **压缩提示跟随界面语言**：自动压缩和总结失败的提示不再中英文混用。
- **模型服务一直不出内容时更早停下**：服务接受了请求却始终没有内容时，以前会反复重试，最长约 1 小时；现在累计等待约 20 分钟就停止并说明原因。正在正常输出的长回复不受影响。
- **自动重试看得见了**：模型服务出错、自动重试超过 10 秒时，终端会显示“模型服务暂时不稳定，正在自动重试”，不再一直只显示“正在等待模型”。
- **`-p` 因限流停止时返回非 0 退出码**：遇到限流或额度用完、任务没有完成时，以前退出码是 0，脚本会当成成功；现在返回 1。等待限流时也会显示真实的等待秒数。依赖原来退出码的脚本需要调整。
- **模型请求的错误提示更准确**：服务返回空白的 400、而对话离上限还很远时，不再误报上下文空间不足；断线后正在接着生成时，不再显示“模型请求失败”；服务要求稍后再试时，会说明要等多久。

## v5.3.1 (2026-12-24)

### 概览

这一版的主题是更顺手的对话与多开体验。回合中的消息现在可以排队，TUI 与 WebUI 共用同一套 runtime 队列；每回合的文件变更会持久化并在两端展示；daemon 能并行承载多个会话，审批模式按会话生效。工具与配置继续增强：`read_file` 直接读取 Office 文档，CLI 可查询模型与用量，`mcp add` 支持 HTTP 服务，TUI 状态栏可自定义。压缩路径、工具参数矫正、SSH 口令握手和代理恢复等一批稳定性问题也同步修复。

### 更新内容

- **回合中消息排队**：新增 runtime 队列，TUI 通过 `/queue`、WebUI 通过输入框上方卡片管理待发消息；当前回合正常结束后逐条执行，取消、出错或替换时全部退回输入框，绝不自动执行；「引导」可把排队消息作为插话送进当前回合。TUI 与 WebUI 共用同一队列。
- **每回合文件变更可查**：复用工作区检查点，把实际增删统计写入会话事件日志，WebUI 与 TUI 都能看到每个回合改了哪些文件、改了多少行；回合中经 Git 同步（合并、拉取等）引入的文件不再计入本轮变更，只有本回合真正改动的文件才算，撤销与回退记录仍完整保留磁盘上的全部变化。
- **多会话并行与按会话审批**：WebUI 的多个对话可以与内嵌 TUI 独立并行运行，不互相打断；审批模式按会话生效，被其他进程占用的会话切换时自动复制，`/health` 统计全部会话。
- **Office 文档直接读取**：`read_file` 直接提取 `.docx`/`.xlsx`/`.pptx` 文本并照常分页，计划模式下也能读文档；解压与提取有大小上限，加密、旧格式、损坏文件会给出原因。
- **CLI 模型与用量查询**：新增查询与设置默认模型、查询套餐及会话用量的 CLI 命令。
- **MCP HTTP 服务配置**：`mcp add` 支持配置 HTTP 服务、请求头和作用域。
- **上下文压缩修复**：按实际输入预算降级压缩并在服务失败时保留对话；溢出摘要不完整时确定性降级；摘要按网关能力关闭或降低思考强度，思考耗尽输出上限时放宽一次重试，并细分不完整原因。
- **工具调用与搜索替换**：按工具 schema 矫正被引号包裹的标量参数与数组类型，调度、审批、执行和恢复共用修复后的调用；`search_replace` 失效令牌先于预期数量判定，并点名原因与文件。
- **TUI 增强**：状态栏字段与颜色可在 `/config` 自定义，新增额度等字段并对窄屏按规则整段隐藏；输入框附图时在右侧预览最后一张；新增 `/retitle` 按会话最新内容重新生成标题，并防止迟到标题覆盖手动改名；`/usage` 页随回合刷新额度与用量。另修复 HarmonyOS 无色模式光标、无图片终端像素吉祥物、工具图片缩进与连续编号等展示问题。
- **WebUI 与聊天交互**：侧栏显示 CodingPlan 剩余额度并整合账号菜单，Git 入口移至工作区标题栏，运行环境收进账号菜单；改进聊天体验，支持粘贴文件到输入框、跨回合恢复推理内容、按回合折叠处理过程与最终答案。
- **认证与代理**：SSH passphrase 握手改为显式状态机，以退出码为最终裁决，消除回显竞态导致的误报拒绝；登录与 CodingPlan 跟随系统代理恢复，网络故障不再误触发重新登录。
- **ACP 用量统计**：v1 和 v2 用量更新中附带单次调用的缓存命中统计。
- **历史对话多时列表打开更快**：只重读有变化的会话文件，并同时读取多个文件；对话进行中刷新 WebUI 侧栏或 TUI `/resume`，不再把全部历史重读一遍。
- **慢盘不再拖住对话列表**：历史对话的工作目录在网络盘、休眠硬盘等响应慢的盘上时，WebUI 侧栏、会话搜索和 TUI `/resume` 不再逐条等待；同一目录只检查一次，最多等 0.3 秒。
- **终端启动更快**：修复 v5.3.0 起 Linux 上每次启动多花约 70 毫秒的问题；登记过 SSH 密钥时改为界面出现后在后台加载，系统密钥环无响应不再让启动卡住，加载失败会在界面中提示。
- **Linux 上记住 SSH 口令的提示更清楚**：Linux 暂不支持用 `/git-auth` 记住口令，原先只报「Permission denied」，现在说明原因并提示改用 `ssh-add`；用 `ssh-add` 加载的密钥不受影响。
- **撤销会带走随消息附带的内容**：撤销一条消息时，只为它附带的工作区提醒和 Skill 正文（手动调用或自动加载）一并撤回，模型不再看到，会话也不必为此重建；非 Git 目录位于单独挂载的分区时，不再误报工作区状态未知。
- **节日装饰**：元旦（2027 年 1 月 1 日至 10 日）显示烟花，春节（2 月 1 日至 21 日）显示灯笼，出现在 TUI 欢迎页、`/status` 与 `/usage` 面板的 Status、Usage、Stats 三页和 WebUI 新对话页；空间不够时自动不显示，可在 `/config` 的「节日装饰」或 WebUI 外观设置里关闭。电脑睡眠后日期不再偏慢，过夜后新开对话即可显示当天的装饰。
- **`/goal` 评估时状态行保持运行动画**：评估目标是否完成期间，底部状态行的小猫不再消失。
- **JetBrains 插件无法显示消息时说明原因**：IDE 内置浏览器组件 JCEF 没有启动时，用中英文给出原因、解决步骤和可复制的版本信息，并停用发送，已输入的文字会保留。
- **VS Code 运行中切换审批模式立即生效**：切到 Auto 后，当前这轮已弹出的审批自动放行并收起，后续不再询问；切回 Build 会重新询问。只影响当前窗口的任务，明确要求本人确认的操作仍会询问。
- **TUI 输入框按词编辑**：`Ctrl+←/→`（或 `Alt+←/→`、`Alt+B/F`）按词移动，`Ctrl+Backspace`、`Alt+Backspace` 与 `Ctrl+W` 一样删除前一个词；删词改为在标点、中英文交界和换行处停下，不再越过标点删掉整句中文，也不会删到上一行（中间没有标点的连续中文仍算一个词）；上下移动经过短行后回到原来的列。
- **tmux 关闭鼠标时滚轮不再翻出旧输入**：tmux 设为 `mouse off`（默认值）时，终端把滚轮一次发成几个方向键的，现在滚动对话；每格只发一个方向键的终端与按键无法区分，触控板慢滑也是如此，仍需在 tmux 中启用鼠标；启动提示会给出要运行的命令。
- **限流时不再连续重试**：服务器返回 `Retry-After: 0` 或已过期的时间时，按递增间隔重试，不再瞬间用完重试次数后停下。
- **WebUI 持续显示压缩进度**：输入框上方显示正在压缩、已用时间，以及等待模型、回复、重试等状态，刷新或断线重连后仍在；共享会话自动压缩时另显示触发时的上下文占用。压缩中点开其他会话只会只读浏览，不再中断压缩；新建对话和切换目录会提示等压缩完成；此时按回车会提示等压缩完成，已输入的内容保留。
- **压缩中不会因切换会话而白费**：手动 `/compact` 进行时，新建、恢复、Fork 会话和切换目录会提示稍后再试，不再中断压缩；空闲时的 `/compact` 现在可以按 Esc 停止（之前按了没有效果），停止后历史不变，即可切换。
- **对话开场更省上下文**：低频工具改为用到时再加载，并精简了重复的提示。
- **WebUI 可以停止压缩**：回合之间手动压缩时也会显示停止按钮，摘要卡住时点一下即可停止，历史保持不变；与终端共享的会话刷新页面后仍可停止。同时修复刚共享终端会话、或在终端切换模式后，网页可能漏掉紧接着的一条事件（例如不显示压缩进度）。
- **WebUI 断线后翻看历史更可靠**：翻页加载历史对话失败时，滚动不再反复触发失败请求；提示按原因区分——无法加载这段对话、连不上本机 AtomCode、连不上中继——并保留重试按钮；浏览器恢复联网后自动重试。
- **模型请求可以单独设置代理**：在 `/config` 的「模型代理地址」填写后，只有模型请求走这个代理，命令行、网页抓取和 MCP 等仍按「网络代理」的设置；从下一次请求开始生效，不用重启（#1913）。默认与网络代理相同，原有行为不变；代理连不上时会指明是模型代理，不会悄悄改走直连。「网络代理」也可以在 `/config` 里切换。
- **WebUI 并行会话可以删除，回复即时显示**：在终端共享的 WebUI 里打开过的其他会话，空闲后不再提示“还在别处打开着”而无法删除；切换或新建会话后发送消息，回复会直接显示，不用刷新页面；在这些会话里引导或移除排队消息也不再作用到终端的会话（#1905）。
- **WebUI 同步按钮决定终端是否跟随**：同步开着时，在 WebUI 切换或新建会话，终端会一起切过去，正在运行的任务转到后台继续；同一浏览器有多个同步窗口时，切换的那个窗口自动转为独立会话，终端和其他窗口都不受影响，点同步按钮可让终端切到当前窗口的会话。有任务运行、或正在等待审批或回答时，点开别的会话也直接显示输入框，不再先进入只读页；等待中的问题留在原会话，终端停在原处，回去即可回答；等待下一轮的 goal/loop、进行中的压缩和排队消息会留在后台继续，任务失败时退回的排队消息在回到原会话后放进输入框（#1905）。
- **改动文件很多的回合也能 `/rewind`**：一个回合改动上万个文件时（例如编译产物已被 Git 跟踪），原先会提示回退点无法保存，`/rewind` 里也找不到这一回合（#1912）。现在回退点照常保留，放不下的文件明细只显示总数，代码仍可完整恢复；会话记录里过长的文件列表同样只保留总数，避免会话文件迅速变大。
- **保存配置不再丢失「上游重试次数」**：用 `/proxy` 切换代理或保存服务商时，`config.toml` 里的 `upstream_retry_max_attempts` 会被清掉、恢复成默认值，现在会保留。
- **装了 DSH 插件时终端启动更快**：界面不再等插件的 Node 进程就绪，它改在后台启动；第一次提问会等它准备好，插件的工具和检查不会被跳过。刚打开的一两秒内，插件命令可能还没有出现在列表里。
- **其他修复**：CodingPlan 启动同步统一并保留用户推理强度，未 `/login` 时启动仍能恢复模型，配置无变化时不改写 `config.toml`；会话建议优先预测用户对最后一条提问的回答；安装脚本兼容多行 `latest.json` 的 sha256 解析；技能可读取 AtomGit Issue 正文并按故障证据自动加载排障工作流；移除为 HarmonyBrew 预留的 `distro-pm` 构建；补齐 Android ARM64 的 Termux 安装与下载入口。

### Issues

本节收录 [v5.3.1 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/55)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#1873 Code Review: Session Persistence Subsystem (`session/*`)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1873)
- [#1887 Code Review: auth/ssh/oauth crate 剩余项跟踪（#1882 后续）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1887)
- [#1890 ACP：建议补齐客户端可观测性与会话管理能力（压缩事件/MCP-over-ACP/session-list/缓存字段）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1890)
- [#1891 [Feature] 每回合「改了哪些文件、改了多少行」应由 harness 确定性记录与展示，而不是靠模型报告](https://atomgit.com/atomgit_atomcode/atomcode/issues/1891)
- [#1902 /webui 启动后默认不能选择模型，仅默认Qwen4, 在控制台下/login一次后再刷新web才可以出来glm5.3](https://atomgit.com/atomgit_atomcode/atomcode/issues/1902)
- [#1903 webui中增加额度剩余功能，防止请求超限后中断任务](https://atomgit.com/atomgit_atomcode/atomcode/issues/1903)
- [#1904 TUI中/usage中显示的额度不能及时显示用量，只有每次重新/usage才显示实际用量](https://atomgit.com/atomgit_atomcode/atomcode/issues/1904)
- [#1905 webui中无法同时开多个对话，只能启动2个cli端后才能分别新建各自对话](https://atomgit.com/atomgit_atomcode/atomcode/issues/1905)
- [#1906 atomcode cli客户端补充 TUI内部的/model, /usage等命令以方便在其它应用中通过cli集成](https://atomgit.com/atomgit_atomcode/atomcode/issues/1906)
- [#1907 上下文压缩摘要不完整导致长会话无法继续，请求超出 context window 且压缩前后 token 数不变](https://atomgit.com/atomgit_atomcode/atomcode/issues/1907)
- [#1908 [共创大赛][Bug] HarmonyOS 7中的两个展示问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1908)
- [#1909 多条提示词要支持排队模式，当前仅支持插话模式](https://atomgit.com/atomgit_atomcode/atomcode/issues/1909)
- [#1912 linux终端下执行提交推送后：(rewind ledger over budget: limit 4194304, got 7686670 (over by 3492366)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1912)
- [#1913 [feature]关于代理的使用，希望有两套代理，一套应用于大模型调用的服务，一套用于本地业务](https://atomgit.com/atomgit_atomcode/atomcode/issues/1913)

## v5.3.0 (2026-12-16)

### 概览

这一版的主题是长会话稳定性、插件生态与多开体验。DSH 插件正式接入 CodingRuntime 与 WebUI，可信插件的工具、视图、命令和工作台面板可以直接运行；后台任务有了自己的门面，多个会话可以同时活着；终端与网页端同步跟进一批交互增强；性能做了成体系的一轮优化；推理与压缩路径、ACP 协议和一批日常缺陷均已修复。发布前还补上几处收尾：正文复读提前停止、压缩通知信息完整化、`resume` 真正支持 `-p` 无头续跑。

### 更新内容

- **DSH 插件接入运行时**：独立 DSH 工具经 CodingRuntime 运行，可信插件桥接到原生驱动，WebUI 承载插件的视图、命令与工作台面板，安装与配置有引导。随附的 DSH 运行时跟进到上游 0.3.0-rc.2。
- **后台任务管理**：新增 `/work` 查看与丢弃后台任务，状态栏右侧提示后台任务运行状态；daemon 的 live 视图按会话分片，多个会话可以同时活着。
- **Jujutsu 识别**：会话上下文与状态栏识别 jj（Jujutsu）仓库，减少重复探测，模型不再把 jj 仓库当成非 git 仓库。
- **会话与性能**：会话元数据按 (path, mtime, len) 缓存，清理元数据缓存时借用路径；读会话事实改为借用，不再每次深拷贝整个对话；大文件显式窗口改为流式读取，新增 `read_at` 有界窗口读取；多开时按实例分核，worker 数按实例数共享。
- **会话引用与长会话统计**：引用会话时跳过事件日志末尾未写完的记录，标记因分页预算截断的消息；回合统计直接写入索引，对话超过快照上限时统计仍可保存。
- **TUI 交互**：回复里显示 web sources；点击吸顶提问栏定位原始消息；点击推理状态切换实时推理；页脚在 Git 分支旁显示项目名。
- **WebUI 增强**：实时会话支持 goal 命令；`[webui] port / host` 可持久化到配置；WebUI 可设为常驻服务，`npx webui` 遇到常驻服务直接打开；EditFile 行显示本次改动的行数 (+N -M)；补上 CSP 与安全响应头；流式回复按窗口合并分片，Markdown 解析次数不再跟随分片数。
- **CLI 与 ACP**：`status` 与已保存会话列表支持 JSON 输出；headless 提示可附加本地图片；ACP 支持编辑器内嵌的文件上下文（embeddedContext）；daemon `/chat` 新增 `isolated_workspace` 参数。
- **`resume` 真正支持 `-p` 无头续跑**：修复 `resume` 子命令不支持帮助文档宣称的 `-p` 参数的问题（#1867），无头会话可以正常续跑。
- **正文复读提前停止**：回复陷入重复循环时提前终止生成，不再空耗 token 与等待。
- **ACP 协议修复**：`available_commands_update` 广播的本地命令（`/compact` 等）在 v2 wire 下真正执行，不再被当成提问；`session/new` 的 `mcpServers` 被忽略时在响应 `_meta` 中说明；压缩生命周期事件转发到 wire，压缩提示带上移除条数与字节变化。
- **新增 `atomcode skill check`**：启动前校验 skill 并报告文件与行号诊断。
- **推理与压缩修复**：推理-only 模型停止可恢复、推理占位符拆分与重复处理、推理与工具批次顺序保持、压缩压力与中断处理修正、请求 token 估算溢出防护；压缩摘要中的用户要求带适用范围。
- **Git 与门禁审查**：门禁审查改为只预览暂存差异条目、按暂存 diff 限定提交审查、审查过的提交支持 tail/head 裁剪输出；取消卡住的 Git 工作区检查点。
- **子代理与外部代理**：识别 Claude Code 额度变体并退避；外部代理输出限制与读取错误保留；只读委派单轮并行执行；stderr 诊断整理与超长事件记录。
- **平台与构建**：支持编译 aarch64-linux-android（Termux），安装、升级与发布清单识别 android-arm64；机器本地状态迁入 `local/` 并前置通配 gitignore 哨兵；剩余硬编码英文用户提示接入中英双语表。
- **官网与文档**：整站对齐新主视觉，首屏换为 3D 机械控制台并适配深色/浅色；新增 WebUI 的 npx 启动入口。

### Issues

本节收录 [v5.3.0 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/53)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#1800 [共创大赛][Bug] atomcode提示一直无法连接到服务器](https://atomgit.com/atomgit_atomcode/atomcode/issues/1800)
- [#1814 提案：status 与会话列表的 JSON 接口（面向桌面客户端 / IDE 集成场景）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1814)
- [#1848 perf(read_file): 大文件显式窗口改为流式读取](https://atomgit.com/atomgit_atomcode/atomcode/issues/1848)
- [#1851 [Bug] WebUI 回合中断后该会话被判「没有消息」，此后无法再切回（RuntimeRejected: That session has no messages yet）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1851)
- [#1852 atomcode v5.2.10版本在正常使用中突然无法输入任何字符到输入框里。只能重启程序才可以。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1852)
- [#1853 [Feature] 增加 atomcode skill check：启动前校验 skill 并报告文件与行号](https://atomgit.com/atomgit_atomcode/atomcode/issues/1853)
- [#1854 [Feature] config.toml 支持 [webui] port / host 持久化，免去每次命令行传参](https://atomgit.com/atomgit_atomcode/atomcode/issues/1854)
- [#1855 门禁审查应改为只预览「暂存差异条目」（git diff --cached --name-status，本例只有 1 行）而不是全量 index；或把上限随 index 大小自适应。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1855)
- [#1857 [Security] WebUI 缺少 CSP 和安全响应头](https://atomgit.com/atomgit_atomcode/atomcode/issues/1857)
- [#1858 web_fetch：HTML 转文本与实体解码存在多趟全量扫描](https://atomgit.com/atomgit_atomcode/atomcode/issues/1858)
- [#1860 关于新模型 Qwen4-35B-A3B识别图片的bug。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1860)
- [#1862 [性能] 会话列表按 (path, mtime, len) 缓存 meta](https://atomgit.com/atomgit_atomcode/atomcode/issues/1862)
- [#1863 Code Review: AtomCode Harness](https://atomgit.com/atomgit_atomcode/atomcode/issues/1863)
- [#1864 Code Review: atomcode-kernel (provided modules)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1864)
- [#1865 Code Review: `atomcode_kernel::agent` (mod.rs / catalog.rs / description.rs / engine.rs)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1865)
- [#1867 [Bug] resume 子命令不支持帮助文档宣称的 -p 无头参数（v5.2.10）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1867)
- [#1868 AtomCode 无法识别 jj（Jujutsu）版本控制，导致模型对仓库状态认知混乱](https://atomgit.com/atomgit_atomcode/atomcode/issues/1868)
- [#1875 Code Review: External-Agent Subagent Drivers](https://atomgit.com/atomgit_atomcode/atomcode/issues/1875)
- [#1877 Code Review: `atomcode` CodingPlan Module](https://atomgit.com/atomgit_atomcode/atomcode/issues/1877)
- [#1882 Code Review: auth/ssh/oauth crate](https://atomgit.com/atomgit_atomcode/atomcode/issues/1882)
- [#1888 ACP：available_commands_update 广播的本地命令（/compact 等）在 v2 wire 下不生效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1888)
- [#1889 ACP：session/new 的 mcpServers 字段被静默丢弃（无错误无告警），客户端无法按协议注入工具](https://atomgit.com/atomgit_atomcode/atomcode/issues/1889)
- [#1892 ACP：压缩生命周期事件（CompactionStarted/Compacted）未转发到 wire，客户端对压缩零感知【自 #1890 拆出·缺陷】](https://atomgit.com/atomgit_atomcode/atomcode/issues/1892)
- [#1893 [性能] WebUI 流式回复按分片重复解析整段 Markdown](https://atomgit.com/atomgit_atomcode/atomcode/issues/1893)
- [#1895 [讨论] 重复熔断的签名不含结果，编译-改-再编译的合法迭代可能被 RepeatLoop 误停](https://atomgit.com/atomgit_atomcode/atomcode/issues/1895)
- [#1898 审批弹窗的决策在 GitCode 前端送不回会话：300s 超时后静默判负，且不可投递的应答被静默丢弃](https://atomgit.com/atomgit_atomcode/atomcode/issues/1898)

## v5.2.10 (2026-11-30)

### 概览

安全修复版本，建议所有用户升级。项目自带的命令（`.hooks.json`，以及项目 skill / 命令里的 shell 片段与工具预授权）不再自动生效，须先用 `atomcode trust` 查看并授权。此外还修掉了一批影响面明确的日常缺陷：首次启动 provider 配置被卡住、Windows 上 WebUI 文件选择器面包屑报「os error 123」、tmux 里复制粘贴失效、机器睡眠导致流式假超时；压缩摘要里用户提出的要求现在带适用范围，多次压缩后仍保留、随任务结束移除。

### 更新内容

- **项目自带的命令须先授权**：项目目录下的 `.hooks.json` 在授权前不加载，TUI、`-p`、ACP 与 daemon 一致；授权绑定当前目录与文件内容，文件变化或换目录后须重新授权。未加载时启动会提示。**依赖项目 hook 做拦截或审计的，升级后请先授权。**
- **项目 skill 与命令同样适用**：授权前，内嵌的 shell 片段保留为文字，`allowed-tools` 不生效，内容仍可正常读取和使用。用户目录下的 skill 与已安装插件不受影响。
- **新增 `atomcode trust`**：列出项目要运行的命令并询问是否授权；`--yes` 供已审阅的自动化使用，`--revoke` 撤销。
- **skill 的 shell 片段遵守 Bash 拒绝规则**：被 `deny` 的命令不再执行；命令的输出只作为文字，不会再被当作片段执行。
- **暂存的升级包不再造成降级**：启动时只应用比当前更新的暂存版本，其余直接丢弃。此前手动安装新版后，遗留的旧暂存包会在下次启动时把它换回旧版。
- **压缩后用户要求仍保留**：用户提出的要求带适用范围写进压缩摘要——仅限本次的要求随任务结束移除，持续性的要求在多次压缩后仍保留。
- **首次启动 provider 配置修复**：首次配置光标落在首个服务商，Esc 可跳过引导；模式短文案与审批策略对齐，auto 模式文案注明定时任务变更例外；前端测试改用 /quit 正常退出。
- **Windows 文件选择器修复**：归一化 Windows 路径分隔符，修复 WebUI 文件/目录选择器点击面包屑报「os error 123」的问题，选择器可选状态改由成功响应显式驱动，导航发起时立即清除旧状态（[#1850](https://atomgit.com/atomgit_atomcode/atomcode/issues/1850)）。
- **tmux 复制粘贴修复**：tmux 内复制交给 tmux 转发，多客户端时复制转给所有终端，按当前 attach 的终端判断是否远端，修复本机重新 attach 后无法粘贴/复制、Ctrl+V 贴图持锁读剪贴板等问题。
- **其他修复**：流超时计入机器睡眠时间，睡眠唤醒后不再假超时；后台审查容忍字符串 scope，工具失败不再误报成 ProviderError；bash/pwsh 工具描述提前说明 git commit 要单独执行。
- **官网与文档**：主题默认深色，工作流程时间线改为「出错时间线」直观对比验证节奏，新增 WebUI 的 npx 启动入口，修复更新日志目录滚动与关联 Issues 文案。

### Issues

本节收录 [v5.2.10 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/1142325?iid=54)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#1849 [共创大赛]-[Feature] TUI无法粘贴密钥 | WebUI在无连通服务方密钥时无法启动 | 互斥](https://atomgit.com/atomgit_atomcode/atomcode/issues/1849)
- [#1850 [Bug] WebUI 文件选择器在 Windows 下点击面包屑必现报错「os error 123」，且无法选择目录、不支持拖拽上传](https://atomgit.com/atomgit_atomcode/atomcode/issues/1850)

## v5.2.9 (2026-11-26)

### 概览

这一版的主题是团队协作、长会话稳定性与日常操作体验。团队成员之间可以在授权下直接交接，不必全部经 lead 中转，成员还能按需开启申请预算与任务成本记账；会话侧补上跨项目浏览与恢复、旧会话预览与清理，写文件加了写保护——本会话没碰过的已有文件不会被覆盖，压缩前的评审原文也能重新展开。长回合跑完后可以要点一段回顾，工作台也能整棵浏览并下载会话工作区里的文件。

终端与网页端同步改版：`/provider` 改为列表 → 详情两层，WebUI 的 Git 面板改成 VSCode 式源控制并可只读查看团队成员对话。安全侧，本地 API 鉴权失败按次数限流，token 校验改为常量时间比较。性能侧，流式回复改为原地追加与增量渲染，会话历史与事件日志改为增量读取，file-index 过滤不再逐项做小写转换。

### 更新内容

- **团队成员间授权直达交接**：成员可以在授权下直接向对方交接任务与结论，不必全部经 lead 中转；`tell_parent` 要求交付内容真正进入汇报，派只读成员时当场说明交付方式，成员在进度汇报后停下会唤醒 lead，成员报告完成时提醒 lead 核对后再停掉它。成员可按需开启申请预算与任务成本记账，角色可按职责直查只读 MCP 工具并复核结果，交付校验会区分有无 shell 的成员。
- **团队角色的模型与工具授权**：角色可写 `model: inherit`（沿用会话模型）或 `model: auto`（按难度在可委派且有档位的模型里选：简单档取最弱、困难档取最强；可委派模型不足两个、或当前模型不在候选内时就不选）。这两种写法下再显式指定模型会被拒绝。未写 `model` 且难度为 simple 时走 `llm-utility` 档位。角色文件里点名的模型不在目录中会直接失败，不回落成别的模型。`tools` 与 `allowed_tools` 是同一个列表的别名，同时写会报错；`denied_tools` 优先剔除重叠工具；`allowed_mcp_servers` 按服务器名限定可直查的只读 MCP 工具，填 `[]` 即关闭。
- **写文件写保护**：`write_file` 不再覆盖本会话没碰过的已有文件。循环检测按会话分开计数，压缩与溢出守卫按当前 agent 的模型计算窗口，畸形工具调用的重复重试有上限，长思考模型减少无效轮次并统一流式超时。
- **会话可跨项目浏览与恢复**：TUI 可跨工作目录浏览并恢复会话，支持预览与清理旧会话；`/agents` 列出一次性 task 子代理，header 带子代理标签。后台任务改为增量读取会话事件日志，历史读取加快并合并会话预览请求，会话启动提示在 SSE 消费中去重。
- **压缩前的评审原文可展开**：recall 支持展开压缩前的评审原文；团队成员会话也可以压缩，成员压缩后保留的委派标为历史消息；压缩会披露被替代方案舍弃的用户需求。
- **`/provider` 改为列表 → 详情两层**：统一回车 / Ctrl+E / Ctrl+D 操作，表单改为固定键义并去掉 `^o` / `^f` 与 Key 字段；无可用模型时详情页提供「添加并使用」，资格单一且可被显式切换撤销。
- **WebUI 改为 VSCode 式源控制**：Git 面板改为 VSCode 式源控制，修正丢弃与提交范围、只读渲染与空仓库加载；新增会话目标状态条与实时计时，可只读查看团队成员对话；附件菜单在小屏不再被裁出视口，实时聊天可粘贴更大的图片。
- **本地 API 鉴权加固与限流**：鉴权失败的本地 API 请求按次数限流，封锁期间已有效的 token 仍可用；token 校验改为常量时间比较；Windows 为凭据文件设置并校验用户专属 ACL；panic 遥测脱敏并限制 WebUI SSE 事件大小。新增 `X-Atomcode-Daemon-Authorization` 透传头，供会吃掉 `Authorization` 的中继转发凭据；取 token 的顺序为该头、`Authorization`、Cookie，直连路径行为不变。
- **工作台可浏览与下载会话文件**：新增 `GET /workbench/tree` 递归返回会话工作区的目录树，跳过 `.git`、`node_modules`、`__pycache__` 等目录，不跟随符号链接，深度上限 32、条目预算 5000，超出处在 `truncated` 上标记；新增 `GET /workbench/download` 下载会话工作区内的普通文件，文件名用 ASCII 兜底名加 RFC 5987 编码双写，大小上限 100MB。新建会话可指定 `isolated_workspace`，在当前项目目录下开一个独立子目录作为工作区。
- **长回合跑完可要一段回顾**：新增 `POST /chat/recap`，按会话与回合返回一段回顾文字（上限 240 字）。只认正常结束的回合，会话须是原生存储的主会话；超时有 30 秒上限，读日志上限 32MB。回合用的模型若已换掉或不再可用，直接不返回，不把记录发给别的模型。WebUI 在回合正常结束、且该回合耗时超过 2 分钟或你切走过时自动要这段回顾。
- **流式回复原地追加与增量渲染**：TUI 流式回复不再逐 delta 复制全文，改为原地追加并增量渲染，切换视图时保留缓冲的 delta；复用未变化的渲染行，复用前先校验修订后的文本；生成速度排除突发帧，修正虚高数值。
- **file-index 过滤提速**：过滤不再逐项小写转换、只保留前 30 名，改为有界选择与全序排序；非 ASCII 查询复用同一份小写缓冲，ASCII 查询跳过折叠，候选克隆与比较次数有界。
- **终端交互细节修复**：`@` 提及菜单按 Esc 关闭后不再重弹，被拒 token 按偏移与文本识别；浏览态保留拒绝记录，编辑与光标跟踪正确；迟到回执不关闭强度选择器；回合中按 Esc 不再丢弃后台任务完成通知；短屏不再拿命令行数换面板的脚，窄屏先丢计时再丢徽标状态；审批面板在 legend 与状态栏之间留一行分隔，无应答路由的审批不再显示。清单没做完的停下收成一行暗色「— 停下 钟点 · 账」，不再用黄色警告句，也不再提示「发一句继续」——该不该继续交给输入框按实时待办状态提议；待办面板折叠时点标题、任一项或「+N 更多」都能展开，展开后只有表头能收起。弱网下自动恢复达到上限时，提示可以先执行 `/compact` 压缩历史——请求体变小后更容易一次通过。
- **`/goal` 徽标显示运行时长**：运行中动态递增、暂停后冻结，只认自己的样本。状态栏会显示当前成员的 worktree 分支，额度恢复后立即复查底栏提醒。
- **进程输出有界**：采集的进程输出有上限，前台输出截断时保留编码，TUI 实时缓存同样有上限。
- **AI 行内补全（幽灵文本）**：编辑器扩展端与 daemon 端支持 AI 行内补全，过期的补全请求会被取消并保留原始插入文本。
- **VS Code 聊天焦点恢复**：Alt+Tab 切回后恢复聊天输入框焦点并拦截孤立 Alt，收紧焦点恢复条件。
- **会话与运行时一致性**：运行状态同步、历史读取阻塞减轻；重复工具检查减少、任务及时结束；后台审查保留单次执行限制，长会话请求与订阅追赶的整份复制峰值降低。会话开始时告诉模型自己有没有管理员权限——Windows 上两种状态都说明，并写明「拒绝访问」还可能来自占用、安装器或安全软件的锁，管理员也写不进，免得反复提权；Unix 只在 root 时加这一行。引用其他会话时若事件投影超出预算，提示改为可行动的出路：打开源会话复制相关片段，`/compact` 不会删除已提交的事件。
- **官网与文档站改版**：双语更新日志展示并统一品牌样式，页脚字标改为「电子轨道」——一颗电子绕字运行、走到哪照亮哪；新增 SkillHub 技能元素库，可用 `/plugin install` 或 `atomcode plugin install` 安装；官网与文档站视觉改版，补齐图标与横屏、触屏、刘海适配，可点元素在触屏下不小于 44px，移动端安装体验改善并校准文档。

### Issues

本节收录 [v5.2.9 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/1135577?iid=52)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#1819 Feature Request: Engineering Opportunity Reports for Recoverable Technical Limitations](https://atomgit.com/atomgit_atomcode/atomcode/issues/1819)
- [#1820 Code Review: `host.rs` (Host↔Runtime adapter)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1820)
- [#1823 Team 模式下调用次数消耗过快：成员默认无轮次限制 + Hard 角色高消耗组合](https://atomgit.com/atomgit_atomcode/atomcode/issues/1823)
- [#1824 历史记录 JSONL 无限增长导致用户磁盘爆炸：缺乏自动清理与容量控制机制](https://atomgit.com/atomgit_atomcode/atomcode/issues/1824)
- [#1825 Team 模式缺少 Member 间直接通信机制：星型拓扑导致协调效率低](https://atomgit.com/atomgit_atomcode/atomcode/issues/1825)
- [#1828 子代理取技能数据/执行命令必须经主模型中转 —— 建议支持工具调用直通子代理](https://atomgit.com/atomgit_atomcode/atomcode/issues/1828)
- [#1833 [Bug] WebUI「＋」附件菜单：小屏幕 100% 缩放下弹层顶部被裁出视口，顶部菜单项不可点击且滚动无法找回](https://atomgit.com/atomgit_atomcode/atomcode/issues/1833)
- [#1835 上下文压缩导致评审条目丢失，用户需手动恢复上下文](https://atomgit.com/atomgit_atomcode/atomcode/issues/1835)
- [#1836 file-index: 过滤时只保留前 30 名，并去掉逐项 lowercase](https://atomgit.com/atomgit_atomcode/atomcode/issues/1836)
- [#1837 auth: rate-limit failed local API authentication](https://atomgit.com/atomgit_atomcode/atomcode/issues/1837)
- [#1840 [Bug] 默认权限下审批弹窗样式需优化：缺少默认选中项，底部 footer 与状态栏粘连](https://atomgit.com/atomgit_atomcode/atomcode/issues/1840)
- [#1841 [Bug] TUI /goal 徽标缺运行时长：运行中动态递增、暂停后冻结（仅 /goal，/loop 不在范围）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1841)
- [#1842 webui重复展示加载claude.md](https://atomgit.com/atomgit_atomcode/atomcode/issues/1842)
- [#1843 [性能] TUI 流式回复逐 delta 复制全文，建议原地追加并增量渲染](https://atomgit.com/atomgit_atomcode/atomcode/issues/1843)

## v5.2.8 (2026-11-20)

### 概览

这一版把「从其他 AI 编程工具迁移过来」做成了真正可用的入口：新增 `atomcode import` 与 `/import`，扫描 Claude Code、Codex、OpenCode 留下的指令、技能、MCP 与 provider 配置，逐项说明哪些已经在生效、哪些可以带过来、哪些带不了，并可在确认后写入 provider 账号。同时补齐结构化 Git 状态、视觉预处理模型配置、托管网页搜索与多后端自动故障转移，让模型与用户都能拿到更可靠的现场信息。

稳定性方面重点治理了长思考与流式传输。连续思考不再按累计时长中断，思考内容会刷新流空闲计时，SSE 行缓冲加上限且只扫描新增内容。会话、压缩、后台任务、团队与子 agent 减少了竞态和空转。终端新增首次模型配置与登录恢复引导，`@` 会话引用可按当前工作目录筛选。

### 更新内容

- **导入其他 AI 编程工具的资产**：新增 `atomcode import`（`--json` 输出机器可读报告、`--apply` 逐项确认写入、`--yes` 跳过无明文凭据的确认）与 TUI `/import` 面板，扫描 Claude Code、Codex、OpenCode 的指令、技能、MCP 与 provider 账号。报告与运行时共用同一套技能目录解析规则，不会声称某个技能已生效而运行时并不读取；已在配置中的 provider 账号标记为「已导入」而不是重复导入，凭据只按类型比对、不读取明文。有意留空的部分会让退出码体现出来，脚本不会把「没导进去」读成「全部成功」。
- **结构化 Git 状态**：新增 `git_status` 工具，一次返回分支、HEAD、upstream、领先/落后提交数以及已暂存、未暂存、未跟踪、冲突路径，路径相对仓库根且不含子模块内部改动；只读、不发起 fetch，比较不可用时返回空值而不是猜测。同步提供可配置的 diff 换行策略，窄屏终端下超长 diff 行不再被直接截断。
- **视觉预处理与搜索**：可在 TUI 与 WebUI 配置视觉预处理模型（VL），多模态请求按配置走独立 provider 与独立流式路径；网页搜索新增托管后端与自动故障转移，按路由顺序在多个服务间切换，旧的 Exa 选择自动迁移为 auto。
- **Provider 与模型**：新增厂商协议选择。模型发现会保留服务商返回的错误，只有协议或端点不支持列出模型时才显示 models.dev 目录候选。扩充阿里、小米、Kimi、腾讯等预设，并区分订阅凭据与套餐地址。支持为单个模型配置输出 token 预算，CodingPlan 支持按模型指定 provider 账号并自动识别网关白名单。换模型时按新模型的上下文窗口预警，提示下一条消息可能超出窗口或即将触发自动压缩。窗口未知时保持静默。
- **代码智能与提示词**：内置 LSP 工具的 diagnostics 不再为空——Windows 上服务端返回的 URI（小写盘符与百分号编码的冒号）与打开文档时的 URI 不一致，导致整条推送被丢弃，现按文件系统路径身份归一化后匹配；系统提示词要求把重要结论落在检查过的证据上，区分观察与推断，如实报告未执行或失败的检查。
- **长思考与流式传输**：连续思考不再按累计时长中断——只要模型持续产出思考内容就继续等待，首响应与流空闲超时仍然生效、思考内容会刷新流空闲计时，思考超时的手动与自动恢复路径一并移除。配置了思考档位的模型，其辅助调用（会话标题、压缩摘要等）会继承模型默认档位，显式指定时以显式值为准，日志记录实际下发的档位与来源。为 Anthropic、Ollama、Responses 三个解码器加 SSE 行上限，超过 16 MiB 的行或未结束尾部以终态错误结束流；只扫描新增字节，不再逐行重扫缓冲区。工具 schema 中缺省类型的标量 enum 补上类型标注，修复火山 kimi-k3-1-pro 等严格校验平台返回 400 的问题。
- **会话、压缩与恢复**：压缩失败与「无需压缩」分开报告并保留诊断，长历史可在可恢复窗口内分段总结；恢复被拒绝的会话切换、恢复时未正常结束的回合，提示拒绝原因并保持 `Unavailable`/`Stale` 类型在嵌入边界上不丢失；回退在检查点保留失败时仍然生效；回退点存储增加保留上限，避免快照无限累积。
- **后台任务、团队与子 agent**：后台任务等待与宿主唤醒对齐，取消等待有界，保留待处理请求并限制 git 统计开销；团队成员不再轮询空转，能解析带限定名的模型路由；子 agent 支持只读的 Grok 与 OpenCode 委派，委派前先做前置检查并明确报告阻塞原因。
- **WebUI 与 TUI 体验**：会话浏览以只读方式展示被其他运行时持有的会话及其活动，可创建独立分叉。历史刷新串行执行，完成后可重试。工作区统一文件预览并链接到 Git 面板，限制只读统计开销。模型和思考强度共用一个控件，保留模型标签及按时间顺序的回合导航，回合高亮可越过已完成的回复尾部。移动端可通过触摸点击操作输入区控件，离线页面在深色模式下更易辨认。WebUI 会话中断后能正确结束响应流，工作台 Git 面板在目录未初始化 Git 时显示空状态。TUI 使用闪烁的竖线光标，空输入框的占位文字为光标留出一格。生成速度按流式输出统计，复制用户消息时排除展示用提示，长 diff 行按显示策略换行。
- **TUI 模型配置与登录恢复**：首次运行可从欢迎页登录 CodingPlan 或选择服务商，授权链接可点击打开或用 `c` 复制。退出登录或登录过期后，界面会提示使用 `/login` 或 `/provider`，恢复登录时会保留草稿。CodingPlan 模型可按界面语言显示别名和描述。TUI 和 WebUI 的斜杠菜单可按命令说明搜索，TUI 可用 `/theme` 直接打开主题设置，重启后应用更改。
- **按工作目录查找会话引用**：TUI 的 `@` 可查找本机其他工作目录的会话，也可切换到「会话 · 本工作区」缩小范围。支持按会话 ID 和预览文字搜索。未命名会话可用已保存的首条用户消息做预览，首轮尚未结束时也能显示。引用格式错误会指出具体原因。
- **工具审批**：TUI 工具审批需要显式确认，普通输入和中文输入法可继续用于起草消息。托管的非交互运行可启用 `--require-approval-hook`，要求配置覆盖所有工具的用户级审批 Hook。Hook 未明确放行、超时或执行失败时，工具调用会被阻止。
- **压缩与项目知识**：压缩摘要尽可能复用主会话已发送的请求前缀。模型在总结时请求调用工具会被视为总结未完成。压缩后的长工具输出预览保留首尾，方便查看末尾的错误和退出信息。项目知识索引可提供适用范围、关联理由和文件路径，模型按需查阅相关笔记和原始证据。
- **Windows WebUI 与版本回退**：Windows 上未指定端口且默认端口段不可用时，WebUI 会使用系统分配的端口。回退版本后，下次启动会尊重回退选择，抑制此前暂存的自动升级。
- **导入与批量操作**：导入报告会指出会话扫描失败，并标明 MCP 配置来源。大型评审分批执行，超时时报告已完成的范围。批量搜索替换写入失败时，尝试恢复已写入且仍可验证的文件，并报告恢复结果。
- **IDE 插件配套改进**：VS Code 聊天面板支持 Ctrl（macOS 为 Cmd）+ 鼠标滚轮实时缩放字号，`atomcode.fontSize` 改动后立即生效，无需重载窗口；正文与代码块的字号联动缩放。
- **代码评审与工具**：评审可追踪耗时并共享 Git 证据，候选验证范围收敛到改动文件，合并维度的标签比较按片段处理；`todowrite` 全量计划回显改为状态计数，后台评审预设任务标题以避免误报工具不可用；AtomGit 工具参数容错解析，写路径统一给出 `UN_KNOW` 自纠错提示；grep 的敏感路径检查不再逐文件做 JSON 往返，并保留单引号边界。
- **网络与凭据**：Termux 下系统解析器不可用时改用 Termux 的 DNS 配置，修复静态链接版在读不到 `/etc/resolv.conf` 时回落到环回地址、导致无法登录的问题；保留中继诊断信息以便远端任务恢复；TUI 内可管理已保存的 SSH 凭据，能诊断无人值守场景下的凭据问题并抑制多余提示；权限规则按字面保存 Bash 规则，不再展开通配符；遥测先清洗更长的路径再上报，provider 错误在发送前脱敏。

### Issues

本节收录 [v5.2.8 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/1101098?iid=51)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#1412 [Bug] 手机 App（/app）发指令后立刻切换会话，指令被截胡到另一会话执行（时序竞态，稳定复现）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1412)
- [#1600 [共创大赛][Bug] atomcode二进制文件硬编码127.0.0.1，导致在termux中无法正常登录](https://atomgit.com/atomgit_atomcode/atomcode/issues/1600)
- [#1791 [Bug][CLI][Team] --model 不切 provider 账号导致请求打到默认后端；团队 lead 反复轮询 status 空转](https://atomgit.com/atomgit_atomcode/atomcode/issues/1791)
- [#1792 [Bug][LSP] 内置 lsp 工具 diagnostics 恒为空：publishDiagnostics 的 URI（小写盘符 + %3A 编码）与 didOpen URI 不匹配，整条推送被丢弃](https://atomgit.com/atomgit_atomcode/atomcode/issues/1792)
- [#1793 [Feature] WebUI 缺少 vision_preprocessor_provider（VL 视觉预处理模型）的展示与修改入口](https://atomgit.com/atomgit_atomcode/atomcode/issues/1793)
- [#1795 webui页面滚轮操作老是往上跳，挑到前几轮会话的地方去了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1795)
- [#1796 Review — `atomcode schedule` subcommand](https://atomgit.com/atomgit_atomcode/atomcode/issues/1796)
- [#1797 Code Review: `Background` session manager](https://atomgit.com/atomgit_atomcode/atomcode/issues/1797)
- [#1799 更新版本以后，安卓手机app连接到CLI以后点击始终任务，在cli上不生效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1799)
- [#1800 [共创大赛][Bug] atomcode提示一直无法连接到服务器](https://atomgit.com/atomgit_atomcode/atomcode/issues/1800)
- [#1801 增加Epistemic Discipline约束](https://atomgit.com/atomgit_atomcode/atomcode/issues/1801)
- [#1804 [Feature] 为 diff 显示增加自动换行（wrap）选项](https://atomgit.com/atomgit_atomcode/atomcode/issues/1804)
- [#1806 /compact 上下文一直压缩不了呢](https://atomgit.com/atomgit_atomcode/atomcode/issues/1806)
- [#1807 [Feature] 一键迁移其他 AI Coding Agent 的资产（指令/技能/配置/会话）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1807)
- [#1808 [Bug]: reasoning_without_output 预算不随 reasoning 增量重置，且重试成倍叠加（单轮挂起约 15 分钟、usage 全部丢失）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1808)
- [#1809 [Bug]: 同一模型已配置 reasoning_effort = "high"，实际请求交替下发 omitted](https://atomgit.com/atomgit_atomcode/atomcode/issues/1809)
- [#1811 feat(vscode): 聊天面板支持 Ctrl+鼠标滚轮缩放字号（atomcode.fontSize 实时生效）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1811)
- [#1812 [Bug] debug 工具 schema 的 action 字段 enum 缺少 type，导致火山 kimi-k3-1-pro 全部请求返回 400 InvalidParameter](https://atomgit.com/atomgit_atomcode/atomcode/issues/1812)
- [#1813 Feature: Add structured git_status tool with unpushed commit detection for AI model](https://atomgit.com/atomgit_atomcode/atomcode/issues/1813)

## v5.2.7 (2026-11-12)

### 概览

这一版重点改善长任务的稳定性与日常操作效率：MCP 新增会话级整体暂停与恢复，长会话历史按需加载，上下文压缩与中断恢复更加可靠。同步增强技能调用、调试与项目能力配置，并完善 WebUI 工作区、终端输入和工具错误提示。

### 更新内容

- **MCP 一键暂停与恢复**：在 `/mcp` 列表顶部通过 Ctrl+S 暂停全部 MCP，再次操作即可恢复；TUI 与 WebUI 均提供入口，仅对当前会话生效，不改写各服务器的启用配置。修复环境变量展开破坏中文等非 ASCII 路径的问题，并改善 MCP 工具搜索的相关性。
- **长会话加载与上下文压缩**：TUI 与 WebUI 按需分页加载显示历史，减少长会话打开与浏览的负担；限制压缩摘要输入和旧工具记录的预算，减少不必要的复制与重复计算，并明确区分摘要失败和无需压缩。
- **中断恢复与任务进度**：改善异常中断后已接受提示的恢复，修复待办记录在撤销、回退、分叉和取消后的同步；额度重置后先确认可用状态，再恢复暂停的循环任务，并为自动恢复增加有界重试与抖动。
- **浏览器操作自动可用**：通过 `/browser` 一次配置独立浏览器后端后，直接描述打开网页、填写表单、点击或截图等任务即可自动加载浏览器指引并使用已连接的工具。保留原有审批与会话重载边界，无需每次输入技能或斜杠命令。
- **技能命名与调用**：支持中文技能名和独立展示标题，一次输入可引用多个 `$技能`；增加使用历史与保守的拼写纠正建议，方便查找和调用已有技能。
- **调试与项目能力配置**：新增 DAP 调试能力与本地调试适配器发现；项目配置引导可检查现有能力，并在确认后安装可选工具。新增可选的只读架构证据能力，可通过共享设置启用。
- **任务检查与自动审查**：支持为任务交接配置可审计检查，并提供可配置的自动审查指导；改善后台审查的权限继承、执行边界和失败反馈，团队成员的写入受阻也会明确报告。
- **WebUI 工作区与会话导航**：支持工作区固定、清空和移除，侧栏可拖动调整宽度；展示当前 Git 分支与会话身份，改善跨端图片保留、文件刷新、窄屏布局及新提交回合的滚动定位。
- **终端输入与升级反馈**：升级下载展示进度、速度和预计剩余时间；Ctrl+C 优先清空非空输入，改善 Windows 与鸿蒙终端滚动、Unicode 输入和脚本编码提示，并明确展示主 agent 等待成员工作的状态。
- **工具结果与错误提示**：修复文本替换中未定义捕获组可能导致内容被清空的问题；无效待办编号、无效结构搜索模式和同名符号歧义返回明确反馈。补丁导入错误补充失败阶段与路径提示，工具产物保存失败时可回退临时目录。
- **模型传输与运行效率**：改善流式工具参数、缺失调用编号及 SSE 缓冲处理，减少上下文估算和工具执行中的重复工作；压缩内嵌 WebUI 资源，并在非交互 JSONL 启动事件中提供原生会话标识。

### Issues

本节收录 [v5.2.7 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/1067621?iid=50)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#873 [共创大赛] write_file覆盖时read_to_string全量读取导致大文件OOM](https://atomgit.com/atomgit_atomcode/atomcode/issues/873)
- [#1000 [共创大赛]webui界面左侧鼠标移入标题显示的是工作目录而不是标题完整内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/1000)
- [#1486 Context window not adapted for auto model when using openrouter or openai-compatible provider](https://atomgit.com/atomgit_atomcode/atomcode/issues/1486)
- [#1662 [Feature] 希望在Agent内核里添加DAP技术](https://atomgit.com/atomgit_atomcode/atomcode/issues/1662)
- [#1735 [共创大赛][Bug] Agent 文本输出声称任务全已完成，但底层 Todo 列表仍显示 18 个待办项（状态不同步）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1735)
- [#1737 [Feature] 按项目语言推荐 MCP / 工具：检测到 Rust 项目时主动提示装 rust-mcp、ast-grep 等](https://atomgit.com/atomgit_atomcode/atomcode/issues/1737)
- [#1738 [Performance] 消除热路径冗余分配：Vec 中转 join / Arc 上多余 to_vec / 每帧 HashMap 查找分配 String / sgr 的 format! 链](https://atomgit.com/atomgit_atomcode/atomcode/issues/1738)
- [#1739 [Bug][LSP] 真实仓颉服务端下 document_symbols 取不到大纲：.cj 的 languageId 兜底成 "cj"（须为 "Cangjie"），且工具层仍判 IDE-only](https://atomgit.com/atomgit_atomcode/atomcode/issues/1739)
- [#1741 [Feature] 让会话内 code_review（任务完成前的自动评审）可单独关闭](https://atomgit.com/atomgit_atomcode/atomcode/issues/1741)
- [#1742 [Bug]输入/app不能生成二维码](https://atomgit.com/atomgit_atomcode/atomcode/issues/1742)
- [#1743 [Bug] team/子 agent 工作时 main agent 等待期间误显示 ✻ Done，让用户以为任务已完成](https://atomgit.com/atomgit_atomcode/atomcode/issues/1743)
- [#1744 [Feature] 输入框被 history 填充后缺少安全清空机制，用户不敢按 Ctrl+C](https://atomgit.com/atomgit_atomcode/atomcode/issues/1744)
- [#1745 鸿蒙 PC 登录自动打开浏览器仍报 Exec format error：5.2.6 发布二进制早于 #1161 的 sh 兜底修复](https://atomgit.com/atomgit_atomcode/atomcode/issues/1745)
- [#1746 [Bug] team 成员 agent 之间不互通，"not my file → skip" 无任何处理机制，导致协作遗漏](https://atomgit.com/atomgit_atomcode/atomcode/issues/1746)
- [#1747 [Feature] coding plan 刷新后，因碰上限停止的任务应自动恢复](https://atomgit.com/atomgit_atomcode/atomcode/issues/1747)
- [#1748 [Feature] 需要机制告诉模型：任务前已是脏工作区时，不要简单 git checkout/reset，容易炸仓库](https://atomgit.com/atomgit_atomcode/atomcode/issues/1748)
- [#1749 [Feature] 状态栏与工作台显示当前 git 分支，避免在错误分支上跑一整轮](https://atomgit.com/atomgit_atomcode/atomcode/issues/1749)
- [#1750 [Feature] skill 多加载可发现性：/skills 用法提示、$a $b 一致化、已加载状态可见](https://atomgit.com/atomgit_atomcode/atomcode/issues/1750)
- [#1751 [Docs] 大+小模型混合使用：能力已存在但配置文档缺失（capable_model 示例、跨账号陷阱、路由前提）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1751)
- [#1752 [Feature] /upgrade 下载进度展示太粗糙，应换成进度条，可加网络吞吐曲线](https://atomgit.com/atomgit_atomcode/atomcode/issues/1752)
- [#1753 优化重试策略：基于历史成功率动态调整重试间隔](https://atomgit.com/atomgit_atomcode/atomcode/issues/1753)
- [#1757 Refactor webui api.ts: deduplicate SSE parsing and unify error handling](https://atomgit.com/atomgit_atomcode/atomcode/issues/1757)
- [#1759 [Feature] UltraCode 模式：面向质量保障的专业运行模式](https://atomgit.com/atomgit_atomcode/atomcode/issues/1759)
- [#1761 文档改进：系统 prompt 保留策略应在文档中明确说明，而非需要阅读代码](https://atomgit.com/atomgit_atomcode/atomcode/issues/1761)
- [#1763 文档改进：用户会话初始提示词的保留策略应在文档中明确说明](https://atomgit.com/atomgit_atomcode/atomcode/issues/1763)
- [#1765 [Windows] 中文路径 codepage 串码：归档时把 UTF-8 中文工作区路径按 GBK 写坏，落盘成乱码幽灵目录树](https://atomgit.com/atomgit_atomcode/atomcode/issues/1765)
- [#1766 官网docs中似乎有错误信息](https://atomgit.com/atomgit_atomcode/atomcode/issues/1766)
- [#1768 Feature Request: Architectural Topology Intelligence (ATI)  Motivation](https://atomgit.com/atomgit_atomcode/atomcode/issues/1768)
- [#1770 [共创大赛]-[Feature] 希望能增加工作目录删除按钮](https://atomgit.com/atomgit_atomcode/atomcode/issues/1770)
- [#1771 [共创大赛]-[Feature] 希望能增加对 skill name 的中文支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/1771)
- [#1773 建议为 MCP 加个开关功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/1773)
- [#1774 provider: SSE 解码器行缓冲无上限，逐行 drain 为 O(n²)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1774)
- [#1776 Windows 控制台代码页 936 时，TUI 输入框粘贴 emoji（✅❌❓⚠️⏭）被静默丢弃](https://atomgit.com/atomgit_atomcode/atomcode/issues/1776)

## v5.2.6 (2026-11-05)

### 概览

这一版围绕长任务的连续性与多端使用体验展开：异常退出后可恢复已保存的部分输出与执行记录，原始任务要求可跨上下文压缩保留，并新增推理复读检测与有界恢复。WebUI 新增文件、终端和 Git 项目工作台，TUI 与 WebUI 支持模型资料查看、对比及人设来源检查，同时改善技能调用、手机会话切换和 Windows 终端可靠性。

### 更新内容

- **异常退出恢复与团队会话**：流式回复定期保存恢复记录，重新打开会话时保留已保存的部分输出，并明确提示上一轮异常中断；未收到结果的工具标记为执行结果未知，不会自动重跑。改善团队成员会话的租约、停止和日志保存，减少回合结束时成员记录丢失的问题。包含新恢复记录的会话需使用本版或更新版本打开。
- **原始需求与任务进度保留**：支持保留用户选定的原始任务要求，避免上下文压缩后遗漏约束；待办计划可关联原始用户指导。TUI 与 WebUI 在 token 用量旁展示已记录的上下文摘要次数，方便判断长任务的上下文变化。
- **WebUI 项目工作台**：新增项目起始页，以及按会话关联的文件浏览、终端和 Git 工作入口；支持工作区全屏，扩大文件阅读区域，并改善窄屏布局、错误提示与操作反馈。
- **推理复读检测与恢复**：识别推理流中明确的重复循环，在可安全重试时中止当前生成并进行一次自动恢复；无法安全重试或预算耗尽时明确停止，避免无限消耗 token，并防止已丢弃的推理重新出现在半截回复中。
- **显式登记一次性后续任务**：可预先指定本轮成功结束后要执行的下一项任务，支持在当前会话继续，或交给独立新会话执行；可查看和清除登记。独立任务沿用无人值守审批，不继承原会话的临时授权；自动化审批策略也可通过共享设置配置。
- **模型资料与本地模型接入**：TUI 与 WebUI 新增离线模型资料卡和模型对比，便于了解模型能力与差异；配置引导可探测 Ollama，并在本地服务未启动时提供指引。精简模型卡片展示并保持列表滚动位置稳定。
- **自定义人设与来源检查**：支持配置和覆盖助手人设及系统提示；通过 `/context persona` 或 WebUI 查看当前实际生效的人设片段及来源，便于核对模型切换、会话恢复和配置重载后的行为。
- **技能调用更完整**：改善调试等任务中匹配技能的加载时机，保留直接调用技能时附带的图片；允许只读访问已加载技能的配套资源，调整技能目录预算，并避免扫描依赖目录或陷入目录循环。
- **补丁文件导入与应用**：TUI 与 WebUI 支持导入原始文本补丁，并通过不可变补丁产物进行检查和应用，方便处理已有 diff 文件，减少大段补丁反复粘贴。
- **终端滚动与输入体验**：保留用户主动上滚的阅读位置，改善长会话流式输出中拖选、右键菜单和鼠标移动造成的卡顿；默认隐藏对话滚动条。补充输入法合成期间的快捷键保护，支持编辑问题中的建议答案，并修正光标、SSH 滚轮与输入历史联动、窗口标题及 `/cd` 无效最近目录等问题。
- **手机配对与会话导航**：配对向导内容可滚动，底部操作提示保持可见，缓解终端放大后二维码被截断的问题；手机与 WebUI 复用统一的项目和会话切换路径，改善占用提示及切换反馈，浏览历史不再改绑当前执行中的会话。补充 HarmonyOS PC 链接打开兼容处理。
- **文件检索与语言服务**：修正文件索引继承仓库外忽略规则，以及相对路径、符号链接下忽略边界不一致的问题；取消失效的后台扫描，复用 WebUI 文件搜索索引，减少重复遍历。LSP 初始化与设置文件路径支持模板变量，并增加本地大纲、空结果的有界重试和搜索范围提示。
- **Windows 代理与后台执行**：系统代理读取失败时提供更明确的诊断和有限重试；改进回环代理探测，仅在明确拒绝连接时回退直连，超时仍保留代理路径。后台命令轮询可及时收集输出与退出状态，默认提供完成通知，并修正多项 Windows 路径与测试兼容问题。
- **权限与工具产物保护**：完善组合 Bash 命令的授权匹配和精确项目规则保存；工具输出目录自动生成自身的 Git 忽略哨兵，降低完整工具输出被意外纳入版本控制的风险。MCP 服务身份和提示标签校验更严格，AtomGit API 调用指引优先要求查阅文档。
- **IDE 插件配套改进**：VS Code 改善本地命令历史刷新与模型推理档位展示；JetBrains 改善当前工程会话列表、模型与斜杠命令选择、默认执行模式和错误提示，减少重复重绘，并修正 macOS 边车文件导致的打包与运行问题。

### Issues

本节收录 [v5.2.6 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/1064754?iid=49)下的全部 issue，不区分状态与标签。此列表用于关联跟踪，不表示所有条目均已实现或完成发布验收。

- [#1228 Feature: plan/build 模式支持绑定不同模型和思考强度](https://atomgit.com/atomgit_atomcode/atomcode/issues/1228)
- [#1367 [共创大赛][Bug] 让agent不要忽略被.git遗忘的内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/1367)
- [#1654 [Bug][VSCode] .ui 状态重复挂载历史 /login 与 /reload，权威 .events 中无对应 user_message](https://atomgit.com/atomgit_atomcode/atomcode/issues/1654)
- [#1698 鸿蒙 PC：/login 的登录链接只能看不能打开（希望回车/点击直接用本机浏览器打开）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1698)
- [#1700 [Feature][讨论] 是否借鉴 open-claude-ui 逆向出的 Claude Code 交互物理学与工程算法以大幅提升用户体验](https://atomgit.com/atomgit_atomcode/atomcode/issues/1700)
- [#1701 [Feature] atomcode webui希望增加类似dsh-better-sidebar的功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/1701)
- [#1702 [bug] aarch64(树莓派/Debian 12) TUI 模式下发起工具调用即冻屏，-p 非交互模式正常](https://atomgit.com/atomgit_atomcode/atomcode/issues/1702)
- [#1703 [Feature][LSP] local 后端补 `document_symbols` 能力 + 空结果自动重试（retry/interval）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1703)
- [#1704 [Feature][Config] 多项目下 LSP `multiModuleOption.name` 必须手改全局配置；建议（白名单式）支持项目级 config 合并覆盖全局](https://atomgit.com/atomgit_atomcode/atomcode/issues/1704)
- [#1705 [Feature][Schedule] 定时任务创建/修改/删除的强制审批不受 permissions.default_mode=auto 控制，建议提供配置化开关](https://atomgit.com/atomgit_atomcode/atomcode/issues/1705)
- [#1706 [Bug] atomcode连接手机时二维码显示不全，不能正常扫码连接](https://atomgit.com/atomgit_atomcode/atomcode/issues/1706)
- [#1707 [Bug] 手机上查看不同项目，切换失败](https://atomgit.com/atomgit_atomcode/atomcode/issues/1707)
- [#1708 [共创大赛]-[Feature] `.atomcode/artifacts/`工具输出目录缺少目录级 git 哨兵保护](https://atomgit.com/atomgit_atomcode/atomcode/issues/1708)
- [#1709 [Bug] session-store: member session log persist fails intermittently — "already in use by another runtime" (lease race at team member stop / turn end)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1709)
- [#1710 [Bug][Windows/TUI] 长会话流式输出中拖选后右键,整屏持续卡顿(右键菜单触发 1003 每格上报 + 选区切换全量布局预算)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1710)
- [#1711 [Bug]直接调用skill时，不能传输图片](https://atomgit.com/atomgit_atomcode/atomcode/issues/1711)
- [#1712 [Bug]atomcode在复杂问题调试时，不能主动调用相关skill进行处理](https://atomgit.com/atomgit_atomcode/atomcode/issues/1712)
- [#1713 [Feature] 缺少推理复读检测：thinking 内容自循环时无中断与重新生成机制](https://atomgit.com/atomgit_atomcode/atomcode/issues/1713)
- [#1714 [Feature] Task Specification Pinning：上下文压缩不得把用户给定的权威任务规范降级为摘要](https://atomgit.com/atomgit_atomcode/atomcode/issues/1714)
- [#1715 [Feature] Lossless Large Patch Application：让工具直接应用用户提供的大 patch，而不是让模型分段复述](https://atomgit.com/atomgit_atomcode/atomcode/issues/1715)
- [#1716 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1716)
- [#1717 [Feature] Bash 命令审批检测应更智能：本地测试/只读循环应自动放行而非每次询问](https://atomgit.com/atomgit_atomcode/atomcode/issues/1717)
- [#1718 [Feature] question 选项应支持就地编辑：快捷键把选项文字调入输入框再改，而非只能从零在 type your own 行手敲](https://atomgit.com/atomgit_atomcode/atomcode/issues/1718)
- [#1719 【建议】技能数量超过阈值后的提示预算治理：目录截断、低优先级技能不可见、无命名空间隔离](https://atomgit.com/atomgit_atomcode/atomcode/issues/1719)
- [#1720 【问题】插件目录内技能自带资源无法被 read_file 读取（outside the world's root）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1720)
- [#1722 建议增加「上下文压缩次数」提示功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/1722)
- [#1723 todo list 应在用户给出长篇代码指导时一并保存原始 patch/diff](https://atomgit.com/atomgit_atomcode/atomcode/issues/1723)
- [#1724 [webui] 回合运行中在侧栏切换会话被拒绝，且提示是「请先停止当前回合，再执行该命令」的命令口径](https://atomgit.com/atomgit_atomcode/atomcode/issues/1724)
- [#1725 [webui] @ 引用默认「全部」把会话混进文件候选，自动名 session-&lt;id&gt; 与目录同形难分辨](https://atomgit.com/atomgit_atomcode/atomcode/issues/1725)
- [#1726 [codingplan] 主模型被写成 supports_vision=false 时缺少视觉兜底：应自动借 qwen3.8-27b 转述图片](https://atomgit.com/atomgit_atomcode/atomcode/issues/1726)
- [#1727 [webui] 展开「工作区」后主列布局错位：会话内容不再位于输入框上方](https://atomgit.com/atomgit_atomcode/atomcode/issues/1727)
- [#1728 feat: 增加「模型卡」展示模型 benchmark 分数，辅助用户选择合适模型](https://atomgit.com/atomgit_atomcode/atomcode/issues/1728)
- [#1729 feat: Ollama 接入缺少「快速配置通道」——添加 provider 时自动检测本机 daemon 并引导启动](https://atomgit.com/atomgit_atomcode/atomcode/issues/1729)
- [#1730 [Feature] 主 coding agent 支持多种 system prompt 切换/覆盖（--persona / --system-prompt / 消费 config 字段）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1730)
- [#1731 [Bug] Windows 下 WebUI 工作区「文件」页报 TypeError: Failed to fetch，无法浏览目录](https://atomgit.com/atomgit_atomcode/atomcode/issues/1731)
- [#1732 [Feature] 支持「任务完成后自动执行预设 prompt」：任务链 / follow-up prompt / post-task hook](https://atomgit.com/atomgit_atomcode/atomcode/issues/1732)

## v5.2.5 (2026-10-28)

### 概览

这一版重点改善长任务的上下文管理与执行可靠性：修复长回合自动压缩及摘要失败后的有损降级，增强后台任务完成通知和会话恢复。新增 TUI 与 WebUI 共享的自动化任务管理、可配置的默认执行模式，并完善模型接入、历史阅读、远程访问及终端交互。

### 更新内容

- **长任务自动压缩更可靠**：修复单个回合持续执行时，旧内容未进入自动摘要的问题；压缩后用量回落、再次升高时，同一回合可以再次触发压缩。减少重复工具输出与工具 schema 的上下文占用，AtomGit 工具支持按需发现。
- **摘要失败保护已确认的对话**：配置了摘要模型时，摘要报错、为空、截断、断流、超长或超时，不再直接裁掉旧对话；应急恢复也保留用户输入和助手结论。安全精简后仍超限时明确报错停止，服务恢复后可从原会话继续；显式无模型模式保持原有行为。
- **统一自动化任务管理**：TUI 与 WebUI 使用共享的任务服务，支持管理自动化任务、执行计划及运行历史，并统一任务操作与结果查看入口。
- **默认执行模式可配置**：新增 `[permissions].default_mode`，支持 `build`、`plan`、`accept-edits` 和 `auto`，也可从 `/config` 调整；新会话按配置起步，会话内仍可随时切换，显式跳过审批的启动参数优先。
- **后台任务等待与完成通知**：改善构建、下载等后台工作的等待和完成通知，减少重复轮询；修正后台检查、命令退出状态及原生尾部预览的处理，避免误判任务完成或失败。
- **模型配置与接入体验**：简化 Provider 连接设置，支持模型能力发现、批量添加和逐个编辑模型；明确批量模型确认与当前模型选择的区别。WebUI 按运行时的实际模型显示身份，登录过期时保留重新登录指引，本地 VPN 代理关闭后可自动恢复连接。
- **历史会话与后台切换**：从原生事件日志读取完整历史，WebUI 可在对话内加载归档回合，保持助手消息与工具结果的原始顺序，并新增历史导航。交互式恢复限定在当前项目，隐藏不可用工作区；切换后台会话后正确展示最新内容。
- **手机与远程访问**：WebUI 支持从浏览器启用手机中继访问，改善配对链接、远程分享、手机恢复及二维码展示；分享操作更明确，并保留兼容链接。
- **终端输入与状态展示**：支持用 Tab 接受可见的历史补全；改善 SSH、PuTTY 和浏览器终端的粘贴、鼠标与字符兼容。待办已全部显示时不再提示展开，精简常规扫描和工具输出清理提示，调整重启提醒与上下文加载提示的位置，并减少面板切换时的临时分配。
- **自定义指令参数校验**：支持声明指令参数，并在不同用户技能调用入口统一校验，避免遗漏必填参数或传入不符合声明的参数。
- **语言服务与诊断**：支持配置 LSP 初始化参数并提供只读诊断；补充工具 schema 大小、后台任务时序及流式响应停滞阶段的诊断信息，方便定位上下文和等待问题。
- **流式响应与执行边界**：完善不完整流式结束、工具调用片段及输出上限的处理，保留可用的用量和错误信息；修复禁用工具后仍可能发布工具目录的问题，并改善需求复核、团队角色优先级和待办收尾行为。

### Issues

本节收录 [v5.2.5 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/1056767?iid=48)下的全部 issue，不区分状态。

- [#669 [共创大赛]-[Feature] 请求体超出 20MB 限制时，应提供更主动的防护机制而非静默失败](https://atomgit.com/atomgit_atomcode/atomcode/issues/669)
- [#781 [共创大赛] 指令文件读取无大小检查导致OOM](https://atomgit.com/atomgit_atomcode/atomcode/issues/781)
- [#782 [共创大赛] memory文件超限时读取整个文件导致OOM](https://atomgit.com/atomgit_atomcode/atomcode/issues/782)
- [#1682 [共创大赛][Bug] V5.2.3 SSH 终端复制粘贴无法兼容 PuTTY，体验较 V5.2.2 退化](https://atomgit.com/atomgit_atomcode/atomcode/issues/1682)
- [#1684 内置工具每请求全量加载：41 个工具 ≈15K token 死重，导致上下文迅速膨胀、频繁压缩](https://atomgit.com/atomgit_atomcode/atomcode/issues/1684)
- [#1685 默认执行模式无法配置：每个新会话都从 Build 起步，缺 Claude Code permissions.defaultMode 等价物](https://atomgit.com/atomgit_atomcode/atomcode/issues/1685)
- [#1687 perf(tui): borrow layout known module ids as &str instead of allocating Vec<String>](https://atomgit.com/atomgit_atomcode/atomcode/issues/1687)
- [#1688 [Feature][WebUI] WebUI 增加右侧"对话节点导航轨"(Turn navigation rail),支持按回合快速定位](https://atomgit.com/atomgit_atomcode/atomcode/issues/1688)
- [#1689 weui的二维码也太大了吧，严重影响进一步操作，希望优化下](https://atomgit.com/atomgit_atomcode/atomcode/issues/1689)
- [#1690 建议开源或发布 atomcode relay 服务端，支持自建中继](https://atomgit.com/atomgit_atomcode/atomcode/issues/1690)
- [#1693 [Feature][LSP] 可配置/内置 LSP 初始化消息（initializationOptions）+ 逐项功能开关 + 自调试通道](https://atomgit.com/atomgit_atomcode/atomcode/issues/1693)
- [#1695 [Bug] 共享会话期间 TUI 侧 /resume 被拒，webui/App 侧却能切换并同步回 TUI（两端规则不一致）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1695)
- [#1696 [共创大赛][Bug] 自定义指令的参数配置和校验功能在 tuix→tui 架构迁移后丢失](https://atomgit.com/atomgit_atomcode/atomcode/issues/1696)
- [#1697 [Bug][Linux/SSH][TUI] 输入框里按 ↑/↓ 不调输入历史，反而滚动上方对话（指针交回 + mouse_reported 时单发箭头被当成滚轮）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1697)

## v5.2.4 (2026-10-21)

### 概览

这一版重点增强长任务的持续执行与恢复能力，支持运行中切换会话并在后台继续工作；大型 MCP 工具按需加载，减少上下文占用。新增只读 IDE 语言服务通道、手机访问 WebUI 和自定义 Provider 请求头，并改善终端输入、长内容阅读、配置同步及插件权限边界。

### 更新内容

- **长任务恢复与目标验证**：改进 `/goal` 的中断恢复与暂停检查点，保留已完成工作、验证证据和待回答问题；区分执行、恢复、验证与完成状态，累计展示跨回合耗时和 token 用量，避免把验证中的回复误报为任务完成。
- **运行中切换会话**：在终端切换历史会话时，可将正在执行的会话留在后台继续工作，不必等待长任务结束；修复切换过程中的实时状态与排队输入一致性。
- **MCP 工具按需加载**：大型 MCP 工具 schema 支持通过 `mcp_search` 搜索后按需加载，减少每轮全量发送的上下文开销；支持从详情面板重连单个 MCP 服务，重连可取消且不阻塞运行时响应，并修复 MCP 回复的请求关联。
- **IDE 语言服务桥接**：新增只读 IDE 语言服务通道，可利用编辑器已有的类型、定义、引用和诊断能力；支持发现 IDE 窗口并查看桥接连接状态，未连接 IDE 时仍可使用原有文件与代码检索工具。
- **手机访问 WebUI**：支持通过中继从手机访问 WebUI，局域网访问可在终端展示二维码；同步修正远程访问指引。
- **Provider 接入扩展**：账号支持自定义 HTTP 请求头；新增可选的 DeepSeek Messages 协议。WebUI 保存模型设置后同步更新 live 会话，思考强度接受模型声明支持的档位，包括 `xhigh`。
- **流式响应更可靠**：移除持续有进展响应的默认总时长限制，避免长推理在 600 秒处被截断；统一首内容超时处理，改进断流后的有界续接与错误诊断，恢复耗尽时明确保留失败状态。
- **执行轮数遵循配置**：主任务与委派任务正确处理无限轮数设置；显式设置预算时，在耗尽后汇总已有进度，避免复杂任务因隐含轮数上限提前停止。
- **终端输入与阅读**：支持自定义换行快捷键，恢复反斜杠加 Enter 换行并增加菜单入口；改善 Shift+Backspace、重复按键和 Emacs 编辑行为，避免 Ctrl+D 误伤草稿。新增终端阅读器与视口翻页，手动导航时停止边缘自动滚动。
- **代码与任务展示**：长代码行换行显示，不再截断命令；代码块使用背景分组，复制时不再带装饰竖线，语言标签更醒目。Todo 默认折叠并支持展开滚动，团队面板展开、收起及空状态均有明确反馈；恢复生成速度显示并改进缓存复用统计。
- **会话与上下文一致性**：配置重载保留会话的真实存储绑定，避免目录变化后的租约不匹配；压缩保留的历史消息与摘要标明来源，避免被误读为新指令；统一跨平台文件与历史引用，增加本地跨会话消息能力。
- **WebUI 交互修复**：重新打开技能菜单时刷新列表；修复切换目录弹窗中创建按钮被最近项目遮挡的问题；在终端回答的共享问题同步从网页解除等待。
- **技能预授权与静态权限**：支持用户和项目级 JSON 工具 allow/deny 策略，以及技能 `allowed-tools` 的当前回合预授权；未列出的工具仍按常规审批处理，显式 deny 与敏感操作安全边界继续生效。
- **插件与平台兼容**：插件 hook 校验脚本入口，信任与插件包内容绑定，支持经校验的脚本包装器；改善 Windows 剪贴板串行访问、MobaXterm 显示和不支持的管道输入提示；修复非 root 用户残留 sudo 环境导致的主目录误判，安装回退版本从发布清单解析。
- **命令边界与启动体验**：统一使用当前终端界面，移除旧 `--classic` 参数及 `ui.screen` 选择项；明确 `/worktree done` 只返回主检出、不自动合并。减少重复 Git 探测，自动升级准备不再阻塞终端启动，AtomGit 仓库查询与 Git 凭据失败提示更明确。

### Issues

本节收录 [v5.2.4 里程碑](https://atomgit.com/atomgit_atomcode/atomcode/milestones/890796?iid=47)中已关闭或标记 `fixed` 的 issue；`fixed` 不代表已关闭或已完成发布验收。

- [#1264 install scripts fallback DEFAULT_VERSION still pinned to v5.0.2 (current release is v5.0.3)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1264)
- [#1274 [security] hook/skill `sh -c` execution lacks source whitelist — command injection surface](https://atomgit.com/atomgit_atomcode/atomcode/issues/1274)
- [#1332 [permissions] 支持静态工具 allow/deny 配置（settings.local.json），让插件 hook 命令能预批准](https://atomgit.com/atomgit_atomcode/atomcode/issues/1332)
- [#1333 [skill] frontmatter 支持 allowed-tools 字段，让 skill 能声明自己的工具白名单](https://atomgit.com/atomgit_atomcode/atomcode/issues/1333)
- [#1365 [feature] 终端对话输入框支持 Ctrl+Z 撤销粘贴/输入（可选 Ctrl+Y 重做）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1365)
- [#1397 [共创大赛]-[Feature] 建议增加针对单个mcp server 的重连操作](https://atomgit.com/atomgit_atomcode/atomcode/issues/1397)
- [#1632 [共创大赛][Bug] atomcode 无法正常授权](https://atomgit.com/atomgit_atomcode/atomcode/issues/1632)
- [#1651 ghostty 终端下回复代码或命令等片段会带竖线导致，导致复制会复制上该竖线，之前版本没有该问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1651)
- [#1652 [Bug] 模型流式响应在恰好 10 分钟（600s）处被切断（dropped_before_terminal），长任务频繁"异常中断"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1652)
- [#1653 【BUG】WebUI 设置页修改服务商 ID 后，聊天区模型标签仍显示旧 ID（live 会话未随配置重建）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1653)
- [#1656 [Feature] 支持自定义 TUI 快捷键配置（换行键可重映射，如 Alt+J）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1656)
- [#1657 复杂任务自动停止](https://atomgit.com/atomgit_atomcode/atomcode/issues/1657)
- [#1659 TUI 长输出缺少翻页/滚动手段，长内容阅读困难](https://atomgit.com/atomgit_atomcode/atomcode/issues/1659)
- [#1660 [Bug] WebUI 切换工作目录弹窗：最近项目区块遮挡「创建」按钮且无法滚动，需手动删除最近项目条目才能操作](https://atomgit.com/atomgit_atomcode/atomcode/issues/1660)
- [#1661 [Bug] 配置重载失败 "session lease belongs to ..., expected ..."：runtime 重配置仅按 session ID 复用旧租约，项目 bucket 变化后必报 LeaseMismatch](https://atomgit.com/atomgit_atomcode/atomcode/issues/1661)
- [#1663 /worktree done 未按文档把 worktree 改动 squash 回主分支（仅切回主检出）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1663)
- [#1664 【功能请求】MCP 工具 schema 延迟加载 / tool search，避免大型 MCP server 撑爆上下文](https://atomgit.com/atomgit_atomcode/atomcode/issues/1664)
- [#1665 /team：回执、折叠、重开已修复（d925a3ea0），仅剩 status / clear 是否补待定](https://atomgit.com/atomgit_atomcode/atomcode/issues/1665)
- [#1670 [BUG] Provider 配置缺少自定义 HTTP 请求头支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/1670)
- [#1671 [Feature] 内置 IDE 语言服务通道：悬停类型 / 转到定义 / 语义引用 / 诊断 / 代码操作（让有 IDE 的场景不再退化为 grep + 读文件）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1671)
- [#1672 Feature request: 回合运行中支持切换会话 / 多会话并行运行](https://atomgit.com/atomgit_atomcode/atomcode/issues/1672)
- [#1673 [Bug][WebUI] 技能列表缓存不刷新，思考强度 xhigh 被后端拒绝](https://atomgit.com/atomgit_atomcode/atomcode/issues/1673)
- [#1674 [Feature][AtomGit] 仓库工具支持查找公开仓库，或明确提示个人仓库列表为空](https://atomgit.com/atomgit_atomcode/atomcode/issues/1674)
- [#1675 [Feature][WebUI] 压缩锚点消息与压缩摘要缺来源标注，易被模型误读为新指令、被用户误认为消息乱入](https://atomgit.com/atomgit_atomcode/atomcode/issues/1675)
- [#1676 【Windows】大上下文请求流式输出中途停滞（stream idle timeout），自动续接未能挽救，附 9 条客户端日志证据](https://atomgit.com/atomgit_atomcode/atomcode/issues/1676)

## v5.2.3 (2026-10-13)

### 概览

这一版重点改善网络中断恢复和终端交互：保留已完成进度续接回复，静默超时后刷新连接池并限制重试总等待；同时补齐滚动条、复制、SSH 显示与 WebUI 数学公式，修复历史会话命令和配置问题。

### 更新内容

- **Anthropic 原生缓存**：为工具、system 和对话历史设置最多4个缓存断点，跳过 thinking 块并保留签名；补齐流式累计输入与缓存用量解析，缺失字段保留已有数值，避免重复累计。
- **静默超时连接恢复**：等待响应头超时后，在允许重试时最多刷新一次连接池；建立请求的重试与退避共用总等待预算，默认最多180秒，耗尽后停止自动重试。覆盖 OpenAI 兼容、Responses 和 Anthropic，并在本地日志中记录超时与恢复过程。
- **终端交互更顺畅**：对话滚动条支持点击和拖拽定位，修复抓住端点滑块时跳动及动态任务面板导致的位置变化；复制等待移出界面线程，修复 Linux 剪贴板复制与选择高亮残留，右键菜单不再随鼠标释放意外关闭。
- **网页数学公式**：支持行内与块级 TeX 公式渲染；代码和货币文本保持原样，无法渲染的公式保留原始文本，搜索高亮不破坏公式结构。
- **历史会话命令恢复**：恢复历史会话后，`/goal`、`/loop`、`/queue`、`/policy` 和 `/worktree` 保持可用；新建会话、切换项目和重建运行时也保留同一命令入口。
- **worktree 使用当前项目**：`/worktree` 根据当前会话目录操作 Git 仓库，避免恢复会话或 `/cd` 后仍操作启动时的仓库。
- **网页会话计数一致**：项目侧栏计数与展开列表共用可见性规则，闲置空会话不再计数，fork 分支只计一次；添加工作区时复用运行时已打开的会话，避免重复创建空记录。
- **完整查看记忆**：`/memory` 完整显示全局、项目和本地记忆，在阅读面板中换行、滚动和翻页；长工作流不再按模型提示词预算截断，模型注入仍保留原有预算限制。
- **回复断流自动续接**：连接重置、提前断开或 provider 流式空闲超时时，当前请求已有正文，或上一批工具已全部执行成功并保存结果，且没有新的工具调用或参数片段，可从已保存进度自动续接一次；续接中相同工具、参数与目录的已完成有副作用调用复用结果，避免重复执行。与超时恢复共用预算，支持取消，并在终端和网页显示恢复提示。
- **长对话置顶提问**：用户消息滚出视口后，顶部显示所属回合的一行摘要；长输入合并空白并按显示宽度省略，查看历史时跟随当前回合，原消息可见或窗口过小时不重复显示，复制与导出保持原文。
- **编辑失败提示更简洁**：原文未匹配时默认显示简短原因，点击展开完整错误和当前文件文本；模型仍收到完整恢复信息，工具提示要求使用最新文本并避免重复提交失败参数。
- **后台任务等待去重**：同一任务连续无新输出的轮询合并为可展开的等待记录，显示检查次数；新输出、完成和失败独立保留，并减少模型重复播报等待。
- **请求状态更明确**：区分思考输出、等待重试倒计时、重新请求和持续无输出；Ctrl+O 直接展开/隐藏已收到的实时思考，尚未收到内容时明确提示；展开思考时保持底部跟随，回复首尾多余空行不再占据展示空间。
- **模型偏好保存**：按模型保存思考开关与推理强度，重启后恢复；保存时校验模型支持的档位，避免写入无效配置。
- **WebUI 启动更可靠**：Windows 默认端口落在保留范围时继续顺延探测；TUI `/webui --port` 参数生效，无法识别的参数明确报错。
- **SSH 与链接交互**：修复 Linux 和 SSH 下吉祥物显示，清理通知中的终端控制字符；修复 cmux 中链接悬停手形不稳定及选择文字后链接信息丢失。
- **命令与技能边界**：同名命令和技能按各自入口解析，内置命令保持优先；插件命令可在斜杠菜单中发现，输入历史支持召回斜杠命令。
- **Windows Bash 工具兼容**：优先使用 Git Bash 的 POSIX 工具，避免 `find`、`sort` 被 Windows 同名程序抢占。
- **任务异常不再误报成功**：one-shot Agent 的任务 panic、异常取消或缺失回合终态返回明确内部错误，保留已产生的内容和工具结果；终端、无界面、网页及 ACP 补齐失败映射。
- **配置与凭据安全**：显式指定的配置文件不存在时明确报错，覆盖交互、无界面和 ACP 入口；凭据脱敏覆盖带引号的密钥内容；源码构建缺少官方网关签名能力时明确拒绝请求，避免进程崩溃。

### Issues

- [#1448 在鸿蒙PC使用atomcode，时长提示"API error 网络连接失败"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1448)
- [#1524 [BUG] 频繁出现"响应中断": error decoding response body: Connection reset by peer (os error 54) —— v5.0.9 仍高频复现（#1334 同类，疑未被现有重试覆盖）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1524)
- [#1636 [Web UI] 项目侧栏会话计数包含空会话记录，与展开列表"该目录暂无会话"不一致](https://atomgit.com/atomgit_atomcode/atomcode/issues/1636)
- [#1637 对话窗口体验问题:回滚困难、鼠标复制无高亮且卡顿、滚动滑块无法直接点击](https://atomgit.com/atomgit_atomcode/atomcode/issues/1637)
- [#1639 [共创大赛][Bug] 插件 command 与 skill 同名时，command会覆盖 skill](https://atomgit.com/atomgit_atomcode/atomcode/issues/1639)
- [#1640 [Bug][Windows] bash 工具下 find/sort 被 System32 同名程序抢占，GNU 语义失效且报中文错误](https://atomgit.com/atomgit_atomcode/atomcode/issues/1640)
- [#1641 [Bug] gnome-terminal 下 /app 配对屏二维码被静默降级为仅口令（cell_background 能力检测漏判不自报的终端）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1641)
- [#1642 [Bug] TUI 斜杠命令 /webui 的 --port 参数不生效，仍尝试绑定默认端口 13457](https://atomgit.com/atomgit_atomcode/atomcode/issues/1642)
- [#1643 [Bug] webui 绑定默认端口 13457 遇 10013（Windows 保留端口）时不触发端口顺延，直接启动失败](https://atomgit.com/atomgit_atomcode/atomcode/issues/1643)

## v5.2.2（v5.2.0） (2026-10-10)

### 概览

这一版的核心是**架构与终端界面的重构**：运行时重写为分层结构，所有前端共用一个运行时，会话改为可完整恢复的事件记录；全新的全屏终端界面成为默认，设置、模型、MCP、插件、后台会话都收进了面板。

### 更新内容

- **全新架构**：运行时按「智能体循环 / 能力装配 / 编码运行时」分层重写，旧引擎整体退役；终端、网页、VS Code、ACP 共用同一个运行时，各端行为一致。会话改为逐条事件记录，撤销、回退、压缩都作为新记录追加，不改写历史，中断或崩溃后可以完整恢复。
- **全新终端界面成为默认**：直接运行 atomcode 即打开新版全屏界面，旧界面可用 --classic 或配置 [ui] screen 切回；支持鼠标点击、双击选词、三击选行、右键菜单，跨屏拖拽选中并自动滚动，链接和文件路径点击即可打开；终端标题和标签页显示会话名，并标出哪个会话在等你。
- **设置与管理面板化**：/config 打开设置面板（设置 / Config / Status / Usage / Stats），可查看额度、每日用量和各模型用量；/provider 管理账号与模型，保存后自动检测连通性；/mcp 面板逐个启用、停用 MCP 服务器；/toolbox 在会话中开关单个工具；/plugin 管理插件；/status 显示登录账号与订阅到期时间。
- **后台会话与团队协作**：/background（/bg）把当前会话放到后台继续跑，可分组查看、切换、取回；/review 默认在后台评审，不占用当前对话；后台会话的提问会出现在前台，可就地作答；团队面板列出主会话、成员和子代理的状态、耗时与上下文用量，成员会话会保存，重启后随主会话一起恢复。
- **会话更可靠**：/resume 可预览会话最后聊了什么，按两次 Ctrl+D 删除会话；项目文件夹改名后会话不再丢失；双击 Esc 打开回退面板；在 Git 仓库里，/rewind 默认就能连代码一起回退（不需要再手动开启，设 ATOMCODE_CODE_REWIND=0 可关闭）。
- **新增与增强命令**：/changelog 查看各版本更新内容；/worktree 新建独立工作副本并切换过去；/diff 与 /diff git 查看本会话和工作区的改动；/loop 5m 按固定间隔循环执行；/todo add、/todo clear 直接修改计划；/cost 按模型分列 token 账单；/copy 默认复制最后一条回复，/copy code 复制代码块；/raw 把整段对话输出到终端，方便用终端自己的选择；!cmd 在本机直接执行命令；/cd 支持书签和最近目录；新界面也支持 /proxy、/schedule、/openrouter、/app、/webui、/sync，/upgrade 可就地升级并重启；斜杠菜单按使用频率排序。
- **网页端模型配置重做**：按服务商分组，一张卡片填完服务商和模型，保存后自动检测连通性；可为模型设置可选的推理强度档位与默认档位。
- **模型与思考强度**：F2 / Shift+F2 快速切换模型，切换后可直接选择思考强度，/effort 只列出当前模型支持的档位；保留 GLM、Qwen 的思维链；两个账号用同名模型时，状态行标出是哪个服务商；OpenRouter 授权过就不再每次跳浏览器，已下架的模型不再出现在列表里。
- **交互体验优化**：输入框支持粘贴截图和图片路径，大段粘贴自动折叠；写入和编辑文件的工具调用直接展开显示 diff；Ctrl+R 搜索本项目的输入历史；Ctrl+X 中断当前回合并立即发出排队的消息；工具里的 sudo、ssh 会在输入框里请你输入密码，不再卡住。
- **安全、稳定性与 Windows 兼容，及若干修复**：读取凭据、密钥、.env 等敏感文件前先请求审批；委派出去的子代理有明确边界；重复调用熔断更温和，可用 [coding] repeat_stop_rounds 调整；一次请求的图片数量有上限并自动压缩，不再因请求过大失败；Windows 传统控制台、颜色、按键与框线兼容，控制台画不了新界面时自动退回经典界面并说明原因；Windows 上 /upgrade 不再因旧版本占用而「拒绝访问」；bash 后台进程的输出与结束更可靠；切到严格的服务商后不再每次请求都报 400。

### Issues

- [#1352 [共创大赛][Bug] diff预览有丢失问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1352)
- [#1479 [共创大赛][Bug] Ver5.0.7在使用 /upgrade 更新到5.0.8时会出现拒绝访问](https://atomgit.com/atomgit_atomcode/atomcode/issues/1479)
- [#1564 Windows Terminal 下 Ctrl+V 无法粘贴剪贴板图片（Cline CLI 同环境正常）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1564)
- [#1565 刚上的deepseek-flash模型报错了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1565)
- [#1568 [共创大赛]-[Feature] 希望在添加Provider的时候根据Provider的地址拉取模型列表进行选择](https://atomgit.com/atomgit_atomcode/atomcode/issues/1568)
- [#1570 bug：读取图片后，服务连接失败且当前会话中无法恢复](https://atomgit.com/atomgit_atomcode/atomcode/issues/1570)
- [#1573 [共创大赛][Bug] V5.1.0更新说明中修复ESC逻辑，实测未修复，反倒更糟糕](https://atomgit.com/atomgit_atomcode/atomcode/issues/1573)
- [#1574 [共创大赛][Bug] 表格渲染不完整](https://atomgit.com/atomgit_atomcode/atomcode/issues/1574)
- [#1576 [共创大赛][Bug] 系统提示末尾注入 Today's date，跨零点后约 91.7% 的 prompt 前缀缓存失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1576)
- [#1577 [memory] 记忆注入无预算上限,长期使用 token 成本线性上涨并稀释系统提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1577)
- [#1578 [mcp] 外部输入边界存在大量 unwrap/panic,单个 MCP server 故障可致整个会话崩溃](https://atomgit.com/atomgit_atomcode/atomcode/issues/1578)
- [#1579 一直提示 工具输出一直被截断 之类的，要怎么解决的？](https://atomgit.com/atomgit_atomcode/atomcode/issues/1579)
- [#1581 [共创大赛]-[Feature] 提供 AtomGit 工具的运行时开关](https://atomgit.com/atomgit_atomcode/atomcode/issues/1581)
- [#1583 [v5.1.0] POST /chat 不挂载 MCP 工具，GET /live 挂载：是有意取舍还是缺口？](https://atomgit.com/atomgit_atomcode/atomcode/issues/1583)
- [#1585 [共创大赛][Bug] 长任务偶发"突然结束"，UI 却显示为成功完成](https://atomgit.com/atomgit_atomcode/atomcode/issues/1585)
- [#1586 基于 daemon HTTP API 做垂直发行版的一批实测问题汇总（v5.1.0，33 条，附最小复现）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1586)
- [#1588 [v5.1.0] 工具返回 16KB 截断阈值写死在源码里，没有配置入口（截断后模型会用记忆补数）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1588)
- [#1589 [v5.1.0] GET /live?session_id= 被「孤儿 runtime」占住后无法恢复，只能重启 daemon](https://atomgit.com/atomgit_atomcode/atomcode/issues/1589)
- [#1590 [v5.1.0] switch_session 之后 MCP 工具全部消失，而 /mcp/status 仍显示 connected](https://atomgit.com/atomgit_atomcode/atomcode/issues/1590)
- [#1591 [v5.1.0] .hooks.json 解析失败是静默的，hooks list 仍显示文件 ✓ 存在](https://atomgit.com/atomgit_atomcode/atomcode/issues/1591)
- [#1592 [v5.1.0] hook 的 command 不做环境变量展开，而 .mcp.json 会做](https://atomgit.com/atomgit_atomcode/atomcode/issues/1592)
- [#1593 [v5.1.0] docs/hooks.md 与 docs/webhook-guide.md 与实现不符（13 个扩展点 / webhook 均已失效）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1593)
- [#1594 [v5.1.0] 被 PreToolUse 拒绝的调用，PostToolUseFailure 不带 tool_name，审计里记不下是哪个工具](https://atomgit.com/atomgit_atomcode/atomcode/issues/1594)
- [#1595 [v5.1.0] latest.json 在 release tag 上写的是上一版的校验值，按 tag 锁版本会拿错 sha256](https://atomgit.com/atomgit_atomcode/atomcode/issues/1595)
- [#1596 [共创大赛][Bug] todowrite 单条 action:update 报成功但状态不落盘，叠加 tool-loop 守卫导致会话死锁](https://atomgit.com/atomgit_atomcode/atomcode/issues/1596)
- [#1597 [共创大赛][Bug] Linux版的 AtomCode 在询问是否执行时，选择 全部允许 依然重复询问](https://atomgit.com/atomgit_atomcode/atomcode/issues/1597)
- [#1598 tool-loop guard 误报频繁：todowrite 状态对账 / 长任务轮询 / 任务列表重置 三类合法重复被拦截](https://atomgit.com/atomgit_atomcode/atomcode/issues/1598)
- [#1601 [bug] Ctrl+O 无法切换查看详细思考过程：仅 Streaming 阶段生效，Idle 阶段被 Buffer::apply 静默吞为 NoOp](https://atomgit.com/atomgit_atomcode/atomcode/issues/1601)
- [#1602 [Bug][新TUI] 输出区滚动鼠标切换的是输入框 prompt 历史——鼠标交还态下终端把滚轮转成 ↑/↓](https://atomgit.com/atomgit_atomcode/atomcode/issues/1602)
- [#1603 [Bug] /resume 会话列表 Ctrl+D×2 无法删除历史会话（删除确认提示未出现）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1603)
- [#1604 [Bug][TUI] 推荐输入（下一句猜测）无消失手势且与真输入同形——左移光标/退格后读起来像「已被确认进输入框」](https://atomgit.com/atomgit_atomcode/atomcode/issues/1604)
- [#1605 [Bug] 已命名的历史会话（AI/自动命名）切换后输入框上方名字徽章不显示，与 picker 列表可见性不一致](https://atomgit.com/atomgit_atomcode/atomcode/issues/1605)
- [#1606 [Bug] /mcp reload 在 Agent 回合中被当作普通消息转发给模型，模型编造"不认词/+mcp withdraw"假报错；reload 异步结果反馈弱](https://atomgit.com/atomgit_atomcode/atomcode/issues/1606)
- [#1607 [Bug] TUI 输出区 URL 链接边界越界：吞入尾随 `)` 与后续中文内容（markdown 链接未渲染且无 OSC 8 超链接）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1607)
- [#1608 [Bug] VL 折叠行的“点击展开”提示用 muted 样式与正文同色，用户无法辨识可点击（应用 Accent 交互色）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1608)
- [#1609 [Bug] Ctrl+R 历史搜索：打开即带入上一条 prompt（Enter×2 可误重发），且过滤只显示单条命中、计数为全历史条数而非匹配数](https://atomgit.com/atomgit_atomcode/atomcode/issues/1609)
- [#1610 harness 会话日志重复追加：同一会话每条事实落盘约 6 份，顺序哨兵判据确定性失败（release/v5.2.0）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1610)
- [#1611 [Bug] fresh 会话启动竞态：首轮事实提交先于 publish_staged_session，撞 NotFound(index) 后 session-store 判死并 cancel，日志永久丢写](https://atomgit.com/atomgit_atomcode/atomcode/issues/1611)
- [#1612 [Docs][TUI] 中断并发快捷键已改绑 Ctrl+X：物料按 e1f32e135 标题引用会带上旧键名 Ctrl+B](https://atomgit.com/atomgit_atomcode/atomcode/issues/1612)
- [#1614 [Bug] 新 TUI：Ctrl+O 思考过程文本颜色由终端实测调色板计算而非固定灰，macOS iTerm2 下不是灰色](https://atomgit.com/atomgit_atomcode/atomcode/issues/1614)
- [#1618 TUI 应能解析   CSI-u 键报（vs code 1.140.0, atomcode 5.2）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1618)
- [#1619 5.2.x 会话存储迁移后部分旧会话从 TUI 消失（无 .index，daemon 报 Corrupt）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1619)
- [#1620 [5.2.1] 自动升级后 5.2.0 写入的 v2 会话（.index/.events）全部从 /resume 消失；5.2.1 疑为比 5.2.0 更旧的构建（缺 review 子命令，附二进制指纹与 rollback 验证）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1620)
- [#1621 workspace 全量测试下 session::snapshot 两条稳定失败：store 路径取自其它测试临时改写的 $ATOMCODE_HOME，随后该目录被删除](https://atomgit.com/atomgit_atomcode/atomcode/issues/1621)
- [#1622 webui 在旧内核浏览器（华为浏览器 Chromium 99）中无法正常显示：前端 CSS 使用 105+/108+/111+/117+ 特性，且缺最低浏览器版本说明与无 token 引导页](https://atomgit.com/atomgit_atomcode/atomcode/issues/1622)
- [#1623 webui「登录账号」在 PWA 应用窗口中静默失败：window.open 弹出的 OAuth 授权页无提示、轮询 10 分钟无反馈，需先在浏览器登录 gitcode.com 才能绕过](https://atomgit.com/atomgit_atomcode/atomcode/issues/1623)
- [#1624 team 角色缺 permission 字段时每轮对话重复告警刷屏，且 agents/*.md 角色文件 frontmatter（含 permission）完全无文档、无迁移引导](https://atomgit.com/atomgit_atomcode/atomcode/issues/1624)
- [#1625 webui 服务随 TUI 进程退出而静默停止，桌面客户端只提示"服务没有启动"且无启动引导——建议支持独立守护模式](https://atomgit.com/atomgit_atomcode/atomcode/issues/1625)
- [#1626 会话 bucket 内的备份子目录（bak_*）被扫描器计入，导致同一会话 ID 重复、聊天连接报 HTTP 409 Conflict](https://atomgit.com/atomgit_atomcode/atomcode/issues/1626)
- [#1627 客户端关闭后重启：webui 进程反复短命退出且不绑定端口 16 分钟，登录按钮无服务可连（附完整监控+daemon 日志时间线）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1627)
- [#1629 [共创大赛][Bug] v5.2.1 版本新TUI，windows 平台，对话过程中 control + c 复制，会导致对话终止。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1629)
- [#1630 [共创大赛][Bug] v5.2.1 新TUI，选择右击会出现 “copy the selection put the selected text” 一个类似的按钮提示，会遮挡你选择服务的内容。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1630)
- [#1632 [共创大赛][Bug] atomcode 无法正常授权](https://atomgit.com/atomgit_atomcode/atomcode/issues/1632)
- [#1633 长会话多次 compact 后模型重发相同 todowrite，连续触发 tool loop detected 熔断（附日志证据与改进建议）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1633)
- [#1634 [TUI] 执行 skill 时 SKILL.md 全文原样刷入 transcript 对话区，应折叠为摘要展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1634)

## v5.1.0（v5.2.1） (2026-09-18)

### 概览

这一版扩展了接入面：支持 OpenAI Responses API 和 OpenRouter 免费模型，AtomGit 工具与代码图谱能力增强，并加入可选的代码回溯与每日工作复盘。

### 更新内容

- **Provider 能力扩展**：新增 OpenAI Responses API 支持。
- **AtomGit 工具与代码图谱增强**：atomgit_issue 支持更新与关闭，atomgit_pr 支持列出本人的 PR（list_mine）与修改 PR（update）；代码图谱工具（list_symbols / read_symbol / trace_callers）新增 Kotlin 支持。
- **会话与记忆增强**：新增 list_sessions 工具，可列出本项目的历史会话；新增机器本地记忆层（global > project > local）。
- **Code Rewind 代码回溯（需手动开启）**：设置环境变量 ATOMCODE_CODE_REWIND 后，可回退会话中的代码改动。
- **审批体验与安全加固**：新增「允许所有 Bash」选项，再次询问时会说明原因；审批面板可按 Tab 展开完整的 bash 命令。
- **OpenRouter 一键接入（含免费模型）**：用 /openrouter [key] 或 OAuth（PKCE）登录即可接入 OpenRouter，自动发现并配置免费模型。
- **/worklog 每日工作复盘**：跨项目汇总当天的工作，生成今日小结。
- **性能与 TUI 体验优化，及若干修复**：/resume 列表改为并行扫描，速度提升约 4 倍；-c / resume 启动时只扫描当前会话目录。

### Issues

- [#756 [共创大赛] telemetry write_flag覆盖损坏的配置文件](https://atomgit.com/atomgit_atomcode/atomcode/issues/756)
- [#762 [共创大赛] OpenAI流式解析tool_call索引无上限导致OOM](https://atomgit.com/atomgit_atomcode/atomcode/issues/762)
- [#765 [共创大赛] skill模板shell注入执行顺序导致命令注入](https://atomgit.com/atomgit_atomcode/atomcode/issues/765)
- [#1368 [bug] marketplace 同步失败警告前缀异常（⚠g/⚠d）+ 失败提示冗长刷屏](https://atomgit.com/atomgit_atomcode/atomcode/issues/1368)
- [#1472 [Rust Review] workspace 代码检视：P0/P1 命中点跟踪（2026-08-20）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1472)
- [#1500 [Bug] /mcp tools <server> 传入不存在的 server 键时提示 "(none — server not configured)"，误导用户以为未配置](https://atomgit.com/atomgit_atomcode/atomcode/issues/1500)
- [#1504 [共创大赛][Bug]Team explorer 无法关闭](https://atomgit.com/atomgit_atomcode/atomcode/issues/1504)
- [#1506 [共创大赛][Bug] 模型响应显示不完整，经常说半句就断了，再继续追问立马再回一段](https://atomgit.com/atomgit_atomcode/atomcode/issues/1506)
- [#1511 [共创大赛][Bug]在鸿蒙电脑中shift+tab无法切换模式](https://atomgit.com/atomgit_atomcode/atomcode/issues/1511)
- [#1513 v509接入mmm3出现3次工具调用失败, 依旧念出来系统提示词, 我觉得可能是这个模型就是这么拉胯](https://atomgit.com/atomgit_atomcode/atomcode/issues/1513)
- [#1514 [共创大赛]-[Feature] 希望添加response协议](https://atomgit.com/atomgit_atomcode/atomcode/issues/1514)
- [#1532 [bug] /loop 模式下 goal 为空时陷入死循环，模型重复输出模板回复 80 次](https://atomgit.com/atomgit_atomcode/atomcode/issues/1532)
- [#1535 [共创大赛][Feature] 状态栏常驻显示缓存命中率（cache hit rate）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1535)
- [#1538 codeintel 图谱工具(file_dependencies/blast_radius等)在大工作目录下挂死:CodeIndex 全量建索引无上限无超时](https://atomgit.com/atomgit_atomcode/atomcode/issues/1538)
- [#1539 [共创大赛]-[Feature] openrouter](https://atomgit.com/atomgit_atomcode/atomcode/issues/1539)
- [#1546 [共创大赛]-[Feature] 给底部展示正在使用的模型增加渠道信息展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1546)
- [#1549 [共创大赛][Bug] atomcode连接https://mcp.espressif.com/docs这个MCP时提示出错。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1549)
- [#1550 [共创大赛][Bug] AtomCode 代码图谱工具对 Kotlin 语言超级不友好，任务大的时候非常容易遇到折叠墙](https://atomgit.com/atomgit_atomcode/atomcode/issues/1550)
- [#1551 [Bug][Windows] datalog 会话日志 O(n²) 膨胀：每轮全量快照写入 jsonl 且无轮转/保留策略，29 天写满 36GB 磁盘](https://atomgit.com/atomgit_atomcode/atomcode/issues/1551)
- [#1553 [bug] 网络短暂中断直接掐断响应（os error 10054），无网络探测等待与断点续传](https://atomgit.com/atomgit_atomcode/atomcode/issues/1553)
- [#1558 [共创大赛][Bug] 会话日志只记录轮级汇总，缺少每次 LLM 请求的耗时/token 明细，建议增加请求级粒度](https://atomgit.com/atomgit_atomcode/atomcode/issues/1558)
- [#1561 [Bug][VSCode 扩展] 模型限流（rate_limited）时本轮直接结束 + 排队消息被清空：应保留排队并在限流恢复后自动继续](https://atomgit.com/atomgit_atomcode/atomcode/issues/1561)
- [#1562 [共创大赛]-[Feature]linux/鸿蒙终端环境中，完善允许 Bash执行命令。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1562)
- [#1563 [共创大赛]-[Feature] TUI 审批弹窗信息不足：bash 命令被截断，无法判断执行后果](https://atomgit.com/atomgit_atomcode/atomcode/issues/1563)
- [#1566 模型报错［invalid_request_error/invalid_request_error］ Invalid schema for function 'code_review': null is not of type "array"］](https://atomgit.com/atomgit_atomcode/atomcode/issues/1566)
- [#1567 [共创大赛][Bug]建议提高这个超时时间 stream idle timeout — reconnecting (1/5)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1567)

## v5.0.9 (2026-08-27)

### 概览

这一版让 AtomCode 能调度更多力量：Codex、Claude Code 可作为外部子代理，代码审查新增深度模式，推理强度全面配置化，并实现了 ACP v2 协议。

### 更新内容

- **外部子代理接入（Codex / Claude Code）**：可将 Codex、Claude Code 作为外部子代理的后端调用。
- **代码审查深度模式**：新增 /review deep 与 verify，按维度并行做深度审查，每条发现单独验证过滤后再去重合并。
- **推理强度全面配置化，新增 xhigh 档位**：推理强度改由配置决定，支持服务端下发的 reasoning_effort_levels。
- **ACP v2 协议**：实现 ACP v2，支持会话与恢复、elicitation 交互表单、MCP 以及 v2 HTTP MCP 连接。
- **命令行恢复指定会话**：-p --resume 与 resume 子命令可恢复指定会话，退出时显示会话 id。
- **TUI 交互与上下文压缩优化**：工具调用成功时 ● 圆点转绿（串行、并行、resume 一致）；单个超大回合也能被压缩；压缩时至少保留最近一次真实的问答。
- **若干修复**：Provider / 模型管理与弱模型健壮性增强，以及登录、安全等方面的修复。

### Issues

- [#1456 [共创大赛][Bug] Todowrite工具调用更新状态出错](https://atomgit.com/atomgit_atomcode/atomcode/issues/1456)
- [#1473 5.0.8更新后TUI渲染表格好难看](https://atomgit.com/atomgit_atomcode/atomcode/issues/1473)
- [#1482 [共创大赛][Bug] 使用/login登录时，若用户点击“取消”按钮，则会导致Windows控制台会卡住](https://atomgit.com/atomgit_atomcode/atomcode/issues/1482)
- [#1487 动不动就截断......一点token全浪费在处理截断上了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1487)
- [#1488 [共创大赛][Bug] 输出折叠频繁，消耗很多无意义的 token](https://atomgit.com/atomgit_atomcode/atomcode/issues/1488)
- [#1490 希望添加会话恢复功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/1490)
- [#1492 gmi的mmm3接入atomcode跟个**一样, 但是接到cc里就开了智了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1492)
- [#1494 [共创大赛]-[Feature] 打开的web页面聊天框无法@模糊匹配文件名,希望增加一个](https://atomgit.com/atomgit_atomcode/atomcode/issues/1494)
- [#1495 resume 指令处理超时](https://atomgit.com/atomgit_atomcode/atomcode/issues/1495)

## v5.0.8 (2026-08-20)

### 概览

这一版集中改进终端里的选择与复制，新增智谱 Coding Plan 预设和更多 Hooks 事件，并减少弱模型读大文件时的来回。

### 更新内容

- **鼠标选择与复制**：双击选词、三击选行，选中即复制；bash 命令和输出等工具块也能拖拽选中复制；鼠标捕获改为默认关闭，默认使用终端自带的选择。
- **智谱 Coding Plan 预设**：/provider 可直接添加智谱 Coding Plan；协议切换新增 Ollama，地址留空时自动填入本机地址。
- **Hooks 新增事件**：新增 Stop、StopFailure、PostToolUseFailure，插件可以感知回合结束、API 出错和工具调用失败。
- **/code-review 显示进度**：显示当前轮次（round X/N）和累计的发现数。
- **读大文件更省往返**：read_file 支持按大纲精准定位和一次读多段，减少弱模型反复翻页。
- **若干修复**：交互式 /resume 遇到正被占用的会话时自动另开一个分支；缓解回复被长度截断的问题；WebUI 在局域网 HTTP 下无法发送消息、命令通知重复堆叠；edit_file 未匹配改为黄色提示等。

### Issues

- [#1329 [hook] 补齐 PostToolUseFailure 事件，让插件能区分"工具成功"与"工具失败"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1329)
- [#1468 没有ollama版？](https://atomgit.com/atomgit_atomcode/atomcode/issues/1468)
- [#1470 TUI: 带圈数字序号（①②③等）与后续字符重叠/错位](https://atomgit.com/atomgit_atomcode/atomcode/issues/1470)
- [#1471 [共创大赛][Bug] ghostty 新版本复制回答内容文本有问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1471)

## v5.0.7 (2026-08-19)

### 概览

这一版重点在网页端：可直接管理 Provider、发现模型，并能安装为桌面应用；同时支持按模型配置推理强度，终端交互也大幅增强。

### 更新内容

- **WebUI 管理 Provider 与发现模型**：可直接在网页中管理 Provider、发现并添加模型；新增模型时复用已有账号，不必重复录入。
- **WebUI 可安装为应用并发送通知**：支持安装为桌面应用（PWA），任务完成时发送浏览器通知；新增常驻的 Todo 进度面板，侧边栏重构，可调字号，并展示轮次统计。
- **按模型配置推理强度**：可按模型配置推理强度档位；TUI /provider 支持多选，WebUI 只列出端点实际支持的档位，并在多个客户端之间同步。
- **TUI 交互大幅增强**：支持按语义选择会话内容，鼠标可在输入框和历史中选择文本，会话选择器内可直接预览会话，上下键按折行后的显示行移动；重复粘贴可展开长文本，长任务折行更稳定。
- **安全能力升级**：凭据类 shell 命令的防护策略可配置，审批时给出的授权条件会持久保存。
- **若干修复**：WebUI 输入法组合输入被覆盖、侧边栏闪烁、等待指示、历史轮次时间戳丢失、通知权限弹窗、消息排队与同步；Orca 终端兼容、Windows 表格渲染、代理回环泄漏；VSCode 会话标签标题截断、JetBrains 模型切换下拉高亮；插件 home 目录重复枚举、输入历史按项目隔离、Team 工具输出折叠等。

### Issues

- [#1312 [共创大赛][Bug] vscode的扩展一旦出现会话名字过长，在窗口过小的状态下会出现不显示关闭按钮](https://atomgit.com/atomgit_atomcode/atomcode/issues/1312)
- [#1348 5.0.5 历史会话webui里的时间戳 显示的时间是恢复时的时间吗, 能改成显示这条消息发送时的时间吗](https://atomgit.com/atomgit_atomcode/atomcode/issues/1348)
- [#1349 [bug] 对话界面显示内部系统文本（"我就在任务1上！继续任务2！"、<system-reminder> 块泄漏到会话显示）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1349)
- [#1376 [Feature] 文本输入类似编缉一样删除/修改](https://atomgit.com/atomgit_atomcode/atomcode/issues/1376)
- [#1381 [共创大赛]-[Feature] /init指令需要自定义](https://atomgit.com/atomgit_atomcode/atomcode/issues/1381)
- [#1390 [Enhancement] TUIX 输入历史应按工作目录/会话隔离，避免跨项目上下文污染](https://atomgit.com/atomgit_atomcode/atomcode/issues/1390)
- [#1395 在回复skill提问的时候应该允许多行输入](https://atomgit.com/atomgit_atomcode/atomcode/issues/1395)
- [#1396 [共创大赛][Bug] Tab键误触发切换模式](https://atomgit.com/atomgit_atomcode/atomcode/issues/1396)
- [#1400 fix(plugin): 修复 home 目录下插件 scope 重复枚举（对应 PR #992）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1400)
- [#1409 /paste在回答skill提问时无效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1409)
- [#1410 终端输入 atomcode 后自动填充了 OSC 转义序列残留 ］11;rgb:ffff/ffff/ffff\](https://atomgit.com/atomgit_atomcode/atomcode/issues/1410)
- [#1414 [bug] Windows 窗口缩放到 1/4 大小（Win+←+↑）后对话输入框无法输入](https://atomgit.com/atomgit_atomcode/atomcode/issues/1414)
- [#1415 [bug] load session failed：.lease 文件被锁定 os error 33（Windows ERROR_LOCK_VIOLATION）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1415)
- [#1416 [bug] /resume 恢复会话出现 "loading session" 卡死（加载无超时/锁死锁/无法中断）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1416)
- [#1418 [共创大赛][Bug] 作答输入无法用左右键控制光标](https://atomgit.com/atomgit_atomcode/atomcode/issues/1418)
- [#1419 [共创大赛][Bug] windows上powershell中使用时模型回答部分内容未正常显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1419)
- [#1422 [共创大赛]-[Feature] 长文本ctrl + v两次，把全文贴到终端里](https://atomgit.com/atomgit_atomcode/atomcode/issues/1422)
- [#1425 [共创大赛]-[Feature] 视觉化移动光标](https://atomgit.com/atomgit_atomcode/atomcode/issues/1425)
- [#1426 [Bug] TUI markdown 列表编号低对比度不可见（选中才可见）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1426)
- [#1427 [共创大赛]-[Feature] 希望webui增加任务完成时的浏览器提醒](https://atomgit.com/atomgit_atomcode/atomcode/issues/1427)
- [#1429 [共创大赛][Bug] 我只开了auto，不知道什么时候改成build了？](https://atomgit.com/atomgit_atomcode/atomcode/issues/1429)
- [#1432 [共创大赛]-[Feature] /provider 添加模型增加默认的思考强度字段](https://atomgit.com/atomgit_atomcode/atomcode/issues/1432)
- [#1433 [bug] request_user_input 自由文本输入长内容无换行，被截断隐藏（truncate 而非 wrap）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1433)
- [#1434 [bug] 切换窗口后输入内容不实时回显，需按删除/空格才触发显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1434)
- [#1435 [共创大赛][Bug] 23%tok窗口就过早自动压缩](https://atomgit.com/atomgit_atomcode/atomcode/issues/1435)
- [#1437 task 子代理(hard 档)只路由到 capable_model 模型(GL M-5.2)且易卡住](https://atomgit.com/atomgit_atomcode/atomcode/issues/1437)
- [#1438 PR 说明中拦截 token/key 关键词：无文档无开关，建议改为密钥格式识别+分层策略](https://atomgit.com/atomgit_atomcode/atomcode/issues/1438)
- [#1444 [共创大赛][Bug] agent 执行多任务过程中，手动取消，输入新提示词，还是会继续上一次的任务](https://atomgit.com/atomgit_atomcode/atomcode/issues/1444)
- [#1447 申请给auto模式解除限制 - 安全策略已阻止工具调用：凭据不能通过通用 shell 参数、临时文件或环境变量传递](https://atomgit.com/atomgit_atomcode/atomcode/issues/1447)
- [#1450 web UI 历史对话的时间显示不对,时间总是显示的当前系统时间（atomocode v5.0.6）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1450)
- [#1454 [Bug] webui 切换模型推理强度未广播同步到 TUI](https://atomgit.com/atomgit_atomcode/atomcode/issues/1454)
- [#1455 [优化] 模型思考强度配置展示优化：档位符号、官方模型锁定、默认值合并](https://atomgit.com/atomgit_atomcode/atomcode/issues/1455)
- [#1457 [优化] 会话历史：事件时间显示在文字前且带年月日、prompt/回答左右对齐+背景色区分](https://atomgit.com/atomgit_atomcode/atomcode/issues/1457)

## v5.0.6 (2026-08-12)

### 概览

这一版带来多 Agent 并行协作（Agent Team）和按需启用的语义代码智能（LSP），长任务的中断恢复更可靠，并新增交互式配置编辑器。

### 更新内容

- **Agent Team 异步协作**：多个 Agent 并行执行任务，实时展示成员状态、任务详情与 Token 消耗。
- **语义代码智能**：可按需启用 LSP，提供符号读取、引用查找、调用链分析等代码理解工具，分析大型项目更高效。
- **Goal 长任务恢复**：暂停、压缩、切换模型或异常中断后仍保留任务进度与上下文，减少重复执行和任务丢失。
- **交互式 /config 配置编辑器**：直接在 TUI 中管理配置；新增 Xiaomi MiMo、OpenCode Zen 等 Provider 预设，支持按模型配置视觉能力。
- **MCP 优化**：读取并遵循 MCP 服务器提供的使用说明（instructions）；加强 HTTP 响应大小限制、stdio 超时恢复与并发处理，更稳定也更安全。
- **会话与 WebUI 体验**：可配置 /resume 的历史截断、跨工作区继续会话、执行中追加消息；TodoWrite 工具行显示具体任务名；移动端输入与模型切换体验改进。
- **视觉与大文件处理**：模型可通过 supports_vision 声明原生图片能力；read_file 增加分页提示，避免超大文件一次性进入上下文。
- **若干修复**：DeepSeek V4 工具调用兼容、F2 跳过不可用模型、Goal / Todo 面板状态不同步、长任务折行、输入前缀丢失、WebUI 消息排队与同步、会话内部提醒外泄等。

### Issues

- [#737 [共创大赛] bash工具dd命令绕过危险操作检测](https://atomgit.com/atomgit_atomcode/atomcode/issues/737)
- [#738 [共创大赛] bash工具无空格重定向绕过关键文件保护](https://atomgit.com/atomgit_atomcode/atomcode/issues/738)
- [#752 [共创大赛] MCP HTTP响应体无大小限制导致OOM](https://atomgit.com/atomgit_atomcode/atomcode/issues/752)
- [#787 [共创大赛] MCP registry call_tool跨await持锁导致阻塞](https://atomgit.com/atomgit_atomcode/atomcode/issues/787)
- [#880 WeCom WebSocket errcode 846609: aibot websocket not subscribed - response delivery fails silently](https://atomgit.com/atomgit_atomcode/atomcode/issues/880)
- [#1324 w10 v5.0.4 TUI出现标号文字重叠问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1324)
- [#1335 tui v5.0.5 win10在429以后添加provider, 写完4项以后按回车没反应](https://atomgit.com/atomgit_atomcode/atomcode/issues/1335)
- [#1347 [bug] 新对话自动名称变成 <system-reminder>；/webui 输入中文在终端显示乱码](https://atomgit.com/atomgit_atomcode/atomcode/issues/1347)
- [#1357 [共创大赛]-[Feature] atomcode工作时，若配置的多模态模型，可以让agent自己就能看到png的图，现在多模态模型接入无法查看图片](https://atomgit.com/atomgit_atomcode/atomcode/issues/1357)
- [#1358 askpass 测试使用固定临时目录，可能因目录残留而失败](https://atomgit.com/atomgit_atomcode/atomcode/issues/1358)
- [#1361 [Bug/确认] MCP client 是否注入 server initialize 返回的 instructions 字段（说话纪律等行为约束未生效）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1361)
- [#1362 [bug] /webui 每轮对话结束后终端回显乱码的 <system-reminder> 块（UTF-8 破坏 + system 消息泄漏）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1362)
- [#1363 [Bug] atomcode多模态支持设计路线完全错误，再次催促官方合入多模态BU修复的PR](https://atomgit.com/atomgit_atomcode/atomcode/issues/1363)
- [#1371 任务规划不够详细](https://atomgit.com/atomgit_atomcode/atomcode/issues/1371)
- [#1377 fix(capabilities): 清理 LSP 写入失败后的 pending 请求](https://atomgit.com/atomgit_atomcode/atomcode/issues/1377)
- [#1384 [feature] 安全拦截触发时不应直接终止回合，应给用户提供可选择、可执行的替代方案](https://atomgit.com/atomgit_atomcode/atomcode/issues/1384)
- [#1386 [共创大赛]-[Feature]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1386)
- [#1387 [Bug] WebUI turn 进行中无法发送 prompt（输入被吞/按钮无反应）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1387)
- [#1388 [共创大赛][Bug] 添加自定义 provider，`Base URL` 显示不全](https://atomgit.com/atomgit_atomcode/atomcode/issues/1388)
- [#1389 [Bug] 插件 hooks 配置 {"hooks":{...}} 包装格式不兼容，导致 plugin trust 报 "no hooks"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1389)
- [#1392 【Bug / WebUI 移动端】聊天输入框无法换行：手机软键盘回车键直接发送消息](https://atomgit.com/atomgit_atomcode/atomcode/issues/1392)

## v5.0.5 (2026-08-07)

### 概览

这一版让 Goal 成为可持续推进的目标，支持任务运行中追加引导、回合结束给出下一步建议，并能原样编辑 GBK 编码文件。

### 更新内容

- **Goal 持续目标**：目标达成或用完轮数后仍会保留，下一条消息可以接着推进；按 Esc 暂停，下次提交时恢复；界面上常驻显示目标状态。
- **执行中引导与下一步建议**：任务运行中可以追加引导消息；回合结束后根据结果给出下一句输入建议。
- **原样编辑 GBK / GB18030 文件**：编辑工具保留文件原有的编码。
- **目录选择器改版**：/cd 的目录选择器重新设计；输入的路径前缀不存在时，回车落到高亮的匹配项。
- **服务地址全部可配置**：所有服务端地址都可以在配置中修改，便于私有化部署。
- **若干修复**：.mcp.json 支持注释，MCP 工具名规范化、协议版本协商；首次临时 429 静默重试；路径不存在时提示最近的上级目录；凭据类 shell 命令不再反复重试；浅色、深色终端下的文字对比度；旧版 Windows 控制台调整窗口大小后的重排等。

### Issues

- [#894 使用问题：终端交互界面缩放（窗口大小调整）因未做防抖处理的SIGWINCH信号引发类内存溢出卡死](https://atomgit.com/atomgit_atomcode/atomcode/issues/894)
- [#1252 bug: 同名 skill 不同目录时去重逻辑误删全部而非保留一个 — `/skills dedup-skill` 结果为空](https://atomgit.com/atomgit_atomcode/atomcode/issues/1252)
- [#1287 模型提问时, 模型输出在cli里显示不全, 看起来新增的提问区域把输出遮挡了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1287)
- [#1290 [共创大赛][Bug] 【Bug】历史会话迁移后按"回合"被拆成多个独立会话，旧格式文件未清理，/login 同步后会话列表错乱](https://atomgit.com/atomgit_atomcode/atomcode/issues/1290)
- [#1291 [共创大赛][Bug] TUI 窗口最大化/恢复后界面消失](https://atomgit.com/atomgit_atomcode/atomcode/issues/1291)
- [#1292 todolist很难触发](https://atomgit.com/atomgit_atomcode/atomcode/issues/1292)
- [#1293 [共创大赛][Bug] 首次使用/webui报错，无法正常打开web界面](https://atomgit.com/atomgit_atomcode/atomcode/issues/1293)
- [#1295 5.0.4版报告 os error 5](https://atomgit.com/atomgit_atomcode/atomcode/issues/1295)
- [#1296 [5.0.3][Windows] datalog 追加 .jsonl 路径在沙箱身份下报 os error 5，每轮对话弹 "session transcript was not saved"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1296)
- [#1297 [Bug] request_user_input 在 TUI 端选择后，WebUI 对应弹窗未隐藏](https://atomgit.com/atomgit_atomcode/atomcode/issues/1297)
- [#1298 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1298)
- [#1299 [共创大赛]-[Feature] 新增功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/1299)
- [#1302 5.0.4: session transcript .jsonl save fails with EACCES on Windows (os error 5)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1302)
- [#1303 llm在尝试读取secrets时遭到cli阻止导致多次工具调用失败从而出现对话中断](https://atomgit.com/atomgit_atomcode/atomcode/issues/1303)
- [#1304 [共创大赛][Bug] session transcript was not saved](https://atomgit.com/atomgit_atomcode/atomcode/issues/1304)
- [#1305 mcp stdio的不知道为啥用不了了 w10 v5.0.4](https://atomgit.com/atomgit_atomcode/atomcode/issues/1305)
- [#1306 [共创大赛][Bug] 一直出这个警告“⚠ session transcript was not saved; check available disk space: C:\Users\73887\.atomcode\sessions\51b941699e6d8685\bf2f0af7-4c5d-43d4-94cf-404dc148ad8c.jsonl: 拒绝访问。 (os error 5)”](https://atomgit.com/atomgit_atomcode/atomcode/issues/1306)
- [#1308 [共创大赛][Bug] 在webui 中做出选择后cli 的选择框未及时同步关闭](https://atomgit.com/atomgit_atomcode/atomcode/issues/1308)
- [#1313 [Bug] 使用 /webui 后直接退出，会话结束时报 "session transcript was not saved; ... 拒绝访问 (os error 5)"，jsonl 落盘为 0 字节](https://atomgit.com/atomgit_atomcode/atomcode/issues/1313)
- [#1314 [Bug] Windows 平台会话转录文件（.jsonl）持续写入失败 — 5.0.2/5.0.4 均复现，transcript writer regression](https://atomgit.com/atomgit_atomcode/atomcode/issues/1314)
- [#1315 [Bug] 多开 atomcode 进程时，会话结束同样报 "session transcript was not saved; ... 拒绝访问 (os error 5)"，jsonl 为 0 字节](https://atomgit.com/atomgit_atomcode/atomcode/issues/1315)
- [#1316 [Bug] /cd 切换工作目录时可选目录数量过少，少于 /webui 浏览器界面展示的项目分组](https://atomgit.com/atomgit_atomcode/atomcode/issues/1316)
- [#1317 [Bug] Windows 5.0.4 会话结束时 transcript 保存失败: 拒绝访问 (os error 5)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1317)
- [#1320 [Bug] Windows: 活跃会话 transcript jsonl 写入报 os error 5（拒绝访问），datalog 主记录正常](https://atomgit.com/atomgit_atomcode/atomcode/issues/1320)
- [#1321 [Windows] Session transcript save fails with 拒绝访问 (os error 5) since auto-update — all session .jsonl stay 0 bytes](https://atomgit.com/atomgit_atomcode/atomcode/issues/1321)
- [#1323 [BUG] session transcript 拒写 os error 5: append_jsonl_line lock_exclusive 撞同session snapshot写流程排它锁规律触发](https://atomgit.com/atomgit_atomcode/atomcode/issues/1323)

## v5.0.4 (2026-08-04)

### 概览

这一版新增本地定时任务，可注册到系统调度器无人值守运行；同时加入 /rewind 命令和输入历史搜索。

### 更新内容

- **本地定时任务**：新增 atomcode schedule 子命令（add / list / remove / enable / disable），自动注册到系统调度器（launchd、systemd、Windows 任务计划程序），无人值守运行时拒绝高风险命令；在 TUI 中用 /schedule 查看任务列表。
- **/rewind 与历史搜索**：新增 /rewind 打开检查点选择器；Ctrl+R 反向搜索输入历史。
- **登录后自动同步 CodingPlan 模型**：登录 CodingPlan 后自动拉取可用模型。
- **项目记忆目录可自定义**：用 ATOMCODE_PROJECT_MEMORY_DIR 指定项目级记忆存放的位置。
- **若干修复**：网络中断时保留已输出的内容，并提示可能的代理原因（10054）；Windows 粘贴截图；工具块渲染重叠；深色主题下灰色文字看不清；VSCode / JetBrains 插件内置程序的更新替换；启动速度提升等。

### Issues

- [#1255 memory 工具 project scope 存储路径硬编码 .atomcode/，建议支持宿主自定义](https://atomgit.com/atomgit_atomcode/atomcode/issues/1255)
- [#1258 rewind 不能用](https://atomgit.com/atomgit_atomcode/atomcode/issues/1258)
- [#1260 [共创大赛][Bug] 无法粘贴图片提示[错误：剪贴板中没有图片。]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1260)
- [#1268 [共创大赛][Bug] AtomCode 扩展 0.1.2 后台持续写 rewind 快照（git 仓库），导致 cmd/git.exe 窗口频繁闪现、C 盘被持续占满、部分会话历史对话无法显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1268)
- [#1269 [Bug] 鸿蒙 PC 上 /provider 配置界面无法使用 Ctrl+A 添加快捷键添加模型](https://atomgit.com/atomgit_atomcode/atomcode/issues/1269)
- [#1271 [共创大赛][Bug] request_user_input 在多条驱动路径下被静默 Null 应答，导致前端无弹窗、模型误判"用户取消"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1271)
- [#1275 [共创大赛][Bug] 删除会话失败，请查看 AtomCode 日志了解详情。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1275)
- [#1276 [共创大赛]-[Feature] 能否加速一下会话删除功能，当我删除大量会话的时候要等一会才能删除](https://atomgit.com/atomgit_atomcode/atomcode/issues/1276)
- [#1277 [共创大赛][Bug] webui 会话列表选中后滚动位置丢失——点击深层会话后列表回滚到顶部，且从不滚动到选中项](https://atomgit.com/atomgit_atomcode/atomcode/issues/1277)
- [#1279 [共创大赛][Bug] webui左侧的对话列表里面点击其他会话的时候，如果当前会话没有结束，会触发当前会话中断，并在喇叭里面听到响声。稳定复现。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1279)
- [#1281 [共创大赛][Bug] atomcode工具内部指令优先级超越用户指令，用户输入明确禁止编译和禁止执行脚本，但是任务完成后还是执行了脚本](https://atomgit.com/atomgit_atomcode/atomcode/issues/1281)
- [#1283 TUI 流式长行重复扫描缓冲，导致渲染性能退化](https://atomgit.com/atomgit_atomcode/atomcode/issues/1283)
- [#1288 [共创大赛][Bug] 双击ESC看更新日志改进了Rewind功能，但是我的5.0.3没生效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1288)

## v5.0.3 (2026-07-30)

### 概览

这一版重做了 /provider 管理面板，新增基于检查点的安全回退、工具输出存档和回合上限检查点，长会话更可控。

### 更新内容

- **/provider 管理面板重做**：分账号、模型两个页签，可按厂商预设添加（新增 TaoToken 预设），可编辑账号与模型；/model 按账号分组。
- **安全回退**：基于工作区检查点，把会话和代码改动一起退回到之前的某一步。
- **工具输出存档**：超长的工具输出另存一份，模型按需用 fetch_output 分页读取，长会话不再膨胀。
- **回合上限检查点**：达到 [coding] max_rounds 设定的轮数时，询问继续还是停止，而不是直接中断。
- **TUI 体验**：用户输入带背景色块；子任务进度固定在底栏；新增切换模型的快捷键；/skills 支持一次选多个并模糊过滤；新增 shell 自动补全。
- **/cost 更准确**：按 models.dev 的价格计算，并按 Provider 和模型分别统计。
- **若干修复**：Windows 改用系统 TLS，绕过指纹拦截；AtomGit 401 后自动恢复登录；鸿蒙系统没有 bash 时改用 sh；MCP stdio 进程退出后自动恢复；WebUI 同步模式支持 /compact、上传的图片刷新后不再丢失、回合进行中拒绝切换模型等。

### Issues

- [#1188 [Feature] App 端支持 request_user_input 工具交互（选择弹窗）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1188)
- [#1193 [Bug] webui上传图片bug](https://atomgit.com/atomgit_atomcode/atomcode/issues/1193)
- [#1194 [共创大赛][Bug] 配置了provider不生效，终端还是提示让配置provider，无法正常使用](https://atomgit.com/atomgit_atomcode/atomcode/issues/1194)
- [#1199 Installer may skip PATH update when an existing entry only contains the install directory as a substring](https://atomgit.com/atomgit_atomcode/atomcode/issues/1199)
- [#1201 [共创大赛][Bug] 版本更新后 开启多个AtomCode窗口时，webui界面切换模型问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1201)
- [#1202 [共创大赛]-[Feature] 自定义指令的参数配置和校验](https://atomgit.com/atomgit_atomcode/atomcode/issues/1202)
- [#1203 [Bug] atomcode.exe webui 直接启动时 MCP 工具在 Chat 中不可用](https://atomgit.com/atomgit_atomcode/atomcode/issues/1203)
- [#1204 atomcode 5.0.2 的 /cost 命令无法区分单个模型各自消耗的词元](https://atomgit.com/atomgit_atomcode/atomcode/issues/1204)
- [#1206 [共创大赛][Bug] VSCode 扩展聊天面板中 vscode://file/ 协议链接不可点击跳转](https://atomgit.com/atomgit_atomcode/atomcode/issues/1206)
- [#1207 [共创大赛][Bug] 无法登录+设置代理失败](https://atomgit.com/atomgit_atomcode/atomcode/issues/1207)
- [#1208 [共创大赛][Bug] TUI偶发出现两行或多行重复行](https://atomgit.com/atomgit_atomcode/atomcode/issues/1208)
- [#1209 429等错误不应直接结束](https://atomgit.com/atomgit_atomcode/atomcode/issues/1209)
- [#1210 BUG: v5.0.2 crash-orphaned .lease / .meta.lock 0-byte files block SessionManager::delete — session stuck as undeletable](https://atomgit.com/atomgit_atomcode/atomcode/issues/1210)
- [#1211 BUG: v5.0.2 legacy .json + native .ui.json dual-form coexistence causes session click to jump to a new session](https://atomgit.com/atomgit_atomcode/atomcode/issues/1211)
- [#1212 BUG: v5.0.2 fork_native_session leaves orphaned fork copies shattering one conversation into many session rows](https://atomgit.com/atomgit_atomcode/atomcode/issues/1212)
- [#1215 [BUG] 会话JSON末尾缺turn_count必填字段导致反序列化失败,会话点开卡死](https://atomgit.com/atomgit_atomcode/atomcode/issues/1215)
- [#1217 [共创大赛][Bug] 在补充回答大模型的问题场景下，无法粘贴信息,只能键盘输入](https://atomgit.com/atomgit_atomcode/atomcode/issues/1217)
- [#1222 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1222)
- [#1223 [Bug] /webui 启动后 TUI 未获得 sync 状态，webui 消息不同步到 TUI](https://atomgit.com/atomgit_atomcode/atomcode/issues/1223)
- [#1225 内容重复展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1225)
- [#1229 [共创大赛][Bug]AtomCode多窗口时，在webui删除会话404](https://atomgit.com/atomgit_atomcode/atomcode/issues/1229)
- [#1230 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1230)
- [#1231 cli使用领取的glm5.2时, 莫名其妙使用了不存在也未声明的brainstorming skill, 并且markdown表格底边显示不全, 还出现了滚动页面文字重复和内容显示不全的问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1231)
- [#1234 [共创大赛][bug] GLM-5.2是支持1m的，还写200k就不对了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1234)
- [#1237 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1237)
- [#1238 模型回复太慢的问题请求解决](https://atomgit.com/atomgit_atomcode/atomcode/issues/1238)
- [#1240 [Bug] PluginManager Marketplace 选择后按 Enter 导致 atomcode abort 退出](https://atomgit.com/atomgit_atomcode/atomcode/issues/1240)
- [#1241 插件 marketplace 安装的 skill 无法被 $ 和 /skills 发现](https://atomgit.com/atomgit_atomcode/atomcode/issues/1241)
- [#1242 [Bug] WebUI 刷新后图片和 error 信息不展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1242)
- [#1243 [bug] vision_preprocessor_provider 未配置/配置不存在的 model 时，图片没有透传，显示 [图片识别失败]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1243)
- [#1244 [bug] webui 贴图发送后，同步的 TUI 只显示文本不显示图片](https://atomgit.com/atomgit_atomcode/atomcode/issues/1244)
- [#1245 [Bug] /skills 贪婪匹配多个 skill 名未生效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1245)
- [#1246 [Bug] WebUI 模型下拉框未展示 CodingPlan 等新 schema 模型](https://atomgit.com/atomgit_atomcode/atomcode/issues/1246)
- [#1247 [Bug] WebUI sync 模式下 /compact 提示"暂不支持"，无法压缩会话](https://atomgit.com/atomgit_atomcode/atomcode/issues/1247)
- [#1248 [Bug] WebUI sync 模式：模型与 TUI 不一致 + 切模型中断 TUI 任务 + "继续"不接中断的现场](https://atomgit.com/atomgit_atomcode/atomcode/issues/1248)
- [#1251 [bug] daemon live hub 广播未按 session_id 过滤，不同会话的模型切换互串](https://atomgit.com/atomgit_atomcode/atomcode/issues/1251)

## v5.0.2 (2026-07-24)

### 概览

这是一个稳定性更新：自定义指令参数生效，配置出错不再导致无法启动，网络兼容性进一步改善。

### 更新内容

- **自定义指令参数生效**：自定义指令的 args 字段真正生效，参数会填进指令内容。
- **配置容错**：无效的 provider 配置段会被隔离，不再导致启动失败，/model 等写入照常进行。
- **网络兼容**：AtomGit 连接失败时改用 TLS 1.2 重试；单个损坏的系统根证书不再导致无法联网。
- **若干修复**：WebUI 切换项目时同步 TUI 状态、模型选择器轮询优化；安装脚本按完整路径项判断 PATH。

### Issues

- [#518 [共创大赛]-[Feature] git commit message 有时会是英文](https://atomgit.com/atomgit_atomcode/atomcode/issues/518)
- [#1015 需求：建议VSCode插件支持实时展示模型规划的任务清单](https://atomgit.com/atomgit_atomcode/atomcode/issues/1015)
- [#1022 [共创大赛][Bug] idea atomcode插件还在对话中，报login failed](https://atomgit.com/atomgit_atomcode/atomcode/issues/1022)
- [#1175 [Bug] VSCode/JetBrains 插件运行模式与 TUI 不一致（缺 AcceptEdits，命名不统一）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1175)
- [#1195 无有效移除项目功能，且“设为默认目录（重启后仍生效）。”并不会生效。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1195)
- [#1200 [Bug] WebUI 切换项目目录后未同步到其他端，sync 状态丢失](https://atomgit.com/atomgit_atomcode/atomcode/issues/1200)

## v5.0.1 (2026-07-24)

### 概览

这一版让模型能在界面里直接向你提问，加强了项目 MCP 与插件 hooks 的信任管理，并改善了企业网络环境下的连接。

### 更新内容

- **选择题直接在界面中回答**：模型需要你做决定时，会在 TUI 或 WebUI 中弹出单选、多选或自由填写的问题，多个问题可以一次答完；默认开启。
- **项目 MCP 信任**：项目 .mcp.json 里的 MCP 服务器需要先 /mcp trust 才会连接，可用 /mcp untrust 撤回；.mcp.json 支持注释；插件 hooks 信任后才运行，插件内容变化后会重新询问。
- **企业网络兼容**：跟随系统代理（Windows / macOS）；信任系统根证书并支持 SSL_CERT_FILE；登录连接失败时给出排查引导。
- **TUI 体验**：等待时显示实时 token 计数，长任务不再像卡住；/resume 选择器改版并标出删除、重命名的按键；/status、/diff、/rename 等可在任务进行中执行；/todo add 直接添加任务。
- **技能更容易触发**：技能目录写进系统提示，匹配的技能会优先使用；子代理 task 工具默认开启。
- **若干修复**：Bash 超时或取消时结束整个进程树（Windows / Unix）；编辑工具更能容忍空白差异；宽表格渲染、Windows 终端二维码、TERM=dumb 下方向键失效；外部模型 429 不再误报 CodingPlan 超额；接近上下文上限时为输出预留空间等。

### Issues

- [#514 [共创大赛][Bug] ❌ 不使用 Windows 证书库 ❌ 不读取 SSL_CERT_FILE ❌ 不信任系统 CA store ❌ OCSP/CRL 在企业代理下失败 ❌ 直接 connection failed](https://atomgit.com/atomgit_atomcode/atomcode/issues/514)
- [#693 [共创大赛]-[Feature] 添加 AskUserQuestion 交互式问答工具和 TUI overlay](https://atomgit.com/atomgit_atomcode/atomcode/issues/693)
- [#817 提问，调用mcp，选了总是，但还是需要反复确认](https://atomgit.com/atomgit_atomcode/atomcode/issues/817)
- [#956 [P0] provider/retry.rs std::thread::sleep 阻塞 tokio 运行时风险](https://atomgit.com/atomgit_atomcode/atomcode/issues/956)
- [#960 [P1] pre_exec 闭包缺少 async-signal-safe 约束注释](https://atomgit.com/atomgit_atomcode/atomcode/issues/960)
- [#964 [P2] 部分 ? 传播链路缺少 .context() 错误注解](https://atomgit.com/atomgit_atomcode/atomcode/issues/964)
- [#977 [共创大赛]-[Feature] 当.claude文件夹被添加到.gitignore忽略时, atomcode cli无法艾特其下的skills, 也不会自动使用其下的skills](https://atomgit.com/atomgit_atomcode/atomcode/issues/977)
- [#1004 [Bug] TUI 中执行斜杠命令的输出未同步到 webui](https://atomgit.com/atomgit_atomcode/atomcode/issues/1004)
- [#1006 [Bug] TUI 中 /cd 切换目录和 /resume 切换会话未同步到 webui](https://atomgit.com/atomgit_atomcode/atomcode/issues/1006)
- [#1043 bug：任务完成后AtomCode自己给自己发了一句毫无关联的对话并自己澄清了（疑似与他人对话串一起了）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1043)
- [#1045 [共创大赛][Bug] webui输入prompt发送之后不见了，但是同步状态下的tui会显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1045)
- [#1074 FAQ文档中的几处错误：auth.json文件名与cargo install路径](https://atomgit.com/atomgit_atomcode/atomcode/issues/1074)
- [#1076 bug：正常对话过程中突发的AtomCode无响应(AtomCode daemon started but not responding)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1076)
- [#1097 bug：上下文对话的搜索关键词功能失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1097)
- [#1102 Plugin loader 应兼容 Claude Code 默认目录约定（plugin.json 未显式声明时下钻扫描）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1102)
- [#1112 [Plugin] 插件描述截断无省略提示，用户无法感知内容被截断](https://atomgit.com/atomgit_atomcode/atomcode/issues/1112)
- [#1113 [Doc] bundled docs 快照（docs-zh.json）未包含 /loop 相关内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/1113)
- [#1114 [共创大赛][Bug] 429处理问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1114)
- [#1117 新的usage没有以前cost好用](https://atomgit.com/atomgit_atomcode/atomcode/issues/1117)
- [#1118 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/1118)
- [#1121 增加粘贴图片alt+v快捷键](https://atomgit.com/atomgit_atomcode/atomcode/issues/1121)
- [#1123 check_destructive_command 漏判单文件删除与 mv 移出目录，删除审批可被等价命令绕过](https://atomgit.com/atomgit_atomcode/atomcode/issues/1123)
- [#1124 [共创大赛]-[Feature] 新增 ask 内置工具，支持 LLM 在对话中向用户发起单选/多选/文本输入](https://atomgit.com/atomgit_atomcode/atomcode/issues/1124)
- [#1125 [共创大赛][Bug] 终端TUI模式下markdown表格没有渲染显示，直接显示的markdown源码，网页模式正常](https://atomgit.com/atomgit_atomcode/atomcode/issues/1125)
- [#1126 [共创大赛]-[Feature] 建议安装脚本支持MSYS2](https://atomgit.com/atomgit_atomcode/atomcode/issues/1126)
- [#1127 [共创大赛]-[Feature] 聊天窗口字体问题 + 文件路径截断问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1127)
- [#1131 [共创大赛][Bug] TUI 模式下 `use_skill` 工具无法识别已安装 plugin 的 skill](https://atomgit.com/atomgit_atomcode/atomcode/issues/1131)
- [#1138 [共创大赛][Bug] webui 搜索功能不合理改造优化](https://atomgit.com/atomgit_atomcode/atomcode/issues/1138)
- [#1141 atomcode在windows 10系统中，无法用上下箭头选择菜单项](https://atomgit.com/atomgit_atomcode/atomcode/issues/1141)
- [#1145 atomcode的/cost命令在windows 10系统中后续命令失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1145)
- [#1146 接入商汤的免费ds4f无法调用工具, 测试过cc没问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/1146)
- [#1150 TUI模式下，复制窗口文本，不能保留原有格式](https://atomgit.com/atomgit_atomcode/atomcode/issues/1150)
- [#1151 [共创大赛]-[Feature] 需要支持从环境变量获取apikey](https://atomgit.com/atomgit_atomcode/atomcode/issues/1151)
- [#1152 /desktop 下载的 桌面端跟功能介绍不一致](https://atomgit.com/atomgit_atomcode/atomcode/issues/1152)
- [#1153 relay-client: 3条daemon连接导致响应重复推送到手机端](https://atomgit.com/atomgit_atomcode/atomcode/issues/1153)
- [#1154 【bug】加载会话失败：corrupt presentation anchor — legacy turn boundaries 非严格递增](https://atomgit.com/atomgit_atomcode/atomcode/issues/1154)
- [#1156 [共创大赛][Bug] mac终端，首次启动 二维码有点问题，整个布局也是乱的](https://atomgit.com/atomgit_atomcode/atomcode/issues/1156)
- [#1157 [共创大赛][Bug] 删除.atomcode 目录，执行cargo run 直接输出一点内容然后闪退。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1157)
- [#1158 [共创大赛][Bug] 在登录窗口，调整窗口大小，历史格式内容乱了，而且感觉很卡，resize的时候。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1158)
- [#1160 [共创大赛][Bug] idea 终端，/login 命令不弹二维码](https://atomgit.com/atomgit_atomcode/atomcode/issues/1160)
- [#1161 [共创大赛][Bug] tools的调用后输出正文内容上面要一个空行，不然和tools的内容贴到一起了，没有层级。](https://atomgit.com/atomgit_atomcode/atomcode/issues/1161)
- [#1167 新建会话首个 prompt 报 provider 不可用（AwaitingProvider 无自恢复机制）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1167)
- [#1169 bug：疑似死循环了，一直在Bash同一个任务](https://atomgit.com/atomgit_atomcode/atomcode/issues/1169)
- [#1170 [Bug] TUI 模式切换未同步到 webui（Plan/Build/Auto/AcceptEdits）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1170)
- [#1171 [Bug] TUI 模式切换未同步到 App（Plan/Build/Auto/AcceptEdits）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1171)
- [#1173 [Bug] TUI/webui/App 三端同步缺陷汇总：目录、会话、模式切换未正确同步](https://atomgit.com/atomgit_atomcode/atomcode/issues/1173)
- [#1174 [Bug] webui 发送 prompt 后 TUI 未显示用户消息，只显示回答](https://atomgit.com/atomgit_atomcode/atomcode/issues/1174)
- [#1176 [共创大赛]-[Feature] 会话进行中，支持部分斜杠command](https://atomgit.com/atomgit_atomcode/atomcode/issues/1176)
- [#1177 [共创大赛][Bug] 我不清楚为什么它写着谢谢会跟 sed 干起来](https://atomgit.com/atomgit_atomcode/atomcode/issues/1177)
- [#1178 [Bug] 第三方模型欠费/超限时无错误提示，直接显示"已中断"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1178)
- [#1179 [Bug] 同一目录不同终端窗口无法独立使用不同模型，一个终端切模型影响所有终端](https://atomgit.com/atomgit_atomcode/atomcode/issues/1179)
- [#1181 request_user_input 工具触发率低，需增强 persona 引导文案使模型主动调用](https://atomgit.com/atomgit_atomcode/atomcode/issues/1181)
- [#1182 [共创大赛][Bug] windows 首次启动，二维码无法展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1182)
- [#1184 [共创大赛][Bug] 耗时任务会出现死循环耗尽系统资源atomcode进程强制终止也不会释放](https://atomgit.com/atomgit_atomcode/atomcode/issues/1184)
- [#1185 [Bug] /usage 等斜杠命令的 ANSI 输出混入对话历史，不可读](https://atomgit.com/atomgit_atomcode/atomcode/issues/1185)
- [#1186 [共创大赛] Bug: /cd 在同一路径下创建新会话目录分组，导致 /resume 看不到其他分组会话](https://atomgit.com/atomgit_atomcode/atomcode/issues/1186)
- [#1187 [Feature] /cd 命令提示信息和site里面的文档描述要调整，目前/cd到对应目录是 切换工作目录并开启新建对话](https://atomgit.com/atomgit_atomcode/atomcode/issues/1187)
- [#1189 [Perf] /cd 和 /resume 重配置慢 — MCP eager connect 导致全量重建阻塞数秒](https://atomgit.com/atomgit_atomcode/atomcode/issues/1189)
- [#1190 [Bug] /resume 会话选择器中 Ctrl+D 删除无效果](https://atomgit.com/atomgit_atomcode/atomcode/issues/1190)

## v5.0.0 (2026-07-17)

### 概览

AtomCode 5.0 的第一个版本：统一四种执行模式与审批，只读工具并行执行，新增 /usage 用量面板，Todo 任务面板、插件市场和 /init 全面优化。

### 更新内容

- **Todo 任务面板优化**：按项增量更新任务，每轮核对进行中的任务防止漂移，还有未完成项时自动续跑一次；/todo clear 一键清空。
- **统一执行模式与审批增强**：按 Tab 在四种模式间切换：plan、build、auto（免审批）与 accept edits。
- **只读工具并发执行**：读文件、grep、只读 bash 自动并行，多工具回合更快。
- **/usage 用量面板（替代 /cost）**：当前 5 小时滚动窗口与 CodingPlan 套餐、60 天使用热力图、分模型折线图与用量表格。
- **/plugin 页面优化**：新增插件市场浏览与搜索框，显示安装范围，改为双行列表。
- **/init 优化**：由 Agent 分析仓库，自动生成 AGENTS.md；发现并共享 ~/.agents/skills 与 .agents/skills，技能可在不同 Agent 之间复用。
- **上下文、稳定性与终端兼容**：收紧工具输出上限，避免长会话膨胀；WebUI 断线自动重连，崩溃时增量保存。
- **若干修复**：切换模型后上下文窗口未刷新、/clear 真正新开会话、审批与回合展示优化等。

### Issues

- [#628 memory使用问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/628)
- [#755 [共创大赛][Bug] cd 切换了路径，问他所在路径还是没有变化](https://atomgit.com/atomgit_atomcode/atomcode/issues/755)
- [#794 [共创大赛] 对话压缩摘要prompt注入防护不足](https://atomgit.com/atomgit_atomcode/atomcode/issues/794)
- [#944 [共创大赛][Bug] 在浏览器中点了 “本会话总是允许”后，还是会第二次出来要确认 （Deepseek模型）](https://atomgit.com/atomgit_atomcode/atomcode/issues/944)
- [#955 [P0] MCP 注册表 std::sync::RwLock::write().unwrap() 锁中毒风险](https://atomgit.com/atomgit_atomcode/atomcode/issues/955)
- [#1018 bug：任务的执行耗时显示错误，显示0.0s，并且持续卡住（Read_file、Bash等）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1018)
- [#1036 [Enhancement] VS Code 插件会话列表未按工作目录区分展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1036)
- [#1037 [TUI][Bug] /model 切换模型输入关键字过滤时，输入内容未在输入框显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1037)
- [#1040 [Enhancement] loop 功能未在功能文档中增加相关说明](https://atomgit.com/atomgit_atomcode/atomcode/issues/1040)
- [#1041 [Enhancement] /todo 功能未在功能文档中增加相关说明](https://atomgit.com/atomgit_atomcode/atomcode/issues/1041)
- [#1042 [共创大赛][Bug] 执行到一半webui刷新内容全丢失](https://atomgit.com/atomgit_atomcode/atomcode/issues/1042)
- [#1047 [Bug] App 中出现重复消息显示，过一会儿又恢复正常](https://atomgit.com/atomgit_atomcode/atomcode/issues/1047)
- [#1053 [Bug] Windows 下刚打开时插件更新信息逃逸到了输入框](https://atomgit.com/atomgit_atomcode/atomcode/issues/1053)
- [#1055 [Bug] Windows 和鸿蒙下 /app 指令生成二维码失败（relay-client 未找到）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1055)
- [#1059 [Bug] iOS GitCode App 扫码未连接上 atomcode 时黑屏](https://atomgit.com/atomgit_atomcode/atomcode/issues/1059)
- [#1085 [Bug] App 中连续输入 2 个 prompt，排队中的 prompt 被中断不执行](https://atomgit.com/atomgit_atomcode/atomcode/issues/1085)
- [#1094 SseDecoder:finish_reason 为 stop 等终止原因时不终止,退化的流式响应导致解码循环不结束](https://atomgit.com/atomgit_atomcode/atomcode/issues/1094)
- [#1095 [共创大赛][Bug] 怎么禁止atomcode 执行git命令](https://atomgit.com/atomgit_atomcode/atomcode/issues/1095)
- [#1096 [共创大赛]-添加Skills支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/1096)
- [#1098 /app 使用报错](https://atomgit.com/atomgit_atomcode/atomcode/issues/1098)
- [#1099 [共创大赛][Bug] /cd 回车无法再输入路径，导致用户只能选择](https://atomgit.com/atomgit_atomcode/atomcode/issues/1099)
- [#1100 [共创大赛][Bug] Ctrl+o 输出的详细内容 和 思考内容，没有根据窗口大小来适配](https://atomgit.com/atomgit_atomcode/atomcode/issues/1100)
- [#1101 [共创大赛][Bug] 不能自动触发skill了](https://atomgit.com/atomgit_atomcode/atomcode/issues/1101)
- [#1104 [Bug][Win] TUI 输入框光标无法定位到行尾最后一个字符后面](https://atomgit.com/atomgit_atomcode/atomcode/issues/1104)
- [#1105 [Bug] 取消回合后输入新 prompt，旧任务列表仍然在底部展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1105)
- [#1106 [Bug] Plan mode 下 MCP 查询工具仍弹审批，未细化到工具粒度](https://atomgit.com/atomgit_atomcode/atomcode/issues/1106)
- [#1107 ［Bug］ /usage 页面在 Mac 下文字不可见（\x1b［90m 配色导致）](https://atomgit.com/atomgit_atomcode/atomcode/issues/1107)
- [#1108 [Bug] 插件市场界面 3 个问题：未选中 tab 文字不可见、缺搜索框、描述截断无省略提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1108)
- [#1109 [Bug] 删除插件市场时需手工先卸载插件，应自动卸载并弹确认框](https://atomgit.com/atomgit_atomcode/atomcode/issues/1109)
- [#1110 插件市场顶部 tab "Browse Marketplaces" 展示的是 plugin 而非 marketplace，建议调整名称](https://atomgit.com/atomgit_atomcode/atomcode/issues/1110)
- [#1111 [Bug] 插件详情页未展示 Marketplace 和 Version 字段](https://atomgit.com/atomgit_atomcode/atomcode/issues/1111)

## v4.26.0 (2026-07-09)

### 概览

这一版带来强弱模型协作的子代理委派、/loop 持续循环和 Todo 任务管理，WebUI 大幅增强，上下文压缩也更聪明。

### 更新内容

- **子代理强弱模型委派**：主模型负责编排，按服务商能力自动分档路由（强模型规划、快模型执行），多个子任务可以并行；默认关闭，设置环境变量 ATOMCODE_SUBAGENT=1 开启。
- **/loop 持续循环**：支持自定步调和固定间隔两种模式，Agent 按节奏自动重复推进任务，停止、轮数上限与取消都有完整处理。
- **/app 连接 GitCode APP**：GitCode APP 与 AtomCode 配对后，可以在 GitCode 上连接使用 AtomCode。
- **Todo 任务**：todowrite 工具管理任务清单，每轮把当前清单告诉模型，底栏显示当前任务和进度（N/M），/todo 命令查看清单。
- **WebUI 大幅增强**：斜杠命令全面接入（/undo、/compact、/context、/status、/config、/diff、/cost、/memory、/skills 等）；三档审批模式选择（Build / Plan / Bypass）；跨项目会话侧栏；会话内消息搜索与定位；消息时间标记；只在底部时自动跟随输出，并提供回到底部按钮。
- **上下文与压缩优化**：上下文溢出时自动多级压缩（机械压缩加 LLM 总结），压缩时保留近期工作上下文并限制摘要输入规模，历史压缩对缓存更友好；切换模型后按当前模型的窗口重新计算压缩压力。
- **导出与复制**：/save 把当前对话导出为 Markdown，/copy msg 复制完整回复；/provider 可设置 context_window，并提示 128k / 256k / 512k / 1m 等窗口档位。
- **若干修复**：修复 grep 把大文件整个读进内存、导致低配机器卡死的问题，以及其他体验问题。

### Issues

- [#844 [共创大赛][Bug] atomcode经常出现堆栈缓冲区溢出的问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/844)
- [#917 bug：VSCode插件中，一旦输出"示例（Pandoc）"，输出结果就会断层，无后续内容返回](https://atomgit.com/atomgit_atomcode/atomcode/issues/917)
- [#936 bug： 报错Failed to buffer the request body: length limit exceeded](https://atomgit.com/atomgit_atomcode/atomcode/issues/936)
- [#950 [共创大赛][Bug] vscode 终端运行atomcode，调整终端大小时atomcode界面会异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/950)
- [#970 [共创大赛][Bug] harmonyos ctrl+v无法粘贴图片](https://atomgit.com/atomgit_atomcode/atomcode/issues/970)
- [#978 [Bug] 终端 UI：任务执行完成后转圈动画未清除](https://atomgit.com/atomgit_atomcode/atomcode/issues/978)
- [#979 【功能请求】新增内置 Todo List 待办清单功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/979)
- [#980 [TUI][Bug] 从历史记录翻页回访 prompt 时 $ 前缀丢失，skill 无法调用](https://atomgit.com/atomgit_atomcode/atomcode/issues/980)
- [#983 [共创大赛][Bug] 当前会话的Token上下文剩余量无法正常查看](https://atomgit.com/atomgit_atomcode/atomcode/issues/983)
- [#985 鸿蒙pc无法黏贴图片](https://atomgit.com/atomgit_atomcode/atomcode/issues/985)
- [#987 [共创大赛]webui界面，模型输出时自动滚动增加开关，允许用户自由浏览历史记录](https://atomgit.com/atomgit_atomcode/atomcode/issues/987)
- [#993 [Bug] Windows 路径大小写漂移导致重启后历史对话列表为空（写入归一化但过滤未归一化）](https://atomgit.com/atomgit_atomcode/atomcode/issues/993)
- [#997 [Bug] 在历史对话中续聊必报 HTTP 400 "glm-5.2 is not a multimodal model"，新对话正常](https://atomgit.com/atomgit_atomcode/atomcode/issues/997)
- [#998 bug：输入的提示词和输出的结果被截断 （</script>截断）](https://atomgit.com/atomgit_atomcode/atomcode/issues/998)
- [#1001 [共创大赛][Bug] JetBrains插件输入报错400](https://atomgit.com/atomgit_atomcode/atomcode/issues/1001)
- [#1002 bug：VSCode插件中，排队中的提示词一直没被触发(整个对话结束了都没触发)](https://atomgit.com/atomgit_atomcode/atomcode/issues/1002)
- [#1003 [Bug] /app 扫码连接文案错误："AtomCode App" 应为 "GitCode App"](https://atomgit.com/atomgit_atomcode/atomcode/issues/1003)
- [#1005 [Bug] 手机 App 缺少 "Always Allow" 审批选项，且审批决策后卡片状态未同步](https://atomgit.com/atomgit_atomcode/atomcode/issues/1005)
- [#1010 [共创大赛]-[Feature] tui输入框在触发 bash 模式后，给用户交互提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1010)
- [#1012 bug：从「deepseek-v4-flash」模型切换到「GLM-5.2」模型后报错](https://atomgit.com/atomgit_atomcode/atomcode/issues/1012)
- [#1013 自动升级最新版本后不能使用了，网络有代理？](https://atomgit.com/atomgit_atomcode/atomcode/issues/1013)
- [#1016 [Bug] Android App 上弹了两个相同的审批卡片](https://atomgit.com/atomgit_atomcode/atomcode/issues/1016)
- [#1017 优化：AtomGit Bash的OUT的结果无法输出中文路径，显示问号](https://atomgit.com/atomgit_atomcode/atomcode/issues/1017)
- [#1019 [Bug] GitCode App 扫码连接后会话名称未展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/1019)
- [#1020 [共创大赛][Bug] SKILL脚本调用失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/1020)
- [#1034 [Bug] TUI/WebUI 中发送 prompt，App 显示 2 条相同消息，执行完后变为 1 条](https://atomgit.com/atomgit_atomcode/atomcode/issues/1034)

## v4.25.9 (2026-07-04)

### 概览

这一版让会话自动起名，终端标签页显示会话名和运行状态，一眼就能分清多个窗口。

### 更新内容

- **会话自动命名**：第一轮结束后由 AI 给会话起名，不会覆盖你用 /rename 设的名字，WebUI 同步显示；可在 [ui] ai_session_naming 关闭。
- **标签页状态灯**：终端标签标题显示会话名，并以 🟢 空闲、🟡 运行中、🔴 等待审批标示状态；可在 [ui] terminal_status_glyph 关闭。
- **/compact 不再卡住**：生成压缩摘要最多等 120 秒，超时即结束。
- **若干修复**：Windows 下 /cd 的路径不再带 \\?\ 前缀，/cd 目录列表去重；Git Bash 下的 > nul 自动改写为 /dev/null；Windows 下 WebUI 能正确打开浏览器；WebUI 的输出不再搅乱 TUI 画面；Ctrl+O 展开提示在工具开始时就显示。

### Issues

- [#945 [共创大赛][Bug] 版本显示不统一，如图](https://atomgit.com/atomgit_atomcode/atomcode/issues/945)
- [#966 [共创大赛]-[Feature] cli程序在标题栏添加一个工作状态标记](https://atomgit.com/atomgit_atomcode/atomcode/issues/966)
- [#967 [共创大赛][Bug] win下概率生成nul这个异常文件](https://atomgit.com/atomgit_atomcode/atomcode/issues/967)
- [#969 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/969)
- [#975 [共创大赛][Bug] 疑似 ACP 协议不兼容](https://atomgit.com/atomgit_atomcode/atomcode/issues/975)
- [#976 Windows下WebUI处理prompt时TUI切换目录触发同步快照回放及daemon日志泄漏](https://atomgit.com/atomgit_atomcode/atomcode/issues/976)

## v4.25.8 (2026-07-03)

### 概览

这一版完善了 WebUI 的复制与导出，/status 能看清登录状态，@ 提及支持逐级进入目录，并改进了 Windows 下的 bash 识别。

### 更新内容

- **WebUI 复制与导出**：消息新增复制按钮，可复制整轮内容（含工具调用）；会话可导出为 Markdown 文件；历史图片正常显示，回合进行中被强行关闭也不再丢掉整轮。
- **/status 显示登录状态**：首行显示是否登录及昵称（用户名），登录过期时明确提示运行 /login；去掉 Token 行。
- **@ 提及进入目录**：@ 补全可以逐级进入子目录，选中项自动滚动到可见处；/ 与 @ 菜单的选中颜色统一。
- **Windows bash 识别**：能找到装在非 C 盘的 Git Bash，不再把 WSL 的应用别名当成 bash，并如实告诉模型当前用的是 Git Bash 还是 cmd.exe。
- **VS Code 插件**：支持 @ 引用文件、上下键翻输入历史，界面支持中英文。
- **若干修复**：自动复制代码块默认关闭，开启时也只在回复恰好一个代码块时复制；web_fetch 按页面编码解码，中文网页不再乱码、非 ASCII 页面不再崩溃；模型给出的路径支持 ~；MCP 工具参数显示上限放宽到 450 字；添加插件市场后提示可安装的插件和命令；resume 历史会话的工具名显示正常；回复过程中输入框光标正常显示；Windows 下 WebUI 打开浏览器不再失败。

### Issues

- [#63 [Feature] 支持acp](https://atomgit.com/atomgit_atomcode/atomcode/issues/63)
- [#447 [共创大赛]-[Feature] 支持acp和a2a以及 尝试支持claude code 的plugins市场](https://atomgit.com/atomgit_atomcode/atomcode/issues/447)
- [#811 [共创大赛][feat] 修改TUI 根据系统来制定不同的渲染方案，并设计降级策略，确保在不同的终端更好的交互。](https://atomgit.com/atomgit_atomcode/atomcode/issues/811)
- [#858 【Bug】VSCode 插件未处理 artifact 事件，可能导致代码块内容不展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/858)
- [#868 [共创大赛]-[Feature] ACP 支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/868)
- [#889 [共创大赛]-[Feature] 希望能够增加ACP支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/889)
- [#893 [共创大赛]-[Feature] 优化微信插件消息](https://atomgit.com/atomgit_atomcode/atomcode/issues/893)
- [#902 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/902)
- [#903 [共创大赛][Bug] BYPASS模式，使用 /skill 调用技能，还是会出现审批](https://atomgit.com/atomgit_atomcode/atomcode/issues/903)
- [#905 [共创大赛][Bug] Windows版本，如果用户没有启动浏览器，输入/webui命令，不会自动打开默认浏览器](https://atomgit.com/atomgit_atomcode/atomcode/issues/905)
- [#907 4.25.7 版本无法执行命令，windows环境](https://atomgit.com/atomgit_atomcode/atomcode/issues/907)
- [#908 [共创大赛][Bug] Windows版：会话中断重启后记录丢失（应有2条仅剩1条）](https://atomgit.com/atomgit_atomcode/atomcode/issues/908)
- [#909 [共创大赛]-[Feature] AtomCode for VS Code 增加 “输入历史记录导航（方向键 ↑/↓）” 功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/909)
- [#910 [Bug] /resume 恢复会话后工具名称显示为原始 snake_case 而非 PascalCase](https://atomgit.com/atomgit_atomcode/atomcode/issues/910)
- [#912 长代码块内容被截断/横向滚动失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/912)
- [#915 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/915)
- [#916 在上一个问题回复过程中，输入框中光标不显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/916)
- [#920 [共创大赛][Bug] ATOMCODE_PLAIN=1 模式下 OSC 11 终端探测响应泄漏为 ANSI 乱码](https://atomgit.com/atomgit_atomcode/atomcode/issues/920)
- [#921 [共创大赛][Bug] ATOMCODE_PLAIN=1 模式下自更新 eprintln 抢占启动输出](https://atomgit.com/atomgit_atomcode/atomcode/issues/921)
- [#928 [共创大赛]-[Feature] vscode插件通过@可引用文件夹/文件](https://atomgit.com/atomgit_atomcode/atomcode/issues/928)
- [#931 [共创大赛]-[Feature] 导出atomcode对话为markdown文件](https://atomgit.com/atomgit_atomcode/atomcode/issues/931)
- [#932 [共创大赛]-[Feature] 不要自动复制代码到剪切板](https://atomgit.com/atomgit_atomcode/atomcode/issues/932)
- [#933 bug：服务商返回空响应Provider returned an empty response](https://atomgit.com/atomgit_atomcode/atomcode/issues/933)
- [#934 bug：阅读文件时报错中断任务(no reasoning detected)](https://atomgit.com/atomgit_atomcode/atomcode/issues/934)
- [#935 [共创大赛][feat] webui 对话标题点击可以下来，修改对话标题，导出、删除功能](https://atomgit.com/atomgit_atomcode/atomcode/issues/935)
- [#937 [共创大赛][feat] webui用户发送的消息下面增加复制功能，还有大模型返回内容下面增加复制功能。](https://atomgit.com/atomgit_atomcode/atomcode/issues/937)
- [#940 [Feature] TUI 的 CodeReview 调用时未显示参数信息](https://atomgit.com/atomgit_atomcode/atomcode/issues/940)
- [#946 fix(acp): 内核死亡时 cmd_tx.send 错误被 .ok() 吞掉，客户端收到假 EndTurn](https://atomgit.com/atomgit_atomcode/atomcode/issues/946)
- [#947 refactor: 两个 crate 重复定义 strip_reasoning_filler 函数，应共享实现](https://atomgit.com/atomgit_atomcode/atomcode/issues/947)
- [#948 执行命令为啥一定要强制通过wsl？](https://atomgit.com/atomgit_atomcode/atomcode/issues/948)
- [#949 VS Code插件/命令列表无法滚动查看且高亮状态残留](https://atomgit.com/atomgit_atomcode/atomcode/issues/949)
- [#952 [BadCase] ReadFile 对 ~ 开头路径未展开家目录，被当作相对路径处理](https://atomgit.com/atomgit_atomcode/atomcode/issues/952)
- [#965 /app 命令的说明缺少中文 i18n 翻译](https://atomgit.com/atomgit_atomcode/atomcode/issues/965)

## v4.25.7 (2026-06-30)

### 概览

这一版重点改善了限流和长任务体验：遇到 429 会按套餐窗口自动等待或暂停，sudo 密码可以在界面里输入，/goal 更稳，压缩提示也更统一。

### 更新内容

- **限流自动等待**：遇到 429 时按真实的重置时间决定自动等待后继续，还是暂停并显示倒计时；TUI 和 WebUI 都会显示重置时间，不再当成报错。
- **sudo 密码输入框**：命令需要 sudo 或 ssh 密码时，在 TUI 里弹出隐藏输入框，可用 Ctrl+C 取消，回合结束自动关闭。
- **/goal 更稳**：遇到可恢复的中断会继续推进，新增轮数和时长上限，连续没有进展时停止，不再出现目标结束后又复活。
- **压缩提示统一**：自动和手动压缩用同一种进度提示和分隔标记；底栏始终显示上下文占用百分比。
- **双击 Esc 撤销**：输入框为空时连按两次 Esc 撤销上一轮，第一次会提示再按一次。
- **视觉模型能看图片**：用视觉模型时，read_file 读到的图片会直接交给模型。
- **长输出不再截断**：回复被输出上限截断时自动接着写，大文件改为分段写入。
- **若干修复**：模型把答案放进推理内容时也能正常显示；Windows 下 bash 检测、引号与中文 Python 输出问题修复；粘贴的文本在历史回溯和提交后正确展开；终端被信号结束后恢复正常；todo 更新显示任务标题；web_search 显示结果来源域名；波浪号不再被当成删除线；/login 显示真实套餐名。

### Issues

- [#540 [共创大赛][Bug] 拖拽程序窗口大小，会导致程序闪退](https://atomgit.com/atomgit_atomcode/atomcode/issues/540)
- [#736 [共创大赛][Bug] windows 上面 cmd和powershell 在对话中，用户不能线上滚动，一滚动又被强制回到了底部](https://atomgit.com/atomgit_atomcode/atomcode/issues/736)
- [#819 JetBrains插件需要增加插件主页，方便用户了解使用，支持中英文](https://atomgit.com/atomgit_atomcode/atomcode/issues/819)
- [#825 [WebUI][Bug] 同步模式下路径前的 ~ 指示符丢失](https://atomgit.com/atomgit_atomcode/atomcode/issues/825)
- [#827 [WebUI][Bug] sync 同步异常时 TUI prompt 未同步到 WebUI，且无法终止](https://atomgit.com/atomgit_atomcode/atomcode/issues/827)
- [#843 [共创大赛][Bug] 历史对话复制的内容无法使用](https://atomgit.com/atomgit_atomcode/atomcode/issues/843)
- [#845 [共创大赛][Bug] webui开启同步，切换session对话，TUI应该也要同步切换对话](https://atomgit.com/atomgit_atomcode/atomcode/issues/845)
- [#847 【Bug】JetBrains 插件 代码块（code block）无法正常显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/847)
- [#848 JetBrains插件市场安装AtomCode下载失败且概览未加载](https://atomgit.com/atomgit_atomcode/atomcode/issues/848)
- [#850 [共创大赛][Bug] webui未开启同步的情况，新建对话TUI也会新建，应该不需要](https://atomgit.com/atomgit_atomcode/atomcode/issues/850)
- [#851 [共创大赛][feat] webui字体优化](https://atomgit.com/atomgit_atomcode/atomcode/issues/851)
- [#857 上下文使用进度条 / Context Usage Progress Bar](https://atomgit.com/atomgit_atomcode/atomcode/issues/857)
- [#861 能不能把那个gitbash集成到atomcode里, 现在这种终端兼容性太差了, 空格都识别不了, 而且经常出现cmd/pwsh/PowerShell混用的问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/861)
- [#872 [共创大赛] 上下文超200K后系统失效：5层防御缺口导致不可恢复](https://atomgit.com/atomgit_atomcode/atomcode/issues/872)
- [#884 [共创大赛]-[Feature] Ctrl+C 中断对话后保留已生成的上下文记忆](https://atomgit.com/atomgit_atomcode/atomcode/issues/884)
- [#885 [共创大赛][Bug] Codingplan Pro 中的 Qwen/Qwen3-VL-8B-Instruct 无法正常使用](https://atomgit.com/atomgit_atomcode/atomcode/issues/885)
- [#891 TUI中/skills技能执行内容未在WebUI同步展示](https://atomgit.com/atomgit_atomcode/atomcode/issues/891)
- [#892 [共创大赛][Bug] todo工具并行调用，未展示任务名称](https://atomgit.com/atomgit_atomcode/atomcode/issues/892)

## v4.25.6 (2026-06-25)

### 概览

这一版集中修了 Windows 下的大量问题，改进了自动压缩和 /cd，并新增统一的网络代理设置；WebUI 与 JetBrains 插件也有较多改进。

### 更新内容

- **统一代理设置**：新增 [network.proxy] 配置，可选跟随系统、固定代理或不走代理，覆盖所有对外连接；TUI 里用 /proxy 切换，/status 查看。
- **Windows 体验**：bash 工具不再每次闪出控制台窗口；命令输出按控制台编码正确解码；CRLF 换行和中文 GBK 文件不再让读取、编辑失败；/quit 不再卡住退不出。
- **自动压缩更可靠**：上下文接近上限时像 /compact 一样做摘要，不再只折叠工具结果；超长粘贴不再反复空跑摘要；压缩时显示进度。
- **/cd 更好用**：选择器里打字即过滤最近目录，也可以直接输入路径；切换目录后 /resume 列出的是新项目的会话。
- **编辑容错**：tab 与空格不一致时也能匹配上，不再逼模型改用脚本修改文件。
- **WebUI 改进**：新增欢迎页、技能与 MCP 菜单、会话搜索和按日期分组；新会话立刻出现在侧栏；同步开关刷新后保持；多开实例不再互相顶掉登录。
- **JetBrains 插件**：新增欢迎页和启动引导，支持粘贴或拖拽文件、粘贴图片作为附件，跟随 IDE 主题色。
- **若干修复**：MCP 的 trust/autoApprove 配置生效，「总是允许」对 MCP 持久；/setup 安装的 MCP 写到能被读取的 .mcp.json；流式中途连接重置自动重连并给出可读提示；/login 后不再报认证过期；窗口缩放后不再出现重复输出；会话改名后不再被覆盖；parallel_edit 显示逐文件进度。

### Issues

- [#173 [共创大赛][Bug] permission channel 关闭时静默返回 Deny，导致工具被误拒绝且缺少可观测性](https://atomgit.com/atomgit_atomcode/atomcode/issues/173)
- [#175 [共创大赛][Bug] OpenAI 流式 tool call：`ToolCallStart` 事件可能发送空 name，UI 显示空白工具名](https://atomgit.com/atomgit_atomcode/atomcode/issues/175)
- [#177 [共创大赛][Bug] 文件编辑跟踪依赖工具输出文本格式（“Edited …”），输出措辞变化/本地化会导致跟踪失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/177)
- [#703 Windows下窗口全屏/缩放后会话历史重复，内容错乱表格未对齐](https://atomgit.com/atomgit_atomcode/atomcode/issues/703)
- [#709 [共创大赛][Bug] windows 11、10 PowerShell 放大缩小后，历史记录会多出2条](https://atomgit.com/atomgit_atomcode/atomcode/issues/709)
- [#713 [共创大赛]-[Feature] 非 JSON SSE 数据不应该显示空响应，应区分有数据但非法 和 没数据](https://atomgit.com/atomgit_atomcode/atomcode/issues/713)
- [#714 [共创大赛][Bug] 使用 atomcode -y 偶尔还是需要执行确认](https://atomgit.com/atomgit_atomcode/atomcode/issues/714)
- [#715 JetBrains插件输入栏按钮布局与快捷键说明UI优化建议](https://atomgit.com/atomgit_atomcode/atomcode/issues/715)
- [#716 JetBrains插件背景色需随编辑器主题联动，增加与编辑器的分隔线](https://atomgit.com/atomgit_atomcode/atomcode/issues/716)
- [#718 JetBrains插件未展示会话列表，不支持新建会话](https://atomgit.com/atomgit_atomcode/atomcode/issues/718)
- [#719 JetBrains插件没有打开的会话时设置按钮点击无效](https://atomgit.com/atomgit_atomcode/atomcode/issues/719)
- [#724 JetBrains插件建议支持文件拖拽、@选择文件和/命令](https://atomgit.com/atomgit_atomcode/atomcode/issues/724)
- [#725 [共创大赛][Bug] [错误：stream read error: error decoding response body: error reading a body from connection: unexpected EOF during chunk size line]](https://atomgit.com/atomgit_atomcode/atomcode/issues/725)
- [#727 [共创大赛][Bug] mcp服务权限问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/727)
- [#735 额度耗尽错误被误判为可重试:识别英文/结构化 quota 文案,避免 ~45s 无谓重试](https://atomgit.com/atomgit_atomcode/atomcode/issues/735)
- [#759 JetBrains插件建议支持粘贴截图](https://atomgit.com/atomgit_atomcode/atomcode/issues/759)
- [#760 JetBrains插件快捷键文本提示建议用placeholder展示在输入框内](https://atomgit.com/atomgit_atomcode/atomcode/issues/760)
- [#799 [共创大赛][feat] webui 改造](https://atomgit.com/atomgit_atomcode/atomcode/issues/799)
- [#813 [共创大赛][Bug] 频繁的读不到内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/813)
- [#816 [共创大赛][Bug] webui 同步按钮开启和取消浏览器的sync参数要跟着变化，不然用户刷新一下又开启了](https://atomgit.com/atomgit_atomcode/atomcode/issues/816)
- [#818 # Bug: 多项目目录下先后执行 `/webui`，前一个 Web UI 页面 token 失效](https://atomgit.com/atomgit_atomcode/atomcode/issues/818)
- [#820 [共创大赛][Bug] webui 发送对话，左侧sessions列表不刷新、或者标题不止那是问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/820)
- [#824 [WebUI][Bug] 重命名会话后发送消息，会话名称被重置为默认名称](https://atomgit.com/atomgit_atomcode/atomcode/issues/824)
- [#826 [Bug] TUI 中切换目录未同步到 WebUI（/sync 会话）](https://atomgit.com/atomgit_atomcode/atomcode/issues/826)
- [#828 [共创大赛][Bug] 微信clawbot 调用OpenClaw 调用 atomcode去干活，cmd窗口一直在闪](https://atomgit.com/atomgit_atomcode/atomcode/issues/828)
- [#829 [Bug] /setup 安装 MCP 到 .atomcode/mcp.json 但加载器不识别该路径](https://atomgit.com/atomgit_atomcode/atomcode/issues/829)
- [#859 Windows下TUI执行任务时无法向上翻页查看历史消息，固定在底部且翻动闪烁](https://atomgit.com/atomgit_atomcode/atomcode/issues/859)

## v4.25.5 (2026-06-23)

### 概览

这是一个稳定性修复：坏掉的插件 hook 不再卡住每次提问，模型偶发空回复时自动重试。

### 更新内容

- **坏 hook 不再卡死**：插件 hook 启动失败或没给出原因就退出时，不再被当成拦截，提问和工具调用照常进行。
- **空回复自动重试**：服务偶尔返回完全空的回复时，自动重试几次并给出提示，不再让回合悄悄中断。
- **若干修复**：以管理员权限运行时的提示改为建议以普通权限运行。

### Issues

- [#635 [共创大赛][Bug] Provider returned an empty response (no text, no tool calls). no reason 无回应](https://atomgit.com/atomgit_atomcode/atomcode/issues/635)

## v4.25.4 (2026-06-23)

### 概览

这一版新增会话内代码审查 /review 和持续目标 /goal，推出 JetBrains IDE 插件，并优化了上下文压缩。

### 更新内容

- **/review 代码审查**：在会话中直接审查代码改动，内置各语言的审查规则，标注 diff 行号，按变更文件逐一覆盖。
- **/goal 持续目标**：设定一个目标后，Agent 会跨轮次自动朝它推进，并在每轮评估进展。
- **JetBrains IDE 插件**：提供多标签页聊天、会话状态管理和 diff 查看，与 IDE 界面集成。
- **上下文与压缩优化**：上下文溢出时自动多级压缩（机械压缩加 LLM 总结），历史压缩对缓存更友好。
- **若干修复**：切换模型后上下文窗口未刷新；/clear 真正新开会话；审批与回合展示优化等。

### Issues

- [#619 [共创大赛][Bug] ParallelEditFiles时仅能看到第一个文件名称](https://atomgit.com/atomgit_atomcode/atomcode/issues/619)
- [#633 [Bug] 插件市场 Skill 详情移动端页面留白太多，需优化](https://atomgit.com/atomgit_atomcode/atomcode/issues/633)
- [#686 /skills skill name 过滤应使用子串匹配而非前缀匹配](https://atomgit.com/atomgit_atomcode/atomcode/issues/686)
- [#694 [共创大赛][Bug] 使用GLM-5.2模型时，他无法使用复制的到CLI中的内容。](https://atomgit.com/atomgit_atomcode/atomcode/issues/694)
- [#697 [共创大赛]-[Feature] todo工具优化](https://atomgit.com/atomgit_atomcode/atomcode/issues/697)
- [#698 [共创大赛][Bug] 最近一直Web UI一直提示[错误: [warning] conversation compacted]文字变成红色，但任务继续进行。](https://atomgit.com/atomgit_atomcode/atomcode/issues/698)
- [#699 [共创大赛][Bug]](https://atomgit.com/atomgit_atomcode/atomcode/issues/699)
- [#700 长文本粘贴被截断成多段，显示异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/700)
- [#701 bash命令执行后转义序列未过滤，输入框出现乱码panic](https://atomgit.com/atomgit_atomcode/atomcode/issues/701)
- [#702 [共创大赛][Bug] skill hub 安装命令直接运行会报错](https://atomgit.com/atomgit_atomcode/atomcode/issues/702)
- [#704 邀请页登录授权后重新进入需再次登录，登录态未持久化](https://atomgit.com/atomgit_atomcode/atomcode/issues/704)
- [#705 收款信息手机号输入未做校验，允许输入无效非数字字符](https://atomgit.com/atomgit_atomcode/atomcode/issues/705)
- [#706 强制杀进程后终端残留ANSI乱码](https://atomgit.com/atomgit_atomcode/atomcode/issues/706)
- [#707 WebUI停止按钮无法终止运行中的任务](https://atomgit.com/atomgit_atomcode/atomcode/issues/707)
- [#708 Markdown表格渲染时CJK字符导致表格边框|未对齐](https://atomgit.com/atomgit_atomcode/atomcode/issues/708)

## v4.25.3 (2026-06-20)

### 概览

这是一个小更新：文件写入审批恢复按路径区分，Windows 终端的鼠标操作恢复正常。

### 更新内容

- **写入审批按路径区分**：工作区内的普通文件改动自动放行；工作区外的文件按路径单独记住「总是允许」；敏感文件（如 .env、SSH 密钥）每次都询问。
- **Windows 鼠标恢复原生**：不再改动控制台模式，conhost 与 Windows Terminal 上的滚轮、拖选、复制、右键粘贴都恢复正常。
- **若干修复**：JetBrains 内置终端不再因鼠标移动出现乱码输入。

### Issues

- [#687 README 缺失 /wechat、/review、/goal 等斜杠命令的文档说明](https://atomgit.com/atomgit_atomcode/atomcode/issues/687)
- [#688 [共创大赛][Bug] 《总是》授权无法正确使用，目前《总是》授权后，还需要多次授权](https://atomgit.com/atomgit_atomcode/atomcode/issues/688)
- [#689 # AtomCode 聊天窗口鼠标失灵 Bug 报告](https://atomgit.com/atomgit_atomcode/atomcode/issues/689)
- [#690 鼠标移动后出现乱码](https://atomgit.com/atomgit_atomcode/atomcode/issues/690)
- [#691 [共创大赛][Bug] 更新后power shell 窗口不能上下滚动](https://atomgit.com/atomgit_atomcode/atomcode/issues/691)

## v4.25.2 (2026-06-19)

### 概览

这一版换上了新的 agent 引擎，取消、审批、用量显示更可靠，并修了大量 WebUI 同步方面的问题。

### 更新内容

- **取消即撤回**：按 Esc 取消的回合不再留在上下文里，模型之后不会再提起；卡在连接阶段的回合也能立即取消。
- **/compact 可指定重点**：/compact 后面可以加上重点，摘要会围绕它来写。
- **底栏用量更真实**：每轮显示实际计费的 token 和缓存命中比例，不再把每轮重发的上下文重复累加；token 数以 K/M 显示。
- **读取敏感文件需确认**：读取 SSH 密钥、.env、云凭证等文件前会先请求审批。
- **若干修复**：交互式审批一直等你回应，不再超时自动拒绝；新增 /exit；响应慢时提示「响应较慢」；私有插件市场按登录状态拉取，git 操作不再卡住界面；长时间连接失效后自动恢复；流式超时放宽到 300 秒；web_fetch 支持 Markdown 输出；嵌套目录里的技能可被发现；深色主题下表格边框可见；输入框最高 6 行；/model 切换后旧审批不再重复弹出；WebUI 新建对话后侧栏及时刷新。

### Issues

- [#213 [共创大赛][Bug] 读文件经常出BLOCKED，这究竟是什么意思？](https://atomgit.com/atomgit_atomcode/atomcode/issues/213)
- [#220 [共创大赛][Bug] 总是试图在未授权路径查询代码](https://atomgit.com/atomgit_atomcode/atomcode/issues/220)
- [#495 [共创大赛][Bug] websearch功能不能使用](https://atomgit.com/atomgit_atomcode/atomcode/issues/495)
- [#605 no reasoning removed)](https://atomgit.com/atomgit_atomcode/atomcode/issues/605)
- [#606 bug：长文本复制粘贴不全](https://atomgit.com/atomgit_atomcode/atomcode/issues/606)
- [#610 [共创大赛][Bug] skills只能识别到相对于skills/目录下一级目录下的SKILL.md, 无法识别二级目录下的SKILL.md](https://atomgit.com/atomgit_atomcode/atomcode/issues/610)
- [#614 [共创大赛][Bug] atomcode --help i18n 问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/614)
- [#615 [共创大赛][Bug] cancel之后会覆盖输入框中已有内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/615)
- [#629 [Bug] Skill 翻译描述只支持中文，翻译 README 抛 504 Gateway Time-out](https://atomgit.com/atomgit_atomcode/atomcode/issues/629)
- [#637 [共创大赛][feat] skills hub 发布skill 需要支持 atomgit.com](https://atomgit.com/atomgit_atomcode/atomcode/issues/637)
- [#640 [共创大赛][feat] skill hub 默认排序调整，根据star](https://atomgit.com/atomgit_atomcode/atomcode/issues/640)
- [#641 TUI resume切换会话时界面闪动](https://atomgit.com/atomgit_atomcode/atomcode/issues/641)
- [#642 turn运行中时ESC和Ctrl+C无法取消或终止运行](https://atomgit.com/atomgit_atomcode/atomcode/issues/642)
- [#643 [共创大赛][Bug] WriteFile工具显示异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/643)
- [#644 [共创大赛][Bug] v2引擎缺少工具并行调用时的显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/644)
- [#645 [共创大赛][Bug] v2引擎不支持OpenFile工具](https://atomgit.com/atomgit_atomcode/atomcode/issues/645)
- [#646 [共创大赛][Bug] BYPASS模式下，WriteFile依旧弹出了审批](https://atomgit.com/atomgit_atomcode/atomcode/issues/646)
- [#647 [共创大赛][Bug] 审批确认信息中，SearchReplace工具和mcp调用工具的参数显示错误](https://atomgit.com/atomgit_atomcode/atomcode/issues/647)
- [#648 [共创大赛][Bug] OpenFile工具显示异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/648)
- [#650 [共创大赛][feat] skill_hub 发布支持 test.gitcode.net](https://atomgit.com/atomgit_atomcode/atomcode/issues/650)
- [#651 [共创大赛][Bug] skill hub 定时更新，仓库的 star、download数据](https://atomgit.com/atomgit_atomcode/atomcode/issues/651)
- [#652 [共创大赛][feat] skill hub 控制台skill管理，翻译频率限制，避免用户一直点翻译](https://atomgit.com/atomgit_atomcode/atomcode/issues/652)
- [#653 [共创大赛][Bug] skill hub发布skill没有 home page 数据](https://atomgit.com/atomgit_atomcode/atomcode/issues/653)
- [#654 [共创大赛][Bug] 每次对话结束后下方的token显示异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/654)
- [#655 [共创大赛][Bug] v2引擎无法识别图片，缺少VL预处理](https://atomgit.com/atomgit_atomcode/atomcode/issues/655)
- [#656 [共创大赛][Bug] 使用/model切换模型后，不应该出现黄色warning信息](https://atomgit.com/atomgit_atomcode/atomcode/issues/656)
- [#657 [共创大赛][Bug] /compact功能不可用](https://atomgit.com/atomgit_atomcode/atomcode/issues/657)
- [#658 [共创大赛][Bug] v2 下重试机制/UI 渲染变了](https://atomgit.com/atomgit_atomcode/atomcode/issues/658)
- [#659 [共创大赛][Bug] 切换模型后，询问agent当前模型，回答的仍是上一个的模型](https://atomgit.com/atomgit_atomcode/atomcode/issues/659)
- [#660 WebUI打开后TUI执行过程未同步展示，仅展示结果](https://atomgit.com/atomgit_atomcode/atomcode/issues/660)
- [#661 插件市场简介和README翻译后，英文语言下仍展示中文内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/661)
- [#663 [共创大赛][Bug] EditFile工具参数显示异常，而且diff也不显示了](https://atomgit.com/atomgit_atomcode/atomcode/issues/663)
- [#664 engine v2 provider提示在每次turn完成后重复显示，应仅在provider实际变化时打印](https://atomgit.com/atomgit_atomcode/atomcode/issues/664)
- [#665 bug: /setup 后 bridge respawn 失败导致 atomcode 直接退出](https://atomgit.com/atomgit_atomcode/atomcode/issues/665)
- [#666 [共创大赛][Bug] 终端添加市场源，填写git配置失败，导致终端卡死](https://atomgit.com/atomgit_atomcode/atomcode/issues/666)
- [#667 [v2 engine] 缺少 VL 图片预处理逻辑，图片被直接发送给纯文本模型导致 400 错误](https://atomgit.com/atomgit_atomcode/atomcode/issues/667)
- [#668 Skill Hub 同一仓库地址可创建多个重复 Skill，应做后台限制](https://atomgit.com/atomgit_atomcode/atomcode/issues/668)
- [#670 [共创大赛][feat] skill hub 新增运维工具，支持手动同步，skill的 star和download数](https://atomgit.com/atomgit_atomcode/atomcode/issues/670)
- [#671 [共创大赛][feat] skillhub homepage 数据替换脚本](https://atomgit.com/atomgit_atomcode/atomcode/issues/671)
- [#672 [共创大赛][feat] skill hub 控制台菜单切换支持刷新恢复](https://atomgit.com/atomgit_atomcode/atomcode/issues/672)
- [#673 [共创大赛][Bug] TraceChain工具缺少了参数的显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/673)
- [#674 Token数量展示不友好，大数值建议以K/M单位显示](https://atomgit.com/atomgit_atomcode/atomcode/issues/674)
- [#675 [共创大赛][Bug] v2引擎会导致开源构建直接崩溃，TUI启动后几秒自动退出](https://atomgit.com/atomgit_atomcode/atomcode/issues/675)
- [#677 [共创大赛][Bug] webui 开始使用一个无法使用的模型对话，然后再切换到一个可以用的模型对话，结果无法切换还是使用的上一个模型始终报错](https://atomgit.com/atomgit_atomcode/atomcode/issues/677)
- [#679 /goal help 命令的 Notes 以及 help 文案需要中文 i18n 支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/679)
- [#680 图文一起发送后，文本未立即显示，跑完后才出现](https://atomgit.com/atomgit_atomcode/atomcode/issues/680)
- [#681 [共创大赛][Bug] webui 输出内容回答中，点击新建对话，此时TUI中内容还在输出上一个对话的内容。](https://atomgit.com/atomgit_atomcode/atomcode/issues/681)
- [#682 goal执行过程中Esc/Ctrl+C/goal clear均无法中断](https://atomgit.com/atomgit_atomcode/atomcode/issues/682)
- [#683 取消prompt A后切换模型，旧的pending工具调用重新触发执行](https://atomgit.com/atomgit_atomcode/atomcode/issues/683)
- [#684 [共创大赛][Bug] webui 首次对话完成后，第二次对话，TUI就没有任何输出](https://atomgit.com/atomgit_atomcode/atomcode/issues/684)
- [#685 goal执行时在状态栏常驻显示goal状态，/goal status信息被刷走看不到](https://atomgit.com/atomgit_atomcode/atomcode/issues/685)

## v4.25.1 (2026-06-12)

### 概览

这一版新增 /view 查看文件和微信渠道接入，默认网页搜索改用 Exa，并改进了大目录下的性能与终端渲染。

### 更新内容

- **/view 查看文件**：用 /view <文件路径> 在终端界面里直接查看代码文件。
- **微信渠道接入**：可以用个人微信 ClawBot 与 AtomCode 对话，插件用法见 AtomCode-Channel 仓库。
- **网页搜索默认接入 Exa**：WebSearch 默认使用 Exa 搜索，并保留 web_access 技能兜底。
- **性能与渲染优化**：超大目录下 @ 文件索引更快；修复 DevEco 终端中文整行渲染问题；加固 WebFetch 的 SSRF 防护。
- **若干修复**：以及其他问题修复。

### Issues

- [#243 [共创大赛][Bug] 经常读写某个文件报告没有权限，但是又用BASH命令读到了](https://atomgit.com/atomgit_atomcode/atomcode/issues/243)
- [#542 [共创大赛]-[Feature] 请求给win11增加任务完成后的系统通知](https://atomgit.com/atomgit_atomcode/atomcode/issues/542)
- [#570 [共创大赛][Bug] 为什么在VS Code里一直压缩上下文？在终端里没发现这种情况](https://atomgit.com/atomgit_atomcode/atomcode/issues/570)
- [#571 [共创大赛][Bug] webui tools的调用没有根据宽度来展示，后面会有很大一个空白](https://atomgit.com/atomgit_atomcode/atomcode/issues/571)
- [#595 @符号 新创建的文件@不出来](https://atomgit.com/atomgit_atomcode/atomcode/issues/595)
- [#598 [共创大赛] web_fetch SSRF防护存在TOCTOU竞态窗口和IPv4映射绕过](https://atomgit.com/atomgit_atomcode/atomcode/issues/598)
- [#604 [共创大赛]-[Feature] 弹出来的让人工选择项A,Y,N 能否给个默认值？然后让按Enter可以继续](https://atomgit.com/atomgit_atomcode/atomcode/issues/604)
- [#608 deepseek-v4-flash 模型频繁出现 (no reasoning recorded) 占位符，导致对话卡顿/中断](https://atomgit.com/atomgit_atomcode/atomcode/issues/608)
- [#609 [共创大赛][Bug] 经常提示(no reasoning detected)后中断执行](https://atomgit.com/atomgit_atomcode/atomcode/issues/609)
- [#611 [Bug] 用户昵称展示长度未限制，登录与修改资料后展示不一致](https://atomgit.com/atomgit_atomcode/atomcode/issues/611)
- [#616 [共创大赛][Bug] PLAN模型，直接去写代码了](https://atomgit.com/atomgit_atomcode/atomcode/issues/616)
- [#617 [共创大赛][Bug] 使用 MCP cpu占用率100%，任务完成后也持续占用](https://atomgit.com/atomgit_atomcode/atomcode/issues/617)
- [#618 [共创大赛][Bug] Always提权无效](https://atomgit.com/atomgit_atomcode/atomcode/issues/618)
- [#621 [Bug] 发布 skill 到 marketplace 时 source.path 指向了 SKILL.md 文件而非目录](https://atomgit.com/atomgit_atomcode/atomcode/issues/621)
- [#622 [Windows] webui切换工作目录带 `\\?\` 前缀导致会话分组 hash 不同步，WebUI 与 TUI 之间无法同步会话记录](https://atomgit.com/atomgit_atomcode/atomcode/issues/622)
- [#624 [Bug] 安装 wechat channel 插件后 slash 命令 /wechat 未加载](https://atomgit.com/atomgit_atomcode/atomcode/issues/624)
- [#625 [共创大赛][Bug] 大小窗口问题，小窗口渲染丢失了内容，大窗口展示的内容完整](https://atomgit.com/atomgit_atomcode/atomcode/issues/625)
- [#626 [Bug] WebUI 提交 prompt 后无任何返回，但 TUI 有正常返回](https://atomgit.com/atomgit_atomcode/atomcode/issues/626)
- [#627 [Feature] [共创大赛] TUI样式优化](https://atomgit.com/atomgit_atomcode/atomcode/issues/627)
- [#630 [Bug] /api/admin/skills 查询过滤结果不准确，包含不相关条目](https://atomgit.com/atomgit_atomcode/atomcode/issues/630)
- [#631 [Optimization] 用户昵称展示长度过长，UI 显示不协调](https://atomgit.com/atomgit_atomcode/atomcode/issues/631)

## v4.25.0 (2026-06-06)

### 概览

这一版新增 ! 直接执行命令和 DeepSeek V4 推理强度控制，简化了审批逻辑，并提升了 WebFetch 与 WebUI 的体验。

### 更新内容

- **! 直接执行命令**：输入 ! 加命令即可直接执行，比如 !git status，输出会进入模型的上下文。
- **DeepSeek V4 推理强度**：用 /effort 在 high 和 max 两档之间选择推理强度。
- **审批逻辑简化**：审批规则更简单，说明见官网的审批文档。
- **WebFetch 更快**：去掉 max_chars 限制，取回 HTML 后转换成 Markdown。
- **WebUI 增强**：在网页中切换工作目录、模型与推理强度更顺畅。
- **若干修复**：以及其他问题修复。

### Issues

- [#152 [共创大赛][Bug] 以Administrator运行缺少安全提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/152)
- [#222 [共创大赛][Bug] 往符号连接写好像有问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/222)
- [#325 [共创大赛][Bug] window11下 powershell 终端中打开 atomcode 输入中文有乱码](https://atomgit.com/atomgit_atomcode/atomcode/issues/325)
- [#364 [共创大赛][Bug] AtomCode在WSL2 Ubuntu环境下不可用](https://atomgit.com/atomgit_atomcode/atomcode/issues/364)
- [#489 【Feature】MCP 工具调用审批弹窗需展示完整入参信息](https://atomgit.com/atomgit_atomcode/atomcode/issues/489)
- [#530 [共创大赛][Bug] 在执行bash等命令时，下面的输入框在不停地闪烁](https://atomgit.com/atomgit_atomcode/atomcode/issues/530)
- [#561 [Bug] Sync 模式下 TUI 和 WebUI 不在同一会话，三端历史互相独立、刷新后丢失 sync 对话](https://atomgit.com/atomgit_atomcode/atomcode/issues/561)
- [#572 [共创大赛][Bug] webui 信息流顺序和 TUI 不一致，不正确。](https://atomgit.com/atomgit_atomcode/atomcode/issues/572)
- [#573 [共创大赛][Bug] webui 模型选择下拉框，会溢出屏幕](https://atomgit.com/atomgit_atomcode/atomcode/issues/573)
- [#574 [共创大赛][Bug] 卸载插件后，终端会卡死无法输入](https://atomgit.com/atomgit_atomcode/atomcode/issues/574)
- [#575 [共创大赛][Bug] upgrade命令异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/575)
- [#576 [共创大赛][Bug] /skills命令显示后，删掉下面会有文字残留](https://atomgit.com/atomgit_atomcode/atomcode/issues/576)
- [#581 [Feature] MCP 工具调用展示样式优化 + 审批提示样式优化](https://atomgit.com/atomgit_atomcode/atomcode/issues/581)
- [#583 [Bug] /webui --host 后终端输出的"访问地址"缺少 sync=1，且浏览器打开的 URL 丢失 token](https://atomgit.com/atomgit_atomcode/atomcode/issues/583)
- [#585 [Enhancement] WebUI 工具调用展示格式对齐 TUI：点号分隔 + key:value 参数](https://atomgit.com/atomgit_atomcode/atomcode/issues/585)
- [#588 atomecode打开窗口在会话中不能调整大小，只要改变大小，界面布局就会乱](https://atomgit.com/atomgit_atomcode/atomcode/issues/588)

## v4.24.2 (2026-06-03)

### 概览

这一版新增 /undo 回退对话，WebUI 与 TUI 同步更紧密，并修复了几处导致缓存命中率周期性下降的问题。

### 更新内容

- **/undo 回退对话**：把对话记忆退回到之前的某条提问，之后的内容不再进入上下文。
- **WebUI 与 TUI 同步**：两边切换模型实时互通；/webui 直接打开 TUI 当前会话；同步模式下 TUI 审批生效，同一回合的第二个工具不再被秒拒。
- **恢复会话更完整**：恢复对话时还原每轮之间的分隔线和 token、工具统计。
- **缓存更稳定**：会话级系统提示固定不变，Plan 模式提示和压缩摘要移出系统提示，旧的读文件结果不再变动，前缀缓存不再周期性失效。
- **图片路径识别**：手敲或在 Windows 上粘贴的本地图片路径，发送时会作为图片附件。
- **若干修复**：限流重试按网关给出的冷却时间等待；WebUI 实时输出不再串到其他会话、完成后不再残留审批卡片、默认端口改为 13457 避免与 VSCode 冲突；Windows 系统目录受敏感路径保护，Windows 路径与多行内容不再被误转义；显式指定 .atomcode、.claude 等目录时可以搜到文件；CodingPlan 不再误报模型列表漂移。

### Issues

- [#534 安装 skill/plugin 时未提示安装到用户全局位置还是项目目录位置](https://atomgit.com/atomgit_atomcode/atomcode/issues/534)
- [#563 [共创大赛][Bug] 恢复对话之后，模型最终输出和用户输入之间没有间隔，token统计和tool调用统计间隔丢失](https://atomgit.com/atomgit_atomcode/atomcode/issues/563)
- [#564 关于/undo的使用问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/564)
- [#565 修复 referral install_completed 客户端上报可靠性问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/565)
- [#568 [Bug] WebUI 请求 TUI 审批时，第二次审批自动 deny（response_rx 未按 call_id 区分）](https://atomgit.com/atomgit_atomcode/atomcode/issues/568)

## v4.24.1 (2026-06-03)

### 概览

这一版推出全新的 WebUI 本地界面，与终端共享同一会话实时互通；同时新增 $ 技能菜单，并简化了 /provider 添加流程。

### 更新内容

- **全新 WebUI 本地界面**：/webui 在进程内启动 Web 服务并自动打开浏览器，支持流式聊天、工具执行展示、权限审批、会话侧栏和切换工作目录；终端与网页使用同一个会话、实时互通，也支持远程访问。
- **$ 技能菜单**：在行首输入 $ 列出并过滤技能，Tab 补全，输入 $名称 加参数直接调用。
- **/provider 添加更简单**：自动识别粘贴的 curl、JSON、TOML 内容，优先填写 Base URL，类型自动预填。
- **Bash 增强**：支持在后台运行长任务（run_in_background），执行破坏性命令前给出拦截提示。
- **若干修复**：以及其他问题修复。

### Issues

- [#513 [共创大赛]-[Feature] 建议curl命令下载时不体现版本号](https://atomgit.com/atomgit_atomcode/atomcode/issues/513)
- [#523 【Feature】webui页面支持](https://atomgit.com/atomgit_atomcode/atomcode/issues/523)
- [#541 [共创大赛][Bug] 现在atomcode如何 设置不审批？回复没有 atomcode --dangerously-skip-permissions 或者 atomcode -y](https://atomgit.com/atomgit_atomcode/atomcode/issues/541)
- [#544 [共创大赛][Bug] skills hub 缺少 atomcode provider](https://atomgit.com/atomgit_atomcode/atomcode/issues/544)
- [#547 [共创大赛][Bug] [错误：auto-update: auto-update of marketplace atomcode-plugins-official failed: spawn git pull]](https://atomgit.com/atomgit_atomcode/atomcode/issues/547)
- [#548 [共创大赛][Bug] 鸿蒙系统启动报错 错误: auto-install: auto-install of marketplace https://atomgit.com/atomgit_atomcode/atomcode-plugins-official.git failed: clone https://atomgit.com/atomgit_atomcode/atomcode-plugin](https://atomgit.com/atomgit_atomcode/atomcode/issues/548)
- [#549 [Bug] webui 执行过程中输入框被禁用，用户无法键入](https://atomgit.com/atomgit_atomcode/atomcode/issues/549)
- [#551 [Enhancement] 编辑模型对话框增加 context_window 上下文大小配置](https://atomgit.com/atomgit_atomcode/atomcode/issues/551)
- [#552 [Bug] 编辑模型时，模型名称字段无法修改](https://atomgit.com/atomgit_atomcode/atomcode/issues/552)
- [#553 [Bug] 新建模型时名称重复直接覆盖原有配置，无提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/553)
- [#555 [Bug] 移动端页面设置菜单部分被遮挡](https://atomgit.com/atomgit_atomcode/atomcode/issues/555)
- [#557 [Doc] 文档和 Ask 中增加虚拟组网（手机端访问 WebUI）相关指引](https://atomgit.com/atomgit_atomcode/atomcode/issues/557)
- [#558 [Bug] WebUI 上传文件只能选择当前目录层级下的文件](https://atomgit.com/atomgit_atomcode/atomcode/issues/558)
- [#559 [Bug] 虚拟组网后手机端 WebUI 会话消息需手动刷新才能同步（无实时推送）](https://atomgit.com/atomgit_atomcode/atomcode/issues/559)
- [#562 [共创大赛][Bug] bash调用playwright会阻塞主会话，直到用户主动按ESC取消](https://atomgit.com/atomgit_atomcode/atomcode/issues/562)

## v4.24.0 (2026-06-01)

### 概览

这一版重点是插件：新增交互式 /plugin 管理器和官方插件市场，同时加入跳过权限确认的 -y 选项，并大幅提高提示词缓存命中率。

### 更新内容

- **交互式插件管理器**：直接输入 /plugin 打开管理界面，浏览插件市场、一键安装或卸载，不必再记 name@marketplace；也可以只用插件名安装、卸载。
- **官方插件市场**：官方市场成为默认来源，启动时自动同步市场并安装新增插件；支持 git 子目录形式的插件来源。
- **跳过权限确认**：新增 --dangerously-skip-permissions（简写 -y），开启后底栏显示红色 BYPASS 标记。
- **缓存命中率提升**：系统提示词在不同次启动间保持一致，压缩不再无谓触发，缓存命中率从约 79% 提到约 96%。
- **支持 AGENTS.md**：项目里的 AGENTS.md 会被当作项目说明读取；新增 /guide 查询使用方法；新增可配置的 hooks（含 webhook）。
- **若干修复**：出错的轮次显示「已中断」而非成功横幅；流式输出时输入框不再闪动；粘贴含 Tab 缩进的文本光标不再错位；粘贴时去掉 shell 提示符；Windows 上不再引导模型写 bash 语法；鸿蒙系统自动升级取对应的安装包；CodingPlan 月度额度耗尽时提示正确；UserPromptSubmit hook 失败不再阻断对话。

### Issues

- [#26 [Feature] 面向编程小白的入门引导建议](https://atomgit.com/atomgit_atomcode/atomcode/issues/26)
- [#109 [Feature] 希望支持hook机制](https://atomgit.com/atomgit_atomcode/atomcode/issues/109)
- [#208 [共创大赛]-[Feature] 支持 AGENTS.md 标准](https://atomgit.com/atomgit_atomcode/atomcode/issues/208)
- [#286 插件包安装的skill在建议 superpower:brainstrorming 冒号前后都支持自动筛选并tab补全，方便快速定位到对应的skill](https://atomgit.com/atomgit_atomcode/atomcode/issues/286)
- [#326 [共创大赛]-[Feature] 从 Claude Code 已安装的插件中加载 skills/commands，避免重复安装](https://atomgit.com/atomgit_atomcode/atomcode/issues/326)
- [#440 [共创大赛][Bug] 已经取消的prompt，再下个prompt对话时仍然执行并返回了结果](https://atomgit.com/atomgit_atomcode/atomcode/issues/440)
- [#456 [共创大赛][Bug] 工具调用详细描述和resume提示线颜色与正文一样产生视觉混淆](https://atomgit.com/atomgit_atomcode/atomcode/issues/456)
- [#467 [共创大赛][Bug] skills name包含大写字母时抛错误提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/467)
- [#468 [共创大赛][Bug] 已经安装的 plugin 提示存在问题，应该告诉用户已经安装了，如果需要重新安装使用什么命令先卸载，在重新执行什么命令安装](https://atomgit.com/atomgit_atomcode/atomcode/issues/468)
- [#471 [共创大赛][Bug] ParallelEditFiles 审批的时候，没有展示细节，不知道 ParallelEditFiles 需要干啥](https://atomgit.com/atomgit_atomcode/atomcode/issues/471)
- [#472 [共创大赛][Bug] ParallelEditFiles 是 AutoApprove，而 edit_file 是 RequireApprovalAlways](https://atomgit.com/atomgit_atomcode/atomcode/issues/472)
- [#478 [共创大赛]-[Feature] vscode插件能否增加选中文字添加到对话中这个功能点？](https://atomgit.com/atomgit_atomcode/atomcode/issues/478)
- [#501 [共创大赛][Bug] 鸿蒙版本每次自动升级后，都无法运行](https://atomgit.com/atomgit_atomcode/atomcode/issues/501)
- [#504 [共创大赛][Bug] 在windows上模型生成多行命令的情况都会调用失败，经历几次尝试最终都会变成使用临时文件传递参数或调用命令](https://atomgit.com/atomgit_atomcode/atomcode/issues/504)
- [#507 [共创大赛][Bug] 当◐ Running Grep… · 320.4s 时 esc 无法取消](https://atomgit.com/atomgit_atomcode/atomcode/issues/507)
- [#509 [共创大赛]-[Feature] 请求添加类似cc的--dangerously-skip-permissions, gemini cli的 --yolo 启动参数来让cli全自动默认允许通过审批任何权限相关工具/命令](https://atomgit.com/atomgit_atomcode/atomcode/issues/509)
- [#520 怎么总是会操作一些不属于当前项目，也不属于他自己的目录？](https://atomgit.com/atomgit_atomcode/atomcode/issues/520)
- [#521 [共创大赛]-[Feature] 增加atomcode官方插件市场和优化plugin命令](https://atomgit.com/atomgit_atomcode/atomcode/issues/521)
- [#522 [共创大赛][bug] marketplace 始终没有更新，启动时自动 git pull 同步 marketplace](https://atomgit.com/atomgit_atomcode/atomcode/issues/522)
- [#524 [共创大赛][Bug] /plugin 在 marketplace 安装成功，实际/skills 中没有](https://atomgit.com/atomgit_atomcode/atomcode/issues/524)
- [#525 [共创大赛][Bug] /plugin 已安装里面 -> 卸载插件 提示卸载成功了，但是 /skills 里面还能看到](https://atomgit.com/atomgit_atomcode/atomcode/issues/525)
- [#527 [共创大赛][Bug] /plugin 在 “浏览并安装” 里面选择插件回车安装，会卡住，此时没有任何交互，卡了很久安装成功了才有提示，优化一下交互，中间可能会去clone 仓库下来，会比较慢](https://atomgit.com/atomgit_atomcode/atomcode/issues/527)
- [#528 [共创大赛]-[Feature] 优化粘贴代码后光标的位置](https://atomgit.com/atomgit_atomcode/atomcode/issues/528)
- [#532 [共创大赛][Bug] 优化一个 /plugin install 安装问题， 目前按照 /plugin install control-ui-e2e@atomcode，后面还需要@对应 marketplace 这样很不方便，直接根据名字去安装即可。](https://atomgit.com/atomgit_atomcode/atomcode/issues/532)
- [#533 [共创大赛][Bug] /plugin uninstall control-ui-e2e 卸载一个不存在的 plugin 时，提示不够友好。](https://atomgit.com/atomgit_atomcode/atomcode/issues/533)
- [#535 [Enhancement] --dangerously-skip-permissions 提示文案优化：badge 红色+BYpass、banner 参考 CC 详细警告](https://atomgit.com/atomgit_atomcode/atomcode/issues/535)
- [#536 [共创大赛][feat] atomcode 官网新增 插件菜单和链接](https://atomgit.com/atomgit_atomcode/atomcode/issues/536)
- [#537 [共创大赛][feat] 文档更新 --dangerously-skip-permissions 和 -y 说明](https://atomgit.com/atomgit_atomcode/atomcode/issues/537)
- [#538 [Bug] atomcode 启动没有触发更新市场和插件](https://atomgit.com/atomgit_atomcode/atomcode/issues/538)

## v4.23.3 (2026-05-28)

### 概览

这是一个修复更新，重点改善 Windows 终端的显示与中文输出，以及思考型模型在长回合中的上下文占用。

### 更新内容

- **Windows 终端改进**：修复 PowerShell 7 等环境下中文字符重复和输入框闪烁；bash 输出的中文不再乱码。
- **长回合不再撑爆上下文**：压缩时按 token 量保留最近内容，思考内容很多的模型不会因此超出上下文窗口。
- **CodingPlan 用量提示**：本月额度用完时只显示一行"本月用量已耗尽，等 N 天后再使用"，/status 与 /login 的时长显示一致。
- **若干修复**：斜杠命令进入输入历史，可用上键找回；按 Ctrl+C 取消时网络搜索能立即停止；路径末尾多出的 {} 会自动去掉；1M 上下文窗口显示为 1m；Markdown 表格边框和宽度计算更准确；uninstall 时不再先触发自动更新。

### Issues

- [#476 [共创大赛][Bug] autocode 使用微信扫描登录后运行/codingplan 失败](https://atomgit.com/atomgit_atomcode/atomcode/issues/476)
- [#493 atomcode uninstall卸载触发更新](https://atomgit.com/atomgit_atomcode/atomcode/issues/493)
- [#500 【Feature】支持npm和brew安装](https://atomgit.com/atomgit_atomcode/atomcode/issues/500)

## v4.23.2 (2026-05-28)

### 概览

这一版主要改善终端界面：历史内容进入终端原生的回滚区，鼠标滚轮、选中和复制交还给终端；同时修复了大量 Windows 显示问题，破坏性命令始终需要审批。

### 更新内容

- **终端原生滚动与复制**：不再占用鼠标，可以直接用滚轮翻看历史、用终端自己的方式选中和复制。
- **Windows 显示修复**：修复中文环境下字符重复、错位和菜单导航卡顿等问题，宽字符和表情的宽度计算更准确。
- **破坏性操作始终审批**：rm -rf、强制推送等危险命令和修改 .env、密钥等敏感文件，不会因为本会话已允许而跳过审批。
- **npm 安装**：新增通过 npm 安装 AtomCode 的方式，支持鸿蒙系统。
- **启动更快**：插件与技能市场的初始化放到后台，输入框更早可用，装好的技能无需重启即可出现。
- **兼容更多模型**：识别 Qwen3 等模型以文本形式输出的工具调用，不再当作普通文字显示。
- **CodingPlan 用量更清楚**：/codingplan status 按时间窗口显示用量，本月额度用完时明确提示。
- **若干修复**：压缩后 /resume 的会话仍从原始问题开始；读取大文件更省内存；取消或超时时一并结束 bash 的子进程；Windows 路径中的 \t 等不再被误读成转义字符；/setup 完成后自动刷新技能，/plugin 新增 reload；表格中的代码和 \| 正确拆分；两个令牌都过期时不再启动崩溃。

### Issues

- [#424 为什么不能上划,进行到哪一步,就只能看当前这一屏幕的内容,上面的就看不到了](https://atomgit.com/atomgit_atomcode/atomcode/issues/424)
- [#451 [共创大赛][Bug] 使用setup生成的skill，无法正常修改](https://atomgit.com/atomgit_atomcode/atomcode/issues/451)
- [#460 会话历史只能查看到终端高度的内容，无法滚动查看到之前的内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/460)
- [#461 工具执行结果中 `└` 树形连接符出现在折行文本行首，导致渲染异常](https://atomgit.com/atomgit_atomcode/atomcode/issues/461)
- [#462 [共创大赛][Bug] 使用 /setup 安装的skills，没有重新加载skills，导致安装的skills无法使用，也没有提示](https://atomgit.com/atomgit_atomcode/atomcode/issues/462)
- [#464 [共创大赛][Bug] /plugin 命令后面没有 reload 提示，和i18n处理](https://atomgit.com/atomgit_atomcode/atomcode/issues/464)
- [#466 [共创大赛][Bug] windows下 Waiting for approval 展示不正常，输入Y后上一个的 Waiting for approval 还存在](https://atomgit.com/atomgit_atomcode/atomcode/issues/466)
- [#474 【Feature】TUI改版](https://atomgit.com/atomgit_atomcode/atomcode/issues/474)
- [#480 【冒烟测试】Step 7 search_replace 步骤标题重复显示，审批后变为一个](https://atomgit.com/atomgit_atomcode/atomcode/issues/480)
- [#481 【冒烟测试】小窗口下 WriteFile 文字显示错位断裂](https://atomgit.com/atomgit_atomcode/atomcode/issues/481)
- [#485 【Bug】小窗口下执行 /help 指令，文案重叠](https://atomgit.com/atomgit_atomcode/atomcode/issues/485)
- [#486 Ctrl+O 详细模式展示存在重复行及 ANSI 序列泄漏问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/486)
- [#488 【Bug】并行 bash 调用计数与显示数量不一致：「Running N calls in parallel」N 值与实际列出的调用数不匹配](https://atomgit.com/atomgit_atomcode/atomcode/issues/488)

## v4.23.1 (2026-05-24)

### 概览

这是一个修复更新：审批提示更清楚可靠，读取工作区外文件需要确认，并修复 bash 偶发长时间卡住的问题。

### 更新内容

- **审批提示改进**：提示里显示替换详情，窄窗口下自动换行确保 Y/A/N 可见；确认后输入框不再消失；等待审批时 spinner 显示"等待审批"而不是一直计时。
- **更严的权限**：始终需要审批的操作不再被本会话的授权绕过；在工作区外搜索、诊断、列符号也需要确认。
- **修复 bash 卡死**：执行前后的工作区快照加了超时，不会再拖住命令数分钟。
- **ATOMCODE_HOME 语义统一**：设置 ATOMCODE_HOME 后直接用作配置目录，不再多加一层 .atomcode。
- **若干修复**：Tab 在输入框有文字时也能切换模式；令牌过期时自动刷新重试一次，静默刷新不再往输入框写字；扫码步骤按回车可在浏览器打开链接；无界面模式下思考内容不再逐字换行；~ 开头的路径正确解析；新增 Linux ARM64 自动升级。

### Issues

- [#351 [共创大赛][Bug] 从Jebtbrain IDEA中进入以后 随机乱码](https://atomgit.com/atomgit_atomcode/atomcode/issues/351)
- [#400 [共创大赛][Bug]atomcode的会话内容和iterm中git log日志内容混在一起](https://atomgit.com/atomgit_atomcode/atomcode/issues/400)
- [#446 [共创大赛][Bug] 等待审核 命令超长没有换行，导致审核指令看不到了](https://atomgit.com/atomgit_atomcode/atomcode/issues/446)
- [#448 【Bug】查询终端背景色超时污染了输入缓冲区](https://atomgit.com/atomgit_atomcode/atomcode/issues/448)
- [#450 [共创大赛][Bug] 工具调用的权限决定阶段出现语义丢失问题，RequireApproval覆盖了RequireApprovalAlways](https://atomgit.com/atomgit_atomcode/atomcode/issues/450)
- [#453 [共创大赛][Bug] 审批后输入框消失，resize 后恢复](https://atomgit.com/atomgit_atomcode/atomcode/issues/453)
- [#454 [共创大赛][Bug] 待审批一行就够，换行了](https://atomgit.com/atomgit_atomcode/atomcode/issues/454)
- [#455 [共创大赛][Bug] 待审批输入 Y 后，输入框没了](https://atomgit.com/atomgit_atomcode/atomcode/issues/455)
- [#457 【Bug】审批过后，之前等待审批的行占位还在](https://atomgit.com/atomgit_atomcode/atomcode/issues/457)
- [#458 【Bug】SearchReplace等待审批时，无法知道替换内容，审批过后才知道](https://atomgit.com/atomgit_atomcode/atomcode/issues/458)

## v4.23.0 (2026-05-21)

### 概览

这一版重做了首次启动：微信扫码登录、自动领取 CodingPlan，一页完成；同时新增 /setup 项目配置推荐、浅色/深色主题与代码块语法高亮。

### 更新内容

- **扫码快速上手**：首次启动直接显示二维码，手机微信扫码后自动检测完成、保存登录并领取 CodingPlan，随后进入界面。
- **/setup 推荐配置**：分析当前项目，推荐合适的技能、MCP、hooks 等并一键安装；也可在命令行运行 atomcode setup。
- **浅色/深色主题**：自动识别终端背景色切换配色，浅色下对比度更高；代码块按语言做语法高亮。
- **默认技能市场**：首次启动自动安装官方技能市场，升级后自动更新已安装的市场。
- **打开文件预览**：新增 open_file 工具，按系统用默认程序打开生成的网页、PDF、图片；在 SSH 或无界面环境下会明确说明打不开。
- **/keys 快捷键说明**：列出所有键盘快捷键，并标注哪些换行组合在你的终端里可能不可用；多行输入时上下键先在行间移动，再翻历史。
- **更安全的 git 命令**：强制推送、改写历史、交互式 rebase、强制切换或删除分支、跳过 hooks 等操作需要审批。
- **若干修复**：并行调用同名文件时审批提示能区分；已在本会话自动允许的工具不再重复弹审批；上游报错显示更清楚（429 简化为一行）；请求总超时放宽到 30 分钟；Ghostty 支持完成通知；VS Code 扩展支持多标签页会话、批量删除会话和工作区文件选择。

### Issues

- [#405 [共创大赛]-[Feature] 是否可以添加色彩支持，提升视觉交互体验](https://atomgit.com/atomgit_atomcode/atomcode/issues/405)
- [#423 【Feature】错误上报细分](https://atomgit.com/atomgit_atomcode/atomcode/issues/423)
- [#425 [共创大赛][Bug] 快速安装中的命令未按平台分别提供复制命令按钮](https://atomgit.com/atomgit_atomcode/atomcode/issues/425)
- [#426 [共创大赛]-[Feature] vs code插件中的会话列表，建议支持多选删除](https://atomgit.com/atomgit_atomcode/atomcode/issues/426)
- [#429 [共创大赛][Bug] ATOMCODE_HOME 设置后 Skills 运行异常 现象](https://atomgit.com/atomgit_atomcode/atomcode/issues/429)
- [#432 [共创大赛][Bug] API error (429 Too Many Requests)](https://atomgit.com/atomgit_atomcode/atomcode/issues/432)
- [#437 [共创大赛][Bug] 优化Tools并行调用展示问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/437)
- [#439 [共创大赛][Bug] tools并行调用，用户审批不知道是审批哪一项](https://atomgit.com/atomgit_atomcode/atomcode/issues/439)
- [#441 [共创大赛][Bug] 修复 /setup 安装后，没有刷新 skills](https://atomgit.com/atomgit_atomcode/atomcode/issues/441)
- [#443 [共创大赛][Bug] /setup 支持国际化i18n](https://atomgit.com/atomgit_atomcode/atomcode/issues/443)
- [#444 [共创大赛][feat] /setup 交互优化不再需要 /recommend 来触发](https://atomgit.com/atomgit_atomcode/atomcode/issues/444)
- [#445 [共创大赛][bug] 修复/setup 设置 ATOMCODE_HOME 无法运行问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/445)

## v4.22.3 (2026-05-18)

### 概览

这一版新增后台会话命令，官网全新升级，并修复了几处影响使用的问题。

### 更新内容

- **后台会话**：新增 /bg 系列命令，可以把会话放到后台运行、列出后台会话并恢复。
- **官网全新升级**：官网 atomcode.atomgit.com 全新改版。
- **若干修复**：修复 /codingplan 401 错误；修复 Windows 下 Ctrl+C 无法复制选中内容；修复 WebFetch 解析错误；修复 cd 自动切换目录的问题。

### Issues

- [#267 用户能成功要求atomcode删除系统skill目录下的文件，没做权限控制？](https://atomgit.com/atomgit_atomcode/atomcode/issues/267)
- [#376 [共创大赛][Bug] Linux下登录链接](https://atomgit.com/atomgit_atomcode/atomcode/issues/376)
- [#394 [共创大赛][Bug] 在全局路径:~/.atomcode/skills/下的SKILL在TUI下无法发现](https://atomgit.com/atomgit_atomcode/atomcode/issues/394)
- [#396 [共创大赛][Bug] 通过/plugin安装karpathy-skills无法使用](https://atomgit.com/atomgit_atomcode/atomcode/issues/396)
- [#403 [共创大赛][feat] 优化 /login 二维码太大，连接太长问题](https://atomgit.com/atomgit_atomcode/atomcode/issues/403)
- [#414 [共创大赛][Bug] /bg 命令，中途需要确认的会话，切后台后，重新恢复，没展示之前的prompt和输出内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/414)
- [#415 [共创大赛][Bug] /bg bash命令申请情况，/bg 回来，内容为空](https://atomgit.com/atomgit_atomcode/atomcode/issues/415)
- [#417 [共创大赛]-[Feature] bg命令的说明内容需要支持中文语言下的中文内容](https://atomgit.com/atomgit_atomcode/atomcode/issues/417)
- [#421 【Feature】site站点风格和样式更新](https://atomgit.com/atomgit_atomcode/atomcode/issues/421)
