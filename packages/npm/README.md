# @atomgit.com/atomcode

[![npm version](https://img.shields.io/npm/v/@atomgit.com/atomcode)](https://www.npmjs.com/package/@atomgit.com/atomcode)
[![license](https://img.shields.io/npm/l/@atomgit.com/atomcode)](https://atomgit.com/atomgit_atomcode/atomcode)

**AtomCode** — 开源终端 AI 编码助手。用自然语言描述任务，自动阅读代码、编辑文件、执行命令、验证结果。

## 安装

```bash
npm install -g "@atomgit.com/atomcode"
```

安装完成后即可使用：

```bash
atomcode
```

npm 会按操作系统和 CPU 架构选择预编译包。支持 macOS 和 Linux（arm64、x64）、Windows（x64）、鸿蒙 PC（arm64）及 Android Termux（arm64）。

在鸿蒙 PC 上，HiShell 中通过 Harmonybrew 安装的 Node.js 可能将平台标识为 `openharmony`。启动器同时兼容 `ohos`，两者共用 `@atomgit.com/atomcode-ohos-arm64`。Android Termux 使用独立的 `@atomgit.com/atomcode-android-arm64`。

如果提示平台包缺失，可运行 `node -p "process.platform + ' ' + process.arch"` 检查当前环境，再运行 `npm install -g --include=optional "@atomgit.com/atomcode"` 重新安装。

## 使用

```bash
# 交互模式（TUI）
atomcode

# 指定项目目录
atomcode -C /path/to/project

# 指定模型
atomcode --model gpt-4o

# 非交互模式（headless）
atomcode -p "解释这个仓库的架构"

# 继续上次对话
atomcode --continue
```

## 卸载

```bash
npm uninstall -g "@atomgit.com/atomcode"

# 或使用内置卸载命令（会保留配置文件）
atomcode uninstall
```

## 版本对应

npm 版本号与 AtomCode 发布版本一致。详见 [Releases](https://atomgit.com/atomgit_atomcode/atomcode/releases)。

## 链接

- [源码仓库](https://atomgit.com/atomgit_atomcode/atomcode)
- [Issues](https://atomgit.com/atomgit_atomcode/atomcode/issues)
- [许可证](https://atomgit.com/atomgit_atomcode/atomcode/blob/main/LICENSE)

---

Built with Rust, ratatui, and a lot of late nights.
