# `aigit-fix`：找人修，盯到修好（设计稿）

2027-01-02 · 第 1 步已实现 · [返回总览](README.md) · [插件之间的接口](extensions.md) · [出错时谁来修](../plan-native/failure-check-ai.md)

**负责人 2026-12-31 定：** 测试的管理和“出了问题怎么通知、怎么协作”分成两块。分散在各插件里的跟进逻辑提取到一处，原处删掉，每个插件只做自己的部分。这也是[一个插件只负责一件事](extensions.md#新功能放哪)的第一次应用。

它只管出错之后的跟进，要服务的总目标见[调度的四条目标](agent-scheduling.md#目标)。

插件名 `aigit-fix` 由负责人 2027-01-01 定。它自己不动手修，只找人修，并盯到修好。第 1 步的实现见卡 `edf91703`。第 2、3 步仍为计划。

## 拆分前散在哪

送话的最后一步已经统一：什么时候说、说过没有、要不要叫醒，都在 `aigit-agent` 的[收件箱](../plus/agent/delivery.md)。散的是它前面的一步。

| 插件 | 各自写了什么 |
|---|---|
| `aigit-test` | 两条并行的路。派工开着走 `repair.rs`：等作者、交待办、续会话、换人、限时。派工关着走 `deliver.rs`：立刻交待办、自己对账和重试。找作者也有两份，`repair/author.rs` 和 `deliver/owners.rs` |
| `aigit-crosscheck` | `tell.rs`、`tell/deliver.rs`：该说的和说过的对账，记没送到的原因，过期撤回 |
| `aigit-bigfile` | `remind.rs`、`live.rs`：同上，再写一遍 |
| `aigit-park` | `handoff.rs` 把停下的修复交回 `aigit-test`。`upgrade.rs` 自己通知要适配的目录，记没送到的原因 |
| `aigit-dispatch` | 认 `aigit-test:repair:` 这个前缀，写死调用 `aigit test repair-check` |

后果有三个。测试插件成了修复的总管，停放也要经过它。通用的派工插件认得某一个插件的名字。同一条规则（目录没了怎么办、没装 agent 怎么办）要改四处。

## 四块分工

| 谁 | 回答什么 | 不再管 |
|---|---|---|
| 发现问题的插件（`test`、`crosscheck`、`bigfile`） | 哪里有问题，哪次改动引起的，怎样复查 | 找谁、说过没有、撤回、换人、超时 |
| `aigit-fix`（新，Go） | 这件事该谁处理，进行到哪了，解决了没有 | 判断问题真假，挑说话的时机，启动 agent |
| `aigit-agent` | 什么时候说，说到了没有，要不要叫醒 | 不变 |
| `aigit-card`、`aigit-dispatch` | 开卡，启动 agent，看着它做完 | 认识具体的问题来源 |

**留在原处的：**

- 主干冲突、读过的文件被改、落地被拒。`aigit-agent` 靠当场的读写记录和目录锁判断，移出去就要多传一遍状态。
- `aigit-message` 的消息和 `aigit-card` 的派工结果。它们有明确的收件人，送到就结束，没有“解决了没有”。
- 停下和放回的判定，仍是 `aigit-park` 的事。
- 重跑测试的执行（`problems/probe.rs`）。只有测试插件知道怎样复现。

## 接口

### 一、来源报上当前的全部问题

```sh
aigit fix sync --source test --json
```

标准输入是这个来源**眼下还成立的全部问题**。上次有、这次没有的，就是解决了，由 `aigit-fix` 撤掉待办并结束。来源不用再记说过什么。

```json
{"version":1,"seq":41,"main":"<判断时的主干提交>","items":[
  {"key":"api:209172c5","about":{"landing":"209172c5…"},"need":"fix",
   "text":"api 的 2 条测试失败……","paths":["src/api.rs"],"recheck":true},
  {"key":"notice:src/big.rs","about":{"change":"7f3a…"},"need":"know",
   "text":"这个文件过了行数上限……","paths":["src/big.rs"]}
]}
```

| 字段 | 含义 |
|---|---|
| `seq` | 来源自己递增的序号。比已收到的小就拒绝并回答 `stale`，避免慢的一轮盖掉新的 |
| `about` | 问题跟着什么走：一次落地、一个改动或一个目录。`aigit-fix` 由它找人 |
| `also` | 可选，合起来才出错时的另一次落地 |
| `need` | `know` 只需知道，`act` 本目录顺手处理，`fix` 要跟到解决 |
| `recheck` | 能不能复查。`fix` 且能复查的才会换人派修 |
| `checking` | 可选，正在重新核对，先别说。对应现有的[前提核对](../plus/agent/premise.md) |

三种 `need` 走同一套找人、送达、重试和撤回。差别只在没人处理时：`know` 和 `act` 一直等它碰到或回合结束，`fix` 会继续往下找人。

全量的范围是一个来源还开着的问题，数量随未解决的问题走，不随历史增长。待办内容和主干都没变时，沿用已经确认的待办。目录变动或上次没送到时重新找人。

### 二、来源回答修好没有

来源登记 `aigit-fix.recheck.<名字> = v1`，`aigit-fix` 需要时调用：

```sh
aigit-<名字> fix-recheck --json
```

标准输入给问题的 `key`、主干提交，落地前核对时再给候选提交。回答 `state`：`present` 还在，`gone` 没了，`unknown` 判不了。超时、出错都按 `unknown`，不当成修好。

### 三、别的插件接手

`aigit-park` 停下出错的落地后，“怎么交回”和“修好没有”由它说了算：

```sh
aigit fix take --by park --json      # 按来源落地接过一个问题，给出新的说明和文件
aigit fix release --by park --json   # 放回了、放弃了，或停下没有生效
```

接手时传 `origin`、`key`、`after`、说明和路径。结束时传同一个 `key`，放弃时加 `abandoned: true`。约定包括停下提交进了主干才生效、正在复验时派工等待。接手期间复查改问 `park`。回答里照旧给出已经参与的目录，供停放占住。

### 四、派工不再认名字

`aigit-dispatch` 声明 `aigit-dispatch.guard.<名字> = v1`。卡的来源键写着 `<名字>:<编号>`，开工前和落地前就问这一家还要不要做、候选行不行。`aigit-fix` 登记并实现它。其他插件要同样的核对，照样登记。

## 一个问题怎么走

```mermaid
stateDiagram-v2
    [*] --> waiting: 报上来
    waiting --> told: 作者这轮做完，仍未解决
    waiting --> assigned: 会话接不上，或两次落地合起来才坏，或时好时坏
    told --> assigned: 确认没送到，会话已经没了
    waiting --> stuck: 找不到人也派不出去
    waiting --> [*]: 不再成立
    told --> [*]: 不再成立
    assigned --> [*]: 不再成立
    stuck --> [*]: 不再成立
```

规则照搬[已确认的做法](../plan-native/failure-check-ai.md)，标了日期的两条是后来定的：

- 作者这一轮没结束就等，不提醒。结束后交给原会话。没启用派工时也一样（负责人 2027-01-01 定）。
- **交出去满 10 分钟还没修好，只报警，不打断**（负责人 2027-01-01 定）。修的人接着修，修好照常落地，问题仍算在他手上，不因为超时换人。`status` 里记 `overdue`，它不是一个单独的状态。
- 同一次落地引起的多个失败是一件事，只派一个。后来发现的加进去。
- 待办可能已经送到时不换人，等有了证据再说，避免两个人同时修。
- 先存下选了谁，再发卡。回执丢了，下次用同一个键重试，不会多开一张。
- 每次动手前重读主干，变了就重来。
- 超时和 `stuck` 都在 `aigit status` 报警。`stuck` 写明是没有可用宿主还是没装派工。

`aigit fix status --json` 列出每个问题的状态、交给了谁、卡号、从什么时候开始和卡在哪。

## 麻烦的情况

| 情况 | 怎么办 |
|---|---|
| 作者会话没了 | 派工会话先试续开，不行再开新卡。没启用派工就报警 |
| 两次落地合起来才坏 | 不找任何一方，直接派，卡上带两次落地。由来源在 `also` 写明 |
| 时好时坏 | 没有可靠的作者，直接派 |
| 问题来自别的机器 | 由落地所在的机器跟进。测试事实照现在的办法同步过去，那台的 `aigit-test` 报给它本机的 `aigit-fix`。本机只标 `elsewhere` |
| 目录已删除、没装 agent | 记原因并保留，条件恢复后重试 |
| 没装 `aigit-fix` | 来源照常检查和记录，问题仍在各自的 `status` 里报警，不影响落地 |
| `aigit-fix` 中途被杀 | 状态先落盘。底座下一次 `_tick` 从现状接着做 |
| 来源的状态坏了 | 不发空列表。空列表等于全部解决，会误撤待办 |

## 搬走和删掉

| 处 | 现在约多少行 | 之后 |
|---|---:|---|
| `aigit-test` 的 `repair.rs`、`repair/author.rs`、`repair/handoff.rs` | 1,080 | 删。归并失败和执行复查的部分留下 |
| `aigit-test` 的 `deliver.rs`、`deliver/owners.rs` | 640 | 删 |
| `aigit-test` 的 `notify.rs` | 480 | 只留拼说明文字的部分 |
| `aigit-crosscheck` 的 `tell.rs`、`tell/deliver.rs` | 650 | 只留选出该说什么 |
| `aigit-bigfile` 的 `remind.rs`、`live.rs` 里送话和撤回的部分 | 未细分 | 删 |
| `aigit-park` 的 `handoff.rs`，`upgrade.rs` 里的通知 | 未细分 | 换成 `take`、`release` 和 `sync` |

同时去掉 `aigit test repair-open`、`repair-close`、`repair-check`，以及测试库里的 `tells`、`held_tells`、`pending_tells` 三张表。`aigit-test.fixer` 改为 `aigit-fix.fixer`。不留旧入口，不迁移旧状态。行数是整个文件的，不等于净减少，新插件自己也要写代码。

## 怎么分步

每一步都能单独落地，步骤之间没有两套同时在跟同一个问题。

1. **主干测试失败（已实现）。** 写 `aigit-fix` 和派工的 `guard`，`test` 和 `park` 的交接一起换过去。两者共用同一份修复状态，拆开换会有一段时间两边各管一半。
2. **`crosscheck` 和 `bigfile`。** 只用到 `know` 和 `act`。
3. **`card watch --test-failed`** 改读 `aigit fix status`，避免同一个失败既自动派修又被规则再开一张卡。

`aigit-card` 已迁完，排队执行也已拆到 `aigit-run`。[拆分的先后](scheduling-split.md#先后)

### 第 1 步的接口细节

- `test` 在读快检和整套共用的数据库前取递增序号。一个读事务取得当前失败、块和测试消失警报，事务外报告。运行机和接收机都报告当前问题，`fix` 按落地归属标记 `elsewhere`。接收机采用运行机的检查结论，不在本地重跑共享测试。旧序号、相同序号和过期主干均回答 `stale`。
- 只传 `key` 无法在发卡后复现当时那一组失败。`test` 随问题附 `checks`，复查时带原检查项、`origin`、`assigned`、`flaky` 和上次的 `checked`。来源按主干和测试定义判断能否复用。传了候选就另答 `candidate`。只在复查期间释放跟进锁，排队结束后重新核对跟进记录，防止旧结论覆盖接手或新报告。
- 派工按落地归并。关派工时，单次落地里的不同文件可能各有作者，按块保留路径，由 `--to-responsible` 分送。两种路径都等原作者本轮结束。交出去的时间取第一次留下待办或成功发卡的时间。
- 各项停放可以独立放回。适配通知用 `park-<停放编号>` 分开报告，避免一项撤回另一项的待办。`take` 后复查问 `park`，`release` 后原卡能查到放回或放弃的结论。
- `aigit-fix` 由 `setup` 默认启用。测试库格式改为 5，取消三张送话表，`gone_alarms` 只保留问题和路径。原状态不迁移，旧测试库由[显式修复](../plus/test.md)保全后重建。

## 怎样算做对

- 现有黑盒测试的行为断言照旧通过，只改调用方式：`aigit-test/tests/repair.rs` 的 10 条（超时那条改成只报警、照常能落地）、`per_item_deliver.rs`，`aigit-park/tests/handoffs.rs`、`upgrades.rs`、`cross_machine.rs`，以及 `crosscheck`、`bigfile` 的送话测试。
- 新增：旧的一轮晚到不覆盖新的，发卡后回执丢失只开一张，来源状态坏了不误撤，拿掉 `aigit-fix` 后测试和落地照常。
- 用真实 agent 各走一遍：作者自己修好、原会话接着修、换人修、停下再放回。
- 量主干变坏到交出去的时间、`aigit status` 的用时，和换之前比。

## 第 1 步验证

2027-01-02，Mac，卡 `edf91703`。`repair` 15 项（含新增 5 项）、`per_item_deliver` 5 项、`handoffs`、`upgrades` 和 `cross_machine` 合计 19 项。超时用例把交出时间前移 601 秒，核对总状态报警、原卡开工和修好落地。用 Nextest 的 `ci` 配置单独重跑也通过（32.55 秒）。

临时中心用真实 Codex 修复 `api.txt`，按 `refs/aigit/main` 和文件核对。作者当轮修好 `396d64c → 5248e53`。原会话 `74a6be4 → 68e4afe`，手动向适配器输入回合事件，确认进行中为 `waiting`、结束后待办指向原会话，手动续开后复测通过。自动换人派卡 `f69be5d1`，`021c011 → 79514f8`，卡已关闭。停放 `094c0a0 → 65e2fe0`，手动续开作者会话交回版本，放回 `fc0bb6e`，保留 `api=new`。

同一组本机调试构建，作者回合已结束，用测试替身记录收件。每组 5 个新仓库，先测绿，再从坏落地命令返回计到前台主干测试返回且出现收件记录。`aigit status` 预热一次后取 5 次均值。表中为各组中位数，单位毫秒，包含起进程时间。

| 测量 | 改前 `74811598c` | 改后首轮（并行跑其他检查） | 改后单独复测 |
|---|---:|---:|---:|
| 坏落地到交出 | 652.21 | 1524.81 | 709.71 |
| `aigit status` | 73.21 | 153.04 | 70.99 |

## 考虑过、没选的

都是负责人 2027-01-01 定的。

| 做法 | 为什么没选 | 什么时候再想 |
|---|---|---|
| 没启用派工时立刻放进待办（原做法） | 打断手上的事，也可能已经修好了 | |
| 到时限就停下修复、不让它落地（原做法） | 快修好的也作废，还得重来。超时只说明慢，不说明错 | 真出现修不好又一直花额度的情况 |

时限先用 10 分钟，要不要按来源分开，用一段时间再看。

## 名字为什么这样定

原来暂叫 `aigit-followup`，没说清跟进什么，也容易和任务卡的 `--follows` 混。没选的：

| 名字 | 为什么没选 |
|---|---|
| `aigit-repair` | 现有的 `--repair` 是修 aigit 自己的数据 |
| `aigit-triage` | 只有分派的意思，没有盯到修好 |
| `aigit-assign` | 和 `aigit-dispatch` 分不清 |
| `aigit-issue` | 已经有了，管的是这次不修、先记下的问题 |
