# CLI 模型选择与用量查询

这些命令单次执行后退出，不启动 TUI，也不调用模型。省略 `--json` 可查看文本。集成程序应先检查退出码，再解析 stdout 中的单个 JSON 对象。当前 `schema_version` 为 1。退出码 0 表示成功生成报告，1 表示操作失败，2 表示参数错误。诊断写入 stderr。

## 选择模型

```sh
atomcode model list --json
atomcode model current --json
atomcode --config ./config.toml model set custom/b --json
```

`list` 的 `models` 按配置 ID 排序，包含自定义模型和旧版 provider 配置投影。没有配置时返回空数组。`current` 和 `set` 以 `model` 返回同样的单条记录。未指定默认模型时，`current` 返回 `model: null`。

```json
{
  "schema_version": 1,
  "model": {
    "id": "custom/b",
    "account": "custom",
    "model": "vendor-b",
    "context_window": 512000,
    "reasoning_effort": "low",
    "reasoning_effort_levels": ["low", "high"],
    "is_default": true
  }
}
```

传给 `set` 的是 `id`。多个账户可能使用相同的上游模型名 `model`。推理强度和可选档位未配置时可以为 null。列表不验证远端可用性。指定配置文件时，将 `--config` 放在子命令前。

`set` 在配置锁内校验选择并写入默认值，不切换运行中的会话。仅为一次任务指定模型时用 `atomcode --model custom/b -p "任务描述"`。

## 查询用量

```sh
atomcode usage --json
atomcode sessions list --json
atomcode usage --session SESSION_ID --json
```

账户查询复用 `status --json` 的 CodingPlan 报告，联网时可能访问套餐服务。检查 `codingplan_status`，仅在 `available` 时读取 `codingplan.usage_windows`。每个窗口提供指标 `metric`、小时数 `window_hours`、已用百分比 `used_percent`、重置时间 `resets_at` 和是否耗尽 `quota_exhausted`。未登录、离线和服务不可用等状态也会正常返回报告，不能当成已用 0%。

会话查询使用 `sessions list` 返回的精确 ID，只读本机原生事件日志，不导入旧格式。ID 缺失或跨项目重复、格式过新、日志不可读时返回错误。

```json
{"schema_version":1,"session_id":"example","usage_records":2,"prompt_tokens":200,"completion_tokens":20,"cached_tokens":100,"total_tokens":220}
```

统计本会话产生的用量记录，包含后来撤销的工作。分叉时从父会话继承的记录不重复计算，也不递归读取子会话。总量为输入与输出之和，缓存命中不重复相加。`usage_records` 为 0 表示日志没有用量记录，不能据此认定服务商没有计费。
