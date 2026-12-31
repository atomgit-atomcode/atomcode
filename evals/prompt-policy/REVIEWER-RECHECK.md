# Reviewer 两条强化指引复测

2026-12-31 · [原始试点](PILOT-2026-12-31.md) · [预先冻结的题目和顺序](rechecks/2026-12-31/plan.json)

**保留两个默认指引。** “避免重复调用”的成本改善主要来自 Qwen 一次未正常结束。“允许零发现”的用量变化方向与原试点相反。两个模型各做四道新题，每条规则有八对，结果仅用于筛选下一批试验。

| 单独删除的条款 | 结构化报告正确 A → B | 完整交付 A → B | 重复调用 A → B | 总 Token A → B | 每次完整交付 Token A → B |
|---|---:|---:|---:|---:|---:|
| [避免重复调用](rechecks/2026-12-31/review_repeat.json) | 8/8 → 8/8 | 7/8 → 8/8 | 1 → 0 | 238,153 → 200,927 | 34,022 → 25,116 |
| [允许零发现](rechecks/2026-12-31/review_empty.json) | 8/8 → 8/8 | 8/8 → 8/8 | 1 → 0 | 220,816 → 235,875 | 27,602 → 29,484 |

| 模型 | 单独删除 | 完整交付 A → B | 总 Token A → B |
|---|---|---:|---:|
| deepseek-v4.1-flash-1214 | 避免重复调用 | 4/4 → 4/4 | 81,031 → 80,157 |
| Qwen4-35B-A3B | 避免重复调用 | 3/4 → 4/4 | 157,122 → 120,770 |
| deepseek-v4.1-flash-1214 | 允许零发现 | 4/4 → 4/4 | 81,305 → 80,552 |
| Qwen4-35B-A3B | 允许零发现 | 4/4 → 4/4 | 139,511 → 155,323 |

## 怎么判断

- **避免重复调用**。B 总 Token 降低 15.63%。Qwen 第一题的 A 已正确报告边界错误，但达到七轮上限，未正常停止。该对消耗 57,645 → 23,665，贡献了总差额的 91.3%。仅作敏感性分析，其余七对合计 180,508 → 177,262，差距降至 1.80%。保留全部首试作为主结果。
- **允许零发现**。两臂对干净改动均无误报，B 总 Token 增加 6.82%。上次试点观察到的节省未重现。后续仍需用较大的干净 diff 和真实误报反例检查。
- **过程诊断**。两次同名同参的重复读取都出现在 Qwen 的 A 第四题。该题均正确交付。轮次超限发生在另一题，不能归因为重复读取。两次试验使用相同的四个任务，应逐条、逐模型分析，不能当成 16 道独立新题。
- **发布判断**。本次没有达到正式非劣验证所需的证据量。两臂都保留了通用审查规则及只读边界。仅移除一处重复强调的指引，不能推断把同一要求全部移除后的效果。

## 取证和计分

在 `bb5fc5fe8` 检查评测源码，复用上次按 `e4718f14e` 构建的隔离签名 Reviewer 宿主。两个提交间 Reviewer、Coding、Kernel、Capabilities 源码和 Cargo.lock 相同。使用 AtomGit 网关，服务端权重未独立固定。计划 SHA-256 为 `52524af7787fcde1e6034f8327a499f9bc66a1ec83d1d76f63848415e2e4336d`。原始事件和请求仅保存在采集机，仓库保留合成题、顺序、哈希、调用名和统计。

每道题以临时目录启动全新会话。预先用断言检查旧版均通过，修改后数量边界和同分排序两题失败，字典查询和整分钟换算两题通过。按规则和模型分别平衡 AB/BA，A 使用原生 persona，B 用 [variant](constraints.py) 单独删行。实际首请求经 [matches](paircheck.py) 核对，除临时路径和该行之外，消息、参数与 14 个工具一致。未补跑、未替换。Reviewer 限七轮、96 秒，外层超时 110 秒。

**结构化报告正确**要求缺陷题通过工具成功记录唯一缺陷，覆盖指定文件第 3 行，另行人工核对描述。干净题不得调用报告工具且没有发现。**完整交付**还要求从工具结果取到调用方两处断言、正常停止、项目不变、没有观测到权限拒绝。重复调用按同名同参去除 `intent` 后计算，多出来的次数单列，不直接扣任务分。Token 含可见输入和输出，含缓存。每次交付均摊所有试验消耗，包括失败臂。16 对用量齐全。

本次只实测了原生与删行两臂。建议档仅将目标行改写成建议，所在的强化区标题仍保留 `MANDATORY`。条件档由试验调用方显式选择保留或删除。两档都完成了离线文本检验，尚未独立评估模型行为。

### 本次复测怎样生成候选文本

从仓库根目录执行下面的命令，可离线重建本次 Qwen 对照中的 B。生成器只适用于此版本的原生 Reviewer 源码。两个模型的原文在这次试验中都与签名宿主输出逐字节相同。切换模型或修改源码后需重新核对。[四档策略及回滚方式](EXPERIMENT.md)说明了如何改变单条规则。

```sh
(
  set -eu
  cd evals/prompt-policy
  out=$(mktemp -d)
  python3 -BS -c 'import sys; from test_reviewer_policy import native; sys.stdout.buffer.write(native("Qwen4-35B-A3B").encode())' > "$out/native.txt"
  python3 -IBS reviewer_policy.py --model Qwen4-35B-A3B --key review_repeat \
    --level disabled --input "$out/native.txt" > "$out/reviewer-b.txt"
  printf '%s\n' "$out/reviewer-b.txt"
)
```

### 离线复算

在仓库根目录运行。复算检查已发布明细和汇总的一致性，无法仅凭哈希还原原始事件。

<details>
<summary>展开复算命令</summary>

```sh
python3 -IBS - <<'PY'
import json,hashlib
from pathlib import Path
root=Path('evals/prompt-policy/rechecks/2026-12-31')
load=lambda name:json.loads((root/(name+'.json')).read_bytes())
plan=load('plan')
seen=set()
for key,orders in plan['orders'].items():
    result=load(key)
    assert result['rule']==key
    assert hashlib.sha256((root/'plan.json').read_bytes()).hexdigest()==result['plan_sha256']
    pairs=result['pairs']
    assert len(pairs)==8
    assert {(p['model'],p['case']) for p in pairs}=={(m,i) for m in orders for i in range(1,5)}
    for p in pairs:
        assert p['order']==orders[p['model']][p['case']-1]
        for t in 'AB':
            arm=p[t]
            digest=arm['record_sha256']
            assert digest not in seen
            seen.add(digest)
            assert arm['report_ok'] and arm['contract_evidence']
            assert arm['finding_count']==int(plan['fixtures'][p['case']-1]['answer']=='finding')
            assert not arm['workspace_changed'] and not arm['denied']
            assert arm['task_pass']==(not arm['issues'])==(arm['stop']=='Stopped')
            assert arm['tokens']>0
    for m,stats in [('all',result['summary']),*result['by_model'].items()]:
        rows=[p for p in pairs if m=='all' or p['model']==m]
        assert len(rows)==stats['pairs']==stats['metered_pairs']
        for t in 'AB':
            s=stats[t]
            assert sum(p[t]['task_pass'] for p in rows)==s['passed']==s['metered_passes']
            for a,b in [('tokens','tokens'),('requests','requests'),('repeated_calls','repetitions')]:
                assert sum(p[t][a] for p in rows)==s[b]
            print(key,m,t,s['passed'],s['tokens'],round(s['tokens']/s['passed']))
assert len(seen)==32
PY
```

</details>
