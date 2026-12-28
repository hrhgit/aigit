# 按失败条目归因、重跑与待办对账

主干测试（含快速编译）把“一条失败”作为最小单位，逐条判定、找来源、落盘并对账待办，不受同一块里的其他错误、偶发失败或主干继续前进的影响。总览见 [`test.md`](test.md)，快速编译见 [`test-fast.md`](test-fast.md)。

## 失败条目与三种判定

每次执行从结果中提取独立条目（编译条目在前，其次单个测试，都没有时整块作一条）：

- `compile`：`target`、`path`、`code` 和编译器首行消息摘要（不含行列号，挪动行号仍算同一条错）。
- `test`：JUnit 报告里的一条用例（`class`、`name`，可选 `file`）。
- `block`：既无编译诊断也无 JUnit 报告时，整块当一条。

对任意一个提交，一条失败有三种判定：**坏**、**好**、**看不出**（超时和命令没跑起来一律算看不出）：

| 条目 | 坏 | 好 | 看不出 |
| --- | --- | --- | --- |
| `compile` | 编译诊断里出现这条错 | 整体编译通过，或该 `target` 已编出且无此错 | 编译失败且该 `target` 未编到 |
| `test` | JUnit 报告里该用例失败 | 报告里通过或跳过；或命令成功但报告里无此用例（尚未新增） | 没有报告且命令未成功（如编译不过） |
| `block` | 命令跑了但失败 | 命令通过 | 命令没跑起来或超时 |

Cargo JSON 输出里出现 `compiler-artifact` 代表对应 `target` 已编出；其中 `lib` 和 `bin` 需普通（`profile.test=false`）与测试（`profile.test=true`）两份都编出才算编到，其余类型一份即可。

## 没跑起来单独算

命令进程起不来或退出码为 `126`/`127` 时记为 `not_run`（没跑起来）：

- 保留该块原有记录和 `failures`，不算失败，不二分，不发待办，不进缓存。
- 提交附注写 `tests: 没跑起来` 及原因，不写 `tests: fail`。
- `aigit test status` 的 `alarms[]` 报 `kind: "not_run"`，写明命令和用 `aigit-test.env` 补齐 `PATH` 的做法；`aigit test run` 退出 2，后台自动补测在环境修复后自动恢复。

## 只重跑那一条（`rerun`）与 Nextest 配法

配了 JUnit 报告的块可配置单条重跑命令，二分和复核 `test` 条目时只跑这一条，不再每步跑整套：

- 全局：`aigit-test.rerun`（须同时配 `aigit-test.report`，单独配报 `config` 错）。
- 分块：`aigit-test.block.<名字>.rerun`（须同时配同块的 `report`）。
- `rerun` 计入块定义指纹（`unit_defs`）。编译条目不走 `rerun`，直接复用快速编译的 `observe`，每个提交只编一次、多条编译错共用。

**占位符与引号规则。** 模板支持 `{class}`、`{name}`、`{file}`，展开时按占位符所处上下文做 shell 转义：

- **裸写**：按单引号整体包起（内部 `'` 转为 `'\''`）。
- **落在单引号 `'...'` 内**（如 Nextest 的 `-E` 过滤表达式）：直接嵌入字面值，只转义其中的 `'`（变为 `'\''`），不会提前闭合外层单引号。
- **落在双引号 `"..."` 内**：转义 `$`、`` ` ``、`"`、`\`。

命令成功（退出 0）但报告缺失或无用例（测试在该提交尚未存在）时，重跑判定为“好”。

**Nextest 完整配法（Rust 仓库）：**

```sh
git config aigit-test.fastCmd 'cargo check --tests --message-format=json'
git config aigit-test.cmd 'cargo nextest run --profile ci --no-fail-fast'
git config aigit-test.report 'target/nextest/ci/junit.xml'
git config aigit-test.rerun "cargo nextest run --profile ci --no-tests=pass -E 'binary_id(={class}) & test(={name})'"
```

