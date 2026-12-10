# 目标接口（计划第 2、5 步的设计）

`plan.md` 做完以后内核对外的样子。现在的接口在 `plugins/kernel-interface.md`，每一轮改到哪，那一页就跟着改到哪；全部做完，这一页删掉。

## 三类来往

- **读现状**：一次读是一个快照。
- **带条件地写**：每种写都是“摆成某个样子”，同样的话再说一遍结果一样；要防着别人先动了，就带上自己看到的样子（`expect`）。
- **等变化**：事件按序号读（`events`），或者登记了被告诉（`on-event`）。这一类不变。

## 请求

十六个并成十二个。

| 现在 | 以后 | 变了什么 |
|---|---|---|
| `main` | `main` | 去掉 `lands`；加 `wanted`（还没结束的想落有几条） |
| `status`、`show`、`changes`、`latest` | `changes` | 一个请求，选哪些改动、筛选（`attached`、`dir_id`、`heads`）和要哪些部分都是参数 |
| `queue`、`entry` | `queue` | 一个请求；每条想落带着候选和各个检查的结论 |
| `events` | `events` | 不变 |
| `merge` | `merge` | 加可选 `theirs`（提交或树；不给就是当前主干） |
| `publish` | `publish` | `previous` 换成 `expect` |
| `close` | `close` | `unless_queued` 换成 `expect` |
| `enqueue`、`revert` | `enqueue` | 落地、撤回、退回是同一种请求的三种写法 |
| `cancel` | `cancel` | 去掉 `if_request` |
| `retry` | 没有了 | 重问是命令行自己再问一次检查的程序 |
| 没有 | `verdict` | 检查的程序写结论 |
| `advance` | `advance` | 去掉 `rewind`、`landings`、`why`；`base` 换成 `expect` |
| 没有 | `connect` | 记一个 `dir_connected` 事件（`dir`、`dir_id`、`branch`），落盘后回答事件序号 |

顶层的 `request_id` 没有了（原因见 `plan-queue.md` 的“重复请求和断电”）。协议号 `protocol` 提到 2：旧名字不留别名，仓库里调用的地方同一轮改完。

### `changes`

选哪些：`ids`（一组改动号）、`open: true`（开着的）、`all: true`（全部）最多写一个，另可配筛选 `attached: true`（本机仍接着工作目录）、`dir_id`（指定工作目录）、`heads`（至少有一版的 `head` 在这组提交里），可以组合，意思是都满足。要哪些部分：`with` 里列名字，没列的不算、不给（`dir` 另带 `attached`）。

- 不管怎么选，每个改动的样子都一样。
- 一个名字只有一个意思：带 `with` 才给的清单用复数名（`versions`、`conflicts`、`landings`），个数另叫 `version_count`、`conflict_count`、`landing_count`；最新一版叫 `latest`，最近一次还算数的落地叫 `last_landing`，这个改动的那条想落叫 `queue`，来源目录叫 `dir`。
- 可以带 `events`，在同一个快照里把事件一起读出来（现在 `status` 的用法）。

### `queue`

选哪些：不带参数是还没结束的，`all: true` 连结束了的，`entry` 是单独一条。每条有：号 `entry`、种类 `kind`、改动、版本、排上的时间 `enqueued`、谁请求的、状态 `state`、候选 `candidate` 和做候选时的主干 `main`、`checks`（要的每个检查一项：名字、结论、说的是候选还是版本、原话、文件、时间）、结束了的有 `reason` 和 `detail`。

状态只有这几个：`queued`（等着）、`waiting`（有检查说还在看）、`landed`、`rejected`、`noop`、`canceled`。前两个是读的时候按结论算出来的，库里只记“还没结束”。`asking`、`landing` 没有了。

### `enqueue`

三种写法，带哪组参数就是哪种：

- `change` 加 `version`：落这一版。
- `revert`（一次落地的提交）：撤回它。要撤回“这个改动最近那次落地”的，调用的人先用 `changes` 查出是哪一次。
- `to`（主干上的一个提交）：把主干退回到它。要带 `expect.main`，它就是要退的范围到哪。

### `verdict`

`{"op":"verdict","by":"<检查的名字>","commit":"<候选或版本的提交>","decision":"pass|fail|pending"}`，可以带 `message`、`paths`、`auto`、`infra`。同一个 `by` 对同一个提交后说的盖掉先说的；`decision` 写 `null` 是撤掉自己说过的话。内核只记对版本、主干上的提交、没结束的想落的候选说的；别的提交收下不报错、不记。回答里 `used` 说这个提交现在是不是哪条没结束的想落的候选或版本。

### `expect`

每种写都可以带 `expect`，一个对象，写着调用的人看到的样子。对不上就不做，错误码 `changed`，`data` 里是现在的样子（键和 `expect` 里的一样）。写的是一个不存在的提交，也算对不上，不另报 `not_found`。

| 请求 | 能写的键 | 意思 | 原来的写法 |
|---|---|---|---|
| `publish` | `latest` | 这个改动的最新版是它（还没有版本写 `null`） | `previous`，错误码 `stale` |
| `close` | `queued` | 写 `false`：这个改动没有还没结束的想落 | `unless_queued`，对不上时不报错也不关 |
| `enqueue`（`to`） | `main` | 主干是它（退回时必带） | `upto`，错误码 `upto_stale` |
| `advance` | `main` | 主干是它，或者是它的后代（照原来 `base` 的意思：我看过的主干没被换掉） | `base`，错误码 `rewound` |
| `cancel` | `version` | 这条想落排的还是这一版 | 没有 |

不认识的键报 `usage`，不悄悄放过。

## 配置

- 没有了：`aigit.landHere`、`aigit.landingsFrom`。
- 换了读它的人：`aigit.hookTimeout`、`aigit.reaskAfter`、`aigit.queueAlarm` 由命令行这一层读（起程序、重问、报警都搬到了内核外面）。名字和默认值不变。
- `aigit.mainHook` 只管 `post-commit` 一个钩子（`reference-transaction` 钩子随“主干只往前加”去掉）。

## 事件

种类不变的：`opened`、`version`、`conflict_found`、`conflict_cleared`、`branch_apart`、`enqueued`、`candidate`、`waiting`、`landed`、`reverted`、`rejected`、`noop`、`canceled`、`closed`、`main_advanced`、`dir_connected`。

- `waiting`：有检查对候选或者对版本说了还在看时记。
- `main_advanced` 的 `rewritten`：只有人绕过 aigit 直接改主干引用时才是 `true`。
- 没有了：`landings_dropped`、`queue_alarm`；`enqueued` 里的 `request_id`、`reask`；`waiting` 里的 `ask_cancel`。

## 表

以后内核的表（十二张）：`changes`、`versions`、`landings`、`reverted`、`queue`、`verdicts`、`conflicts`、`stale`、`merges`、`diffs`、`events`、`meta`。命令行自己的记号另放一个小库（见 `plan.md` 第 3 步）。

- 并掉的：`origins` 进 `changes`，`reverts`、`rollbacks` 进 `queue`。
- 删掉的：`dropped`、`claims`、`requests`、`asked`、`withdrawn_requests`、`queue_holders`、`queue_hook_answers`（换成 `verdicts`）。

数据目录的格式号提到 2。旧中心怎么过来，全部改完以后写一处升级的代码，注明删除条件；在那之前新程序不认旧中心，并说清原因。
