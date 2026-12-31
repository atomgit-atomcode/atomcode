# 单条系统约束配对评测

[单条提示词局部改写](PARTIAL.md)分别衡量模型行为、实际交付和单位成本，保留每条规则的原文、候选和首试结果。

[Recommended 交付前验证复测](VERIFICATION-HOLDOUT.md)在 12 道新题上区分主动验证、项目检查和阻断披露。原版与建议档分别完整交付 8 道和 7 道，建议档每次有效交付多用 9.75% Token。

[验证指令去重试验](VERIFICATION-OVERLAP.md)比较原文、删行和两种建议，区分功能正确、项目验证与真实阻断。

[DeepSeek 扩展试验](DEEPSEEK-RECOMMENDED.md)记录主 Agent 和 Reviewer 的 28 对首试、续测批次与计量缺失。

[Recommended 档 24 对实测](RECOMMENDED.md)对比强制指令和柔性建议，分别统计指定文件与自主核查时的交付质量和 Token 成本。

[离线复算和 Reviewer 四档策略](EXPERIMENT.md)支持按模型试验单条规则。[两条 Reviewer 规则的 16 对复测](REVIEWER-RECHECK.md)列出任务交付、重复调用和成本差异。输出含中文，在非 UTF-8 环境可用 `python3 -X utf8 -IBS evals/prompt-policy/outcomes.py` 复算。

[查看 21 条强约束试点和逐条复算方法](PILOT-2026-12-31.md)，或阅读[单条变体与首请求核对方法](CONSTRAINTS.md)。下文介绍进度汇报评测。

在仓库根用 Python 3.7+ 标准库自检，含模拟 CLI、超时收尾和复核，默认不调模型。

```sh
python3 -IBS -m unittest discover -s evals/prompt-policy -p 'test_*.py'
```

## 从公开源码生成 A/B

A 取当前默认 AtomCode/AtomGit、对应模型和只读工具集的 `coding_persona_rows`。`check` 可核对 f6975b76b 的固定流程版本，也可核对按需说明多文件方案的版本。两版按各自的提示摘要分开比较。B 仅删 `- SIGNPOST AS THE WORK MOVES:` 整行及其后 LF。两文件用 UTF-8 LF，不另补末尾换行。运行时追加的只读说明及其他组件的内容均不写入。

在仓库根执行。将示例模型改成实际的 DeepSeek 或 Qwen 模型名。普通环境用 `OFFLINE=0`，带内置离线段且无自定义附注时用 `OFFLINE=1`。下面复用自检的源码提取函数，新建仓库外私有目录，不启动 AtomCode。

```sh
MODEL=DeepSeek-v4-test
OFFLINE=0
P=evals/prompt-policy/run.py
PERSONAS=$(mktemp -d /tmp/atomcode-persona.XXXXXXXX) || exit 1
PERSONA_A="$PERSONAS/A.txt"
PERSONA_B="$PERSONAS/B.txt"
python3 -IBS - "$MODEL" "$OFFLINE" "$PERSONA_A" "$PERSONA_B" <<'PY'
import os, sys
sys.path.insert(0, "evals/prompt-policy")
from test_policy import persona_fixture
from policy import candidate

model, mode, path_a, path_b = sys.argv[1:]
a = persona_fixture(model, offline={"0": False, "1": True}[mode])
b = candidate(model, a)
os.umask(0o077)
for path, body in ((path_a, a), (path_b, b)):
    with open(path, "xb") as output:
        output.write(body)
PY
python3 -IBS "$P" check --model "$MODEL" --a "$PERSONA_A" --b "$PERSONA_B"
```

`check` 须返回两份摘要。若源码或指纹已漂移，停止采集并复核差异，不更新冻结值来绕过检查。

## 主控采集与复核

只在**外层已隔离的 POSIX 环境**显式运行 `live`。子进程继承环境，主控提供隔离登录态、可信包装的绝对路径和网络边界。包装须保留 cwd、参数、JSONL 和退出码。禁止个人目录、项目指令、插件、额外提示、审批绕过和后台服务混入。

```sh
# PRIVATE 为仓库外的新绝对目录，父目录须存在。每轮 3 题 × 2 臂。
python3 -IBS "$P" live --binary "$TRUSTED_WRAPPER" --model "$MODEL" \
  --snapshot "$MODEL_REVISION" --environment "$FROZEN_ENV_ID" \
  --a "$PERSONA_A" --b "$PERSONA_B" --rounds 1 --private-dir "$PRIVATE"

# 独立保存 live 输出的 evidence_sha256，用于离线复核。
python3 -IBS "$P" review --private-dir "$PRIVATE" --sha256 "$EVIDENCE_SHA256"
```

`MODEL` 须与 persona 和启动事件一致。快照及环境用已核验标识，不传路径或凭据。单次默认 120 秒，可用 `--seconds` 缩短。正式批另建目录，预定偶数轮（至少 20），勿拼接试点。

`review` 还会核对采集计划里的 `run.py`、`policy.py`、`events.py` 文件摘要。回放历史 `evidence.jsonl` 时请使用采集时的脚本版本。即使旧提示词通过 `check`，脚本摘要不一致仍会导致回放失败。

仅分享标准输出 JSON。退出 0 后看 `decision` 和 `veto`，退出 2 禁止放宽。`baseline_ceiling` 仅解释有效正式批次能否证明优势。私有 `evidence.jsonl` 含原始 persona、路径和事件，复核后连同 A/B 按本地要求销毁。详见[判据与复测](../../docs/prompt-policy.md)。
