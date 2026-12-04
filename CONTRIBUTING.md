# AtomCode 贡献指南

[English](#english)

欢迎提交功能、修复和文档改进。每个 PR 都应基于 AtomCode 上游仓库中**版本号最高的 `release/vX.X.X` 分支**，并将该分支设为 PR 的目标分支。例如，上游最新分支是 `release/v5.3.0` 时，从该分支创建工作分支，并把 PR 提到 `release/v5.3.0`。

在 AtomGit 上 Fork AtomCode，将下面的 `YOUR_USERNAME` 替换为你的用户名，并把 `release_branch` 设为实际查到的最新 release 分支。如果本地已经克隆了 fork，可直接从配置 `upstream` 开始。如果已有 `upstream`，确认它指向 AtomCode 上游仓库后直接执行 `git fetch --prune upstream`。

```bash
git clone https://atomgit.com/YOUR_USERNAME/atomcode.git
cd atomcode
git remote add upstream https://atomgit.com/atomgit_atomcode/atomcode.git
git fetch --prune upstream
git for-each-ref --sort=-version:refname --format='%(refname:short)' 'refs/remotes/upstream/release/v*' |
  grep -E '^upstream/release/v[0-9]+\.[0-9]+\.[0-9]+$'

release_branch=release/v5.3.0
git switch -c fix/your-change "upstream/$release_branch"
```

修改后请按 [AGENTS.md](AGENTS.md) 运行适用的检查。Rust 改动应通过格式检查、受影响 crate 的测试、Clippy 和仓库编译门。纯文档改动检查 diff、链接和文字一致性即可。

```bash
cargo fmt --all -- --check
cargo nextest run -p atomcode-cli # 换成实际受影响的 crate
cargo clippy -p atomcode-cli # 换成实际受影响的 crate
bash gates/compile.sh
```

提交改动后，用 `git push -u origin fix/your-change` 推送你的工作分支。在 AtomGit 创建 PR 时，来源是你的 fork 中的工作分支，目标是 AtomCode 上游仓库的最新 release 分支。PR 描述请写明改动目的、影响和验证结果。若提交前出现了更新的 release 分支，先将改动移到新分支并重新验证，再选择新分支作为 PR 目标。

## English

Base every pull request on the AtomCode upstream branch with the **highest `release/vX.X.X` version**. Use that same branch as the PR target. For example, if `release/v5.3.0` is the latest release branch, start your work from `upstream/release/v5.3.0` and target `release/v5.3.0` in the upstream repository.

Fork AtomCode on AtomGit and follow the commands above. Replace `YOUR_USERNAME` with your username and set `release_branch` to the latest branch listed after fetching upstream. If you already have an `upstream` remote, verify where it points and fetch it directly.

Follow the checks in [AGENTS.md](AGENTS.md). For Rust changes, run formatting, the tests and Clippy for the affected crates, and the compile gate. For docs-only changes, check the diff, links, and consistency. Commit and push your working branch to your fork, then open a PR to the upstream release branch. Describe the purpose, impact, and verification. If a newer release branch appears before you open the PR, move your changes to the new base, recheck them, and update the PR target.
