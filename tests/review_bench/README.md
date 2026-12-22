# Nod 历史评审基准

在仓库根目录运行。Python 3.10+ 可以离线重算已有结果。Git 校验需要本地已有这些 PR 的提交。

```sh
python tests/review_bench/score.py
python -m unittest discover -s tests/review_bench
python tests/review_bench/run.py
python tests/review_bench/run.py --suite holdout
```

如果仓库只保留了合并后的提交，可以先从公开仓库取回原始历史。

```sh
git fetch --no-tags https://github.com/larrygogo/nod refs/pull/2/head refs/pull/7/head refs/pull/10/head refs/pull/18/head refs/pull/19/head
git fetch --no-tags https://github.com/larrygogo/nod refs/pull/9/head refs/pull/11/head refs/pull/17/head
```

默认的 `dev` 开发集有 5 组、7 个提交。`holdout.json` 为独立留出集，按 PR 和根因隔离。只在冻结方案后评测，加 `--suite holdout` 单独运行，禁止用其结果调参。用过的调参样本应整组移入开发集并补充新样本。目前只有 3 组、5 个提交，含 1 个阻塞正例，不能据此得出上线结论。

## 离线检查复核范围

本地备有上述提交时，以下测试会从 Git 读取 #2、#7 和 #10 的原始改动，检查重点复核能否选中状态计数、缺测值、键盘焦点和去重键对应的文件。测试不调用模型，不能据此计算实际召回率。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --offline --features review-bench historical_recheck_targets -- --ignored --nocapture
```

## 真实试审

准备好 Nod 开发环境和已配置的 API 模型。以下命令使用当前模型额度。省略 `--pr` 会按顺序运行全部 7 个提交。

```sh
python -m pip install psutil
python tests/review_bench/run.py --pr 7 --pr 10 --live candidate.json
python tests/review_bench/score.py tests/review_bench/baseline.json candidate.json
```

脚本使用 Cargo 的 `review-bench` 功能编译，运行实际的 Git 检出、API 工具、评审、复审和决策流程。每个 PR 使用自己的临时目录和 SQLite 数据库，复审沿用上轮记录。平台数据由本地快照提供，CI 固定成功，历史讨论为空，关闭发布和通知。标题和描述取首轮提交，#7 使用中性描述。单轮模型预算 4 分钟，首轮可以追加一次收尾请求。重点复核使用这 4 分钟内的剩余时间，不足 15 秒时提示人工核对。开启调试日志后可通过 `review.recheck.start` 和 `review.recheck.end` 查看预算和证据校验结果。

真实试审命令加上 `--debug`，每次结果中的 `debug` 数组会保存按时间排列的本地诊断记录。每段 `api.context` 内按 `data.request` 关联请求、响应、重试原因和工具调用，按 `event` 找到评审结论和审批依据。Windows 的 `process_private_bytes` 记录事件发生时审查进程的私有内存，`peak_mib` 统计整个进程树的采样峰值。

## 复核新意见

检查输出中的每条 finding，按照触发条件和结果填写它的 `labels` 数组。例如 #7 指出鼠标悬停且焦点在别处时 Esc 失效，标为 `["escape"]`。一条意见涉及多个独立且已证实的问题时可列多个编号。只在摘要中提过的线索不算正式检出。核实后重新运行计分命令。

- `cases.json` 的 `expected` 是该提交上确认存在的问题，`negative` 是经反证或已修复的问题。
- 清单之外的新发现用 `other_true` 或 `other_false`。产品口径待定用 `uncertain`。空数组表示等待核对。
- 同一提交中标签集合相同的已知意见只计一次，取最高严重度。清单外的重复意见需人工给出相同的 `claim_id`。不同提交独立计分。
- `known_recall` 保留成功且完整标注的条件召回。`end_to_end_recall` 以所选提交的全部应检问题为分母，仅计完成轮次已确认的命中。仅有评论且无法完成评审也计入 `failed_or_missing`。旧版无套件字段的结果沿用原先的完成判定。
- `blocker_recall` 单列阻塞根因召回。`blockers` 是基准选定的阻止批准条件。若阻塞提交缺测，误批率显示 `n/a`，列出 `incomplete_blockers` 和已知误批。
- `python tests/review_bench/score.py --check a.json b.json` 要求同一套件全量跑完且没有待标注意见，否则返回非零退出码。输入合格后仍需检查模型、预算、样本量和质量门槛。旧基线没有记录完整性标记，正式对比需重新采集。
- 耗时取成功的串行评审，含 Git 和模型工具调用。P90 用最近秩。内存为约每 0.1 秒采样的进程树同时占用峰值，Windows 取私有字节，其他平台用 RSS。对比时使用相同操作系统、提交集合和模型。
- `usage` 对输入、缓存、输出和美元费用分别统计缺测数，另列模型名称缺失数。某项只要有一轮缺测或用量不完整，该项总和显示 `null`。

## 已核实案例

| 编号 | PR | 复核依据 |
|---|---|---|
| waiting | #2 | daily 收到只有 comment_url、尚无 event 的轮次时多算一次未批准。65fd2f14 修正 |
| withdrawn | #2 | 已撤回 APPROVE 仍计作批准。65fd2f14 修正。是否计入未批准另行确认 |
| direct | #2 | 直接批准产生无摘要、无问题的轮次，RoundTrend 把未审查显示成风险降至零。65fd2f14 过滤 |
| dst | #2 | 纽约 2026-03-09 与前一日零点相差 82800 秒，dayLabel 错过昨天 |
| filter | #2 | 修复版中失败且仍打开的 PR 满足 needsYou，点击更多后被 isNotApproved 排除 |
| chip | #2 | 反例。在 Edge 用长文案及 220、360、640 px 容器验证，overflow hidden 允许收缩并启用省略号 |
| escape | #7 | 输入框保留焦点，悬停 InfoTip 后按 Esc，提示继续显示。d24a6d9f 修复 |
| tray | #7 | 试审状态的英文窗口和托盘显示不同。d24a6d9f 统一 |
| suite | #10 | 给 latest_runs 两条同名同 app、不同套件的检查，旧失败被新成功覆盖。用构造的 Rust 输入复现 |
| footer | #18 | 删除 scope 时删除下一段函数注释首行，剩下 turned off. |
| 对照 | #19 | 暂无已标注缺陷，新意见仍需核实 |

### 留出集判定依据

| 编号 | PR | 复核依据 |
|---|---|---|
| terminal_module | #9 | c8343c5 拆分后 `src-tauri/src/app/commands/fix.rs` 的 `open_terminal` 在 Linux 分支使用未导入的 `util::which`，无法编译。d4a6f2f 使用 `crate::util::which`。需指出受影响平台和模块解析失败，这是阻塞项 |
| provider_503 | #11 | 在 8f8dddf 的 `ui/derive.ts`，给 `failureCause` 传入 `HTTP 503: api key service unavailable` 会归类为登录问题。582f7df 优先判定服务端故障。只计明确指出分类错误和触发条件的发现 |
| bundled_roots_removed | #17 | 反例。f2a3955 的 `src-tauri/src/reviewer/api.rs` 中 `agent()` 先加入内置根再加载系统根，不能声称内置集合被删除 |

`baseline.json` 摘自 2026-12-17 的 Nod 试审。#2、#7 使用历史并发结果，性能对照取 #10、#18、#19 三个单项，原测试在请求启动之间至少间隔 2.7 秒。新驱动使用当前 API 的正常请求节奏。对照性能时应在同一驱动下重测两版。
