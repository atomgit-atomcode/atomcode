# 单条系统约束配对评测

[自动提示项目检查命令](PROJECT-CHECK-HINT.md)默认在可信项目的适用修复请求中开启。第二轮四对首试中，加入修改前复现建议后，原评分器记录复现 2/4，补充核对组合命令后为 4/4，对照组 0/4。复核后双方均完整交付 4/4，单位 Token 降低 9.04%，未达到 10% 目标。

[失败命令的查找与复现](CHECK-DISCOVERY.md)对同两个缺陷做了 12 次交叉测试。题面给出命令时，修改前复现 6/6，单位交付 Token 少用 19.11%。省略命令时复现 0/6，两种系统提示词建议均未改善，保留默认值。

[双文件修复中的并行、复现和验证](CODING-AUTONOMY.md)用四个版本完成 16 次真实首试，全部修对并验证。放宽复现顺序后，修改前复现从 2/4 降到 0/4。三个候选每次交付少用约 5% Token，均未达到 10% 门槛，保留默认值。

[汇报后继续还是等待](SIGNPOST-SHORT.md#把同条回复的强制命令改成建议)新增 12 次真实对照。将同条回复调用工具从强制改为建议后，两版都交付 2/4、正确等待 2/2。单位交付 Token 下降 0.77%，未改善提前停止，保留原规则。

[压缩进度汇报规则](SIGNPOST-SHORT.md)将强化行从 1,269 字节缩至 751 字节，两版均交付 4/6，每次达标少用 1.15% Token。另加继续执行提醒后，两步题仍有 2/2 只报分区就结束，保留默认值。

[回合结束与有效交付](SIGNPOST-SHORT.md#进度汇报后任务停在哪里)复核了 28 次首试。12 次两步题中有 8 次只汇报就停止，占两步题用量的 56.3%。[离线评分器](completion.py)按题目授权区分已交付、等待确认和提前停止。

[项目规范按需补充](SELECTIVE-CONTEXT.md)的两版都完整交付 6/6。整句去重让 2 题避免重读，另 4 题加上“按需核对”后仍全部重读。总 Token 下降 4.73%，剔除差额最大的一题后上升 9.75%，保留默认值。

[多文件项目规范摘录](MULTIFILE-CONTEXT.md)在 6 对首试中将完整交付从 3/6 提高到 6/6。收益集中在题面缺少业务边界的 3 题。双方都成功时多用 0.81% Token，另有 1 题未收到摘录，暂不开启。

[自动补充项目规范](SPEC-CONTEXT.md)保持系统提示词不变，借助临时用户钩子附加短文档。同期新题代码正确从 1/4 提升到 4/4，严格交付从 1/4 提升到 3/4。共同成功仅 1 对，保留默认值。

[业务规则发现试验](SPEC-DISCOVERY.md)测量公开检查通过后遗漏隐藏规则的比例。8 道新题中，原版漏掉 2 道，增加查文档建议后漏掉 4 道。完整交付从 6/8 降至 3/8，保留原版。

[复现顺序配对试验](REPRODUCE-ORDER.md)放宽先复现再读代码的要求。DeepSeek 首试完整交付从 7/8 增至 8/8，单位成功交付 Token 下降 5.49%，共同成功的 7 对多用 6.06%。保留原版。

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

## 工具目录变更时怎样核对样本

工具开关会改变提示词正文。用真实的 Rust 装配函数分别生成只读模式的整段提示和全工具模式的 [强约束段落](fixtures/mandatory.txt)。只读模式不含 bash 和 use_skill 的专属指引。以下校验在 POSIX 系统运行，不访问模型。

```sh
cargo nextest run -p atomcode-coding --lib -E 'test(prompt_policy_fixtures_match_their_tool_catalogs)'
```

只有在接受了提示词或工具清单变更后，才用 `UPDATE_PROMPT_POLICY_FIXTURES=1` 作为上面命令的前缀重新生成两份样本。审查实际文本差异，核对 `policy.py` 的规范化摘要，保留历史记录所用的摘要，再去掉环境变量重新验证。不要把全工具样本当作只读实验输入。

## 从只读工具目录的实测样本生成 A/B

A 取默认 AtomCode/AtomGit 在 POSIX 只读工具集下由 `coding_persona_rows` 生成并经 Rust 测试校验的 [只读样本](fixtures/read-only.txt)。`check` 同时保留固定流程、按需说明方案和按可用工具装配三个版本的摘要，各版本分开比较。B 仅删 `- SIGNPOST AS THE WORK MOVES:` 整行及其后 LF。两文件用 UTF-8 LF，不另补末尾换行。运行时追加的只读说明及其他组件的内容均不写入。

在仓库根执行。将示例模型改成实际的 DeepSeek 或 Qwen 模型名。普通环境用 `OFFLINE=0`，带内置离线段且无自定义附注时用 `OFFLINE=1`。下面复用自检的样本读取函数，新建仓库外私有目录，不启动 AtomCode。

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
