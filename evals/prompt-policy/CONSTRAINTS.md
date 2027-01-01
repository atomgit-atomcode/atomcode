# 单条强约束消融

在本目录导入 `constraints`。主控先核对 CLI 捕获的原生完整英文 persona 与当前源码一致，每次从同一份原文调用 `variant("tool_list", original)`。编码规则读取 [Rust 生成的全工具段落](fixtures/mandatory.txt)，Reviewer 规则读取对应的 `persona.rs`，按唯一的 MANDATORY 标题和完整行删除一条及其尾换行，保留通用、安全规则和执行第八条 SIGNPOST。未知键、动态键、目标行或标题缺失、重复、错块均报错。

主控按模型选用 `RULES` 中的键。工具七条适用 GLM、DeepSeek、Qwen、LongCat，执行七条和 Reviewer 五条适用 DeepSeek、Qwen。离线运行 `python3 -B -m unittest test_constraints` 只验证文本差异。真实行为、评分和试跑由主控独立验证。

## 动态提醒

原生 CLI 仅放置 `harness.patch.toml` 不生效。本次用隔离测试宿主，在 CLI 的 `prepare_from_config` 之后，仅对 B 设置 `prepare.host_plugins = prepare.host_plugins.with_layer(atomcode_coding::host::Layer::new().disable(id));`，保持 persona 不变。

- `skill_first` 禁用 `skill-first`。用技能目录非空的 DeepSeek 或 Qwen 新会话，对照首回合首轮。
- `todo_eager` 禁用 `kernel-hooks-todo-eager`（`runtime.rs` 注册 `todo-eager`，`host_rows.rs` 加前缀）。启用待办，使用非 Ollama 的 DeepSeek V4 Flash，配置 `Auto`，无未完成待办，首轮提交含 `refactor` 的复杂工程任务。仅接受以 `This request shows strong signals` 开头的完整强提醒。显式 `Preferred` 产生普通提醒，`Always` 还可能改变 `tool_choice`。

## Reviewer 与真实请求核对

独立 `review` 子命令拒绝 AtomGit 签名网关。本次用隔离 Reviewer 测试宿主，通过公开的 `build_review_agent_with` 和 `atomgit_provider_factory` 接入同一签名 provider。

主控逐对采集实际发出的 OpenAI-compatible 首请求 A、B，核对基线原文、真实模型和工具清单。仅将隔离路径等配对替换为一致占位符，再调用 `paircheck.matches(key, a, b)`。静态对照只改唯一 system 正文中的目标行，动态对照只删除任务后唯一的目标 user 提醒。其余消息及顺序、工具、`tool_choice` 和所有选项均须一致，否则排除样本。

`python3 -B -m unittest test_paircheck test_constraints test_policy` 验证离线判据。实际模型测量和评分由主控另行完成。
