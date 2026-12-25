# Android

Android 版相关的工程都在这里。它不是 AtomCode 的核心部分：桌面端、CLI 和 daemon 的构建都不依赖这个目录。

| 位置 | 内容 |
|---|---|
| `app/` | 主应用（`com.atomcode.app`） |
| `providers/<名字>/` | 工具包应用，每个是独立的 Gradle 工程，只打包一组可执行文件 |

Android 只允许执行应用安装目录（`nativeLibraryDir`）里的程序，所以 node、clang、zig 这类工具各自做成一个 APK。
新增一个工具时，复制 `providers/ninja/` 并改名，在 `scripts/termux/manifests/` 加上同名清单，再用 `scripts/build-android-tool-provider.sh` 构建。

目录之外的相关部分：

- `crates/atomcode-android/`：主应用加载的 Rust 库，属于 Cargo workspace
- `scripts/build-android*.sh`、`scripts/verify-android*.sh`：构建与真机验证
- `docs/android-port.md`：移植记录与完整构建步骤