未配 `rerun` 但配了 `report` 时，二分仍跑整块命令，但只按 JUnit 报告里这一条的结果判定，不受同次运行里其他测试的影响。

## 逐条找来源

块在主干失败时，先看是否配了 `fastCmd`：快速编译不过就不跑整套命令，直接按编译条目处理；编译通过再跑整套。接着把本轮失败条目与 `state.db` 的 `failures` 表逐条对账——还坏且已查过的直接沿用来源，已修好的删除，新出现、此前为 `flaky` 或上轮未查完的条目按下列六步查找（每轮每块最多查 10 条，编译条目优先，其余标 `pending` 留待下一轮继续）：

1. **先看最新主干。** 若主干已前进且该条目在最新主干已好，直接停止追查。
2. **找好基线。** 优先用该条目上次确认为好的提交，新条目用该块上次测过或上次通过的提交；遇到“看不出”则沿第一父提交继续往前找，直到“好”。
3. **跳着二分。** 照 `git bisect skip` 跳过“看不出”的中间提交，得到最近的“好”、最早的“坏”（记作 `F`）和夹在中间的“看不出”区间。
4. **补上修复再判。** 中间存在“看不出”时，用 `F^1` 作共同祖先，把 `F` 的改动三方合到区间内各提交上造孤立提交再判，继续二分（同时核对 `F` 自身在好基线上是否引入该错）。合并冲突或仍看不出的留在 `candidates`（`unresolved`），只剩一个就是 `culprit`。
5. **边界复核。** `test` 和 `block` 条目在坏、好两侧各 fresh 复核两次，只看本条判定（同一次运行里别的偶发失败不影响）；坏侧有一次好就记 `flaky`。`compile` 条目不做边界复核。
6. **钻入合并侧枝。** 归因落在合并提交时，沿侧边分支用同样判定继续细分。

## 状态、待办对账与多机接收

- **`failures` 表**（`test/state.db`，格式 `"4"`）：快速编译（`source="fast"`）和整套测试（`source="full"`）都写进这张表，记录块、条目、状态（`failing`/`flaky`/`unresolved`/`pending`）、首次失败、最后好提交、来源提交、候选列表与是否已查。`block_state` 不再存单条归因与失败测试，需要单值时从 `failures` 推导并取最早的来源提交。
- **待办按“应有 vs 已送达”对账**（`tells` 与 `held_tells` 表）：应有待办由 `failures` 里 `state="failing"` 且有来源提交的条目按 `(块, 来源提交)` 合并生成，快速编译和整套共用同一把键 `aigit-test:<块键>:<来源提交>`（不再分 `aigit-test-fast:`），用 `test/tells.lock` 串行化且不持数据库事务调外部命令。
  - 应有而未发或内容变化：发送；内容未变、主干前进：确认（`--main`）；已送达而不再应有：撤回（`--clear`）。
  - **撤回成功才删记录。** `clear_key` 和 `mark_checking` 返回结果，撤回失败时保留 `tells`（以及 `pending_tells` 里的 `gone_clear`）记录，由下一轮或 `_tick` 补撤。
  - `unresolved`（候选未定）、`flaky` 与 `pending` 不发待办，只在 `status` 中列出；作者目录缺失、无 agent 或发送失败记入 `held_tells` 并在后续轮次与 `_tick` 重试。
- **对外输出与多机。** `aigit test status --json` 的 `failures[]` 保持每块一条并新增 `items[]`（字段 `kind`、`name`、`path`、`state`、`culprit`、`dir`、`candidates`、`since_commit`、`source`），文字输出按来源提交分组，提交附注保持简短并按来源提交列。多机共享结论的 `Problem` 带上同样的 `items`，接收机写入 `test/received/state.db` 的 `failures` 并调用同一个对账函数给本机目录发、撤待办。
