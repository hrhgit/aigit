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

**Nextest 和 Windows 编译检查。** 本仓库把两项检查都配成具名块。默认的 `part` 轮次和 `aigit test run --all` 都覆盖这两块。设置来自 `.aigit/config`。在没有仓库共用设置的 Rust 仓库里，可以这样配置。

```sh
git config aigit-test.fastCmd 'cargo check --workspace --all-targets --keep-going --message-format=json'
git config aigit-test.block.nextest.useGlobalFast true
git config aigit-test.block.nextest.cmd 'cargo-nextest nextest run --workspace --profile ci --no-tests=pass'
git config aigit-test.block.nextest.report 'target/nextest/ci/junit.xml'
git config aigit-test.block.nextest.rerun "cargo-nextest nextest run --workspace --profile ci --no-tests=pass -E 'binary_id(={class}) & test(={name})'"
git config aigit-test.block.windows.cmd 'target=x86_64-pc-windows-gnu; libs=$(rustc --print target-libdir --target "$target") || exit 127; set -- "$libs"/libstd-*.rlib; test -f "$1" || exit 127; exec cargo check --workspace --all-targets --target "$target" --keep-going --message-format=json'
```

把本仓库的 `.config/nextest.toml` 放在 Rust 工作区根目录。它要求 Nextest 0.9.154 或更新的版本，收集所有失败。单条测试满 10 分钟就掐掉，在报告里记成这一条失败，其余接着跑。整条命令另受 `aigit-test.timeout` 限制，本仓库设为 2 小时。它在 Cargo 默认构建目录下写出 `target/nextest/ci/junit.xml`。直接调用 `cargo-nextest nextest run`，缺少可执行文件时 shell 返回 `127`，于是 aigit-test 记为“没跑起来”。`--no-tests=pass` 允许在较早提交上重跑一个尚不存在的用例。

要补查某版主干的快速编译，用 `aigit test fast --commit <完整提交号> --block block:nextest`。Nextest 的测试前检查与停放判定复用同一次全仓快编。Windows 块先核对目标标准库，缺失时记为 `not_run`。目标库齐全时凭 Cargo JSON 判断编译条目，运行机需要 `x86_64-pc-windows-gnu` 目标和对应的 C 编译工具。使用 rustup 的机器可以用 `rustup target add x86_64-pc-windows-gnu` 安装目标。

后台进程找不到 `cargo` 或 `cargo-nextest` 时，通过本机 Git 设置 `aigit-test.env` 补上工具所在的目录。例如 `git config --local --add aigit-test.env "PATH=$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"`。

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

- 整套测试、快速编译及接收共享结果时，将同批失败涉及的来源提交去重后一次读出提交说明，再按改动号批量查工作目录。对账送话时重新查当前目录，覆盖目录已迁移或改动已转交的情形。
- **`failures` 表**（`test/state.db`，格式 `"4"`）：快速编译（`source="fast"`）和整套测试（`source="full"`）都写进这张表，记录块、条目、状态（`failing`/`flaky`/`unresolved`/`pending`）、首次失败、最后好提交、来源提交、候选列表与是否已查。`block_state` 不再存单条归因与失败测试，需要单值时从 `failures` 推导并取最早的来源提交。
- **普通待办按“应有 vs 已送达”对账**（`tells` 与 `held_tells` 表）：未启用自动派修时，应有待办由 `failures` 里 `state="failing"` 且有来源提交的条目按 `(块, 来源提交)` 合并生成，快速编译和整套共用同一把键 `aigit-test:<块键>:<来源提交>`，用 `test/tells.lock` 串行化且不持数据库事务调外部命令。
  - 应有而未发或内容变化：发送；内容未变、主干前进：确认（`--main`）；已送达而不再应有：撤回（`--clear`）。
  - **撤回成功才删记录。** `clear_key` 和 `mark_checking` 返回结果，撤回失败时保留 `tells`（以及 `pending_tells` 里的 `gone_clear`）记录，由下一轮或 `_tick` 补撤。
  - `unresolved`（候选未定）、`flaky` 与 `pending` 不发待办，只在 `status` 中列出；作者目录缺失、无 agent 或发送失败记入 `held_tells` 并在后续轮次与 `_tick` 重试。
- **对外输出与多机。** `aigit test status --json` 的 `failures[]` 保持每块一条并新增 `items[]`（字段 `kind`、`name`、`path`、`state`、`culprit`、`dir`、`candidates`、`since_commit`、`source`），文字输出按来源提交分组，提交附注保持简短并按来源提交列。多机共享结论的 `Problem` 带上同样的 `items`，接收机写入 `test/received/state.db` 的 `failures` 并调用同一个对账函数给本机目录发、撤待办。

## 自动安排修复

在本机运行主干检查时，`aigit dispatch install` 启用修复派工。拿到明确的来源后，`aigit-test` 等作者完成当前回合，仍有失败才用原地址交待办。已结束的派工会话可续开。无法续接时，按来源提交创建一张修复卡，后来发现的同源条目也纳入复验。首个派工修复启动时登记候选检查。

两次落地分别重放都通过，组合后才失败时，修复卡带上两次落地。偶发失败用已配置的 `rerun` 在同一提交上只重跑这一条五次，观察到通过和失败才派修。整块作为最小失败条目时，重跑该块。停文件仍由独立规则决定。

默认使用来源提交里 `Aigit-Agent` 的宿主及宿主默认模型。可以配 `git config aigit-test.fixer 'codex gpt-6.2-sol max'`，也可以只写宿主名。缺少可用地址时，`aigit status` 报 `repair_no_host`。派工从发卡起最多十分钟，仍未修好报 `repair_timeout`。

启动前的 `aigit test repair-check <修复编号> --json` 在独立目录核对最新主干。落地检查绑定到队列的候选提交，要求原失败在候选基线上仍在且修复候选通过复验。

停放插件交接修复后，原卡和原待办沿用同一来源。此时 `repair-check` 在 `handoff.text` 给出修复交回方式。修复版本正在复验时返回 `verifying`，派工等原卡的结果。放回提交已被主干采用时返回 `fixed`，原卡完成。放弃时返回 `abandoned`，派工把原卡记为 `dropped`。[停着时怎么做](park.md#停着时怎么做)
