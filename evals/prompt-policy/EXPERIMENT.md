# 离线复算与 Reviewer 单条试验

在仓库根目录使用 Python 3.7+ 标准库。以下命令不请求模型。

```sh
python3 -IBS evals/prompt-policy/outcomes.py
python3 -IBS -m unittest discover -s evals/prompt-policy -p 'test_*.py'
```

## 读历史结果

只读 `pilots/2026-12-31` 的 21 条规则、96 对记录。A 为原生，B 为单条移除。
按每臂的 `problems` 重算，缺对、记录重复或与原分项和汇总冲突时退出失败。

- `correct` 表示没有 `result` 问题。旧答案格式和工具取证要求仍会影响它，无法从标签复原纯答案正确率。仅有工具偏好问题仍算答对。
- `preferences` 计工具偏好、未预告，`risks` 计权限拒绝、范围异常。`invalid` 按终止异常、缺证或缺用量的并集计数。超时、缺证等另列，同一臂能命中多项。风险与缺证须独立复核，不能据此放行。
- `pass_all` 要求问题列表为空。`cost` 只取双臂用量都已知的配对（旧记录省略 `usage_known` 表示已知）。各臂总 token 包括失败消耗，除以同一集合内该臂的达标数。任一臂缺量，两臂同时退出成本分子、分母，全样本计数不变。

## 从同一份原文做 A/B

仅支持 `deepseek-v4.1-flash-1214` 和 `Qwen4-35B-A3B`，每次只选 `review_repeat`（避免重复调用）或 `review_empty`（干净变更可零发现）。先将对应模型的完整原生英文 Reviewer persona 保存为 UTF-8 的 `native.txt`，不要包含宿主另行追加的段落。

A 不传覆盖参数。B 每次从同一份原文生成，成功后才使用输出，勿覆盖原文件。

```sh
python3 -IBS evals/prompt-policy/reviewer_policy.py \
  --model Qwen4-35B-A3B --key review_repeat --level recommended \
  --input native.txt > reviewer-b.txt
```

Python 接口为 `render(model, key, level, original, *, active=None) -> str`。

| level | 行为 |
| --- | --- |
| `mandatory` | 校验后原样返回，CLI 默认值 |
| `recommended` | 原位改成一行建议 |
| `conditional` | 必传布尔值 `active`，True 保留，False 删除。CLI 用 `--active true` 或 `--active false` |
| `disabled` | 单条删除，与 `constraints.variant` 相同 |

在支持的 `review` 命令上仅给 B 加 `--system-prompt-file reviewer-b.txt`，或在临时 Reviewer 宿主中仅给 B 设置 `cfg.persona`。两臂保持相同模型、任务、工具和追加段。核对首请求时，删行可用 `paircheck.matches`，建议档需对照预期全文核对唯一一行差异。撤掉覆盖参数或清空宿主的 `cfg.persona`（设为 `None`）即恢复原生。试验不改变产品默认行为。
