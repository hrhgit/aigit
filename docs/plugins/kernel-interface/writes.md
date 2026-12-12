# 写请求与 `expect`

全部 7 个写请求（`publish`、`close`、`enqueue`、`cancel`、`verdict`、`advance`、`connect`）。每种写按内容幂等，不再认 `request_id`；顶层必填 `"protocol": 2` 和 `"op"`，不认识的顶层或嵌套参数（含写请求传 `on_disk` 及不认识的 `expect`/`publish.dir`/`who` 键）、类型不对或旧参数一律在打开中心前由 `request::check` 报 `usage`。条件写统一经 `expect` 对象。

## `publish`

记下改动的一个版本提交。基线、作者三段名字与标签从提交本身解析。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `change` | 8..=64 位小写 hex | 是 | 无 | 改动号（不做前缀解析） |
| `commit` | string | 是 | 无 | 版本提交号（须恰好 1 个在主干历史上的父提交、末尾含 `Aigit-Change`） |
| `expect` | object | 否 | 无 | 仅认 `latest`（string \| null）：该改动当前最新版须等于它（首版写 `null`） |
| `title` | string | 否 | 提交首行 | 改动标题（后续版非空时更新 `changes.title`） |
| `dir` | object \| null | 否 | `null` | 工作目录对象，允许键 `machine`/`path`/`git_dir`/`id`（各为 string \| null） |
| `head` | string \| null | 否 | `null` | 工作目录当时的 `HEAD` 提交号（空串视作 `null`） |

回答：单项改动对象（字段同 `reads.md` 的 `changes[*]`，不含 `ok`/`versions`/`dir`，固定带 `conflicts`/`landings`/`queue`），加顶层 `main`（string \| null）与 `added`（bool，新记一版为 `true`，同提交幂等重发为 `false`）。若主干历史里已有落这一版的记录（`trunk_landings`），在同一次写入里按改动索引 `trunk_landings_change` 查出（不扫 git 历史）：每笔仍生效的落地各发一次 `landed`；早已被撤回的不发 `landed`/`reverted`。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`invalid`（基线不在主干带 `data: {"base","main"}`）、`submodule`（`data: {"paths"}`）、`bad_name`、`path`、`closed`、`changed`（`data: {"latest"}`）、`no_main`、`bad_ref`、`not_found`（版本提交不存在）、`git`、`db`、`io`、`nested`。

## `close`

关闭改动，并在 `queue.lock` 内取消它排着的 `land` 条目（不取消 `revert` 条目），发 `canceled` 与 `closed` 事件，清理涉及它的冲突。已关闭改动幂等返回并清 `changes.attached = 0`。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `change` | string | 是 | 无 | 改动号或前缀 |
| `reason` | string | 否 | `"closed"` | 关闭原因 |
| `expect` | object | 否 | 无 | 仅认 `queued: false`：要求没有排着的 `land` 条目。 |

回答：同 `publish` 的单项改动对象加顶层 `main`（不含 `added`）。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`（含歧义前缀 `data.candidates`）、`invalid`、`not_found`、`changed`（`data: {"queued": true}`）、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `enqueue`

排入一条 `land`、`revert` 或 `rollback` 条目，三种写法互斥且必选其一：

| 模式 | 必填参数 | 可选参数 |
|---|---|---|
| 落一版（`land`） | `change`（支持前缀）、`version`（版本提交号） | `message`（string，默认 `""`）、`files`（>=0 整数，默认 `0`）、`expect.queue`（下述快照或 `null`） |
| 撤回一次落地（`revert`） | `revert`（主干够得着历史上的落地提交，按该提交本身是否已被直接撤回判定；按改动撤回由调用方先查 `changes`） | `message`（默认 `""`）、`who`（三段名字对象，省略用本机身份） |
| 退回到某个提交（`rollback`） | `to`（第一父提交线上的提交）、`expect.main`（当前主干，**必填**） | `message`（默认 `""`）、`who`（三段名字对象） |

主干够得着的落地都能按提交撤回，包括待认版本的落地（别的机器落的、版本还没到本机），和 `rollback` 一样；撤回提交经主干到了落地的那台机器，那边照常记已撤回并重开改动。不在 `trunk_landings` 里的提交报 `not_found`。

相同请求在排时沿用原条目，按现行规则复核候选。上次同主干上的合并冲突或空改动，只有重判的结局和明细仍一致才复用。已取消的条目保持原状。

三种的 `message` 末段若整段是尾注（`Key: value`，键只含字母、数字和 `-`），内核的 `Aigit-*` 尾注接在这一段里，和 `git commit --trailer` 一样，`git interpret-trailers` 读得到调用方的尾注；这一段用了内核写的键（不分大小写）就仍隔一空行，内核不读它。

`land` 可带 `expect.queue`。取 `changes` 的 `with:["queue"]` 所见最近一次落一版的条目，只保留 `entry`（正整数）、`version`（提交号）和 `state`（条目状态）三个字段。尚无条目用 `null`。在 `queue.lock` 内比较，原位换版、取消、结局变化或出现了新条目都报 `changed`，`data.queue` 返回实值。省略这个条件则按现状请求。

重试时，先查到队列为空，另一方排入后又取消，单看还有没有条目在排无法发现这次取消。用 `expect.queue` 可以让这次重试停住。另一种用途是在界面上确认某行后提交，有人已经在原位换版时，让操作者先看到新版本。该条件只检查最近的落地条目，不能用来判断工作树是否变化。

`revert` 不支持任何 `expect` 键。三种之间不混用参数：`land` 带 `who` 报 `usage`（落地记的是这一版的作者），`revert` 和 `rollback` 带 `files` 报 `usage`，不再静默丢掉。

回答：单个条目对象（同 `reads.md` 的 `queue` 单条，不包 `entries`）。若该版已被外部直接落地且库里无对应队列行，返回合成 `landed` 条目（`entry: null`、`attempts: 0`、`candidate` 为该落地提交、`main` 为落地提交的第一父[落地前主干，根提交为 `null`]、`who` 取 `trunk_landings` 表所记作者）。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`invalid`、`not_found`、`closed`、`replaced`（`data: {"by","version"}` 或 `{"landed","version"}`）、`reverted`（`data: {"landing","by"}`）、`changed`（`data: {"main"}`）、`empty`、`not_on_main`（`data: {"to","main"}`）、`bad_name`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `cancel`

在 `queue.lock` 内取消一条排着的条目，清其候选结论与候选引用并发 `canceled` 事件。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `entry` | i64 | 是 | 无 | 队列条目号 |
| `expect` | object | 否 | 无 | 仅认 `version`（string \| null）：该条目当前版本须等于它（`revert`/`rollback` 视作 `null`）；无论条目是否已结束均先核对，不符报 `changed` |

无论条目是否已结束（含 `landed`、`rejected`、`noop`、`canceled`），带 `expect.version` 时均先核对，不符报 `changed`（`data.version` 给出当前版本或 `null`）；相符或未带时，对已结束条目幂等返回该条目现状（`ok: true`，不报 `cannot_cancel`；`cannot_cancel` 只由命令行 `aigit queue cancel` 包装）。

回答：单个条目对象。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`not_found`、`changed`（`data: {"version"}`）、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `verdict`

写下或撤掉一个检查程序对某个提交的结论。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `by` | 非空无换行 string | 是 | 无 | 检查程序名（`hooks/pre-land` 为 `"pre-land"`） |
| `commit` | 非空 string | 是 | 无 | 目标提交号（候选、版本或主干提交） |
| `decision` | string \| null | 是 | 无 | `"pass"`、`"fail"`、`"pending"`，或 `null`（撤掉自己说过的话） |
| `message` | string \| null | 否 | `""` | 说明文字 |
| `paths` | string[] \| null | 否 | `null` | 涉及文件路径列表 |
| `auto` | bool \| null | 否 | `false` | `pending` 时是否由检查程序自动收尾 |
| `infra` | string \| bool \| null | 否 | `null` | 环境故障种类（`true` 折算 `"infra"`，`false`/`""`/`null` 为无） |
| `expect` | object | 否 | 无 | 仅接受空对象或 `null`。 |

当前主干未变时先复核目标候选，再判断 `used`，写完才进行全队列扫描。合并规则变化时仍按这一次核对的目标处理。

同一 `(by, commit)` 后写覆盖先写。内核仅对认得的提交落库：已记版本、主干第一父线上的提交、`trunk_landings` 记录、或排着的条目的当前候选；其余（旧候选、不存在提交）收下不记、不报错。写 `pending` 时对匹配的排着的条目发 `waiting` 事件。

回答：`{"used": bool, "by": string, "commit": string, "decision": string | null}`。`used` 在写入前的核对态计算：该提交是不是任一排着的条目的候选或 `land` 版本（对主干提交落库时 `used` 为 `false`）；`commit` 为解析后的完整 SHA，找不到提交时原样返回入参。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `advance`

把队列外用 git 做的提交并进主干（主干只往前加）。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `commit` | string | 是 | 无 | 要并进主干的提交（须已在仓库里） |
| `expect` | object | 否 | 无 | 仅认 `main`（string，不能为 `null`）：当前主干须包含该提交（祖先检查） |
| `merge` | bool | 否 | `false` | 主干不在 `commit` 第一父提交线上时，为 `true` 才做合并提交（否则报 `not_fast_forward`）；与 `shared: true` 互斥（报 `usage`） |
| `shared` | bool | 否 | `false` | 共有主干推进：动主干引用前先校验 `main..commit` 的提交、树与文件对象齐全（缺失报 `git` 且主干不动，内置 git 库与纯 git 结果一致）；不拒收带落地说明行的提交；只要 `commit` 是当前主干的后代就直接前进到它，不要求主干在第一父提交线上、不做合并提交（非后代报 `not_fast_forward`）；与 `merge: true` 互斥 |
| `message` | string | 否 | `"并入 <前12位>"` | 合并提交说明 |
| `who` | Who \| null | 否 | 本机身份 | 合并提交作者（三段名字对象） |

传完整提交号时，中心可在队列锁外检查本地对象。拿锁后重新核对主干和目标，仍按当前主干决定能否推进。缺少对象时报错，不触发部分克隆的远端下载。

回答：`{"main": string, "from": string, "advanced": bool, "merged": bool}`。主干已包含 `commit` 时不动（`advanced: false`、`merged: false`），仍跑一遍 `pass`。注意：返回前会在同一把 `queue.lock` 内继续跑 `pass`，若队列里有可落条目，回答里的 `main` 可能已经越过 `commit`（甚至 `advanced: false` 时 `main != from`）。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`not_found`、`changed`（`data: {"main"}`）、`landing_outside`（`data: {"commits","main"}`）、`not_fast_forward`（`data: {"main"}`）、`unrelated`（`data: {"main"}`）、`conflict`（`data: {"paths","main"}`）、`main_moved`、`bad_name`、`path`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `connect`

向事件流写入一条 `dir_connected` 事件并落盘，不存别的状态。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `dir` | 非空 string | 是 | 无 | 工作目录绝对路径 |
| `dir_id` | 非空 string \| null | 否 | `null` | 工作目录编号 |
| `expect` | object | 否 | 无 | 仅接受空对象或 `null`。 |
| `branch` | 非空 string \| null | 否 | `null` | 分支名（分离 HEAD 为 `null`） |

回答：`{"seq": i64}`（`dir_connected` 事件序号，已落盘）。会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `expect` 条件写细则

带条件的写统一放在顶层 `expect` 对象里（省略或 `null` 表示不带条件，非对象或写了该请求不认的键报 `usage`）。条件不符报 `changed`，`data` 用和 `expect` 相同的键给出当前值（不另报 `not_found`）。

| 请求 | 允许的键 | 类型 | 核对规则 |
|---|---|---|---|
| `publish` | `latest` | string \| null | 改动当前最新版精确相等（尚无版本写 `null`） |
| `close` | `queued` | 仅 `false` | 改动没有排着的 `land` 条目（写 `true` 报 `usage`） |
| `enqueue`（`land`） | `queue` | object 或 null | 当前改动最近一次落一版的条目号、版本和状态都相同，或都不存在 |
| `enqueue`（`to`） | `main` | string（必填） | 与当前主干精确相等（`null` 报 `usage`） |
| `advance` | `main` | string | 是当前主干或其祖先（`null` 报 `usage`） |
| `cancel` | `version` | string \| null | 该条目当前版本精确相等（无论是否已结束均核对；`revert`/`rollback` 视作 `null`） |
| `enqueue`（`revert`）、`verdict`、`connect` | 无 | 仅允许省略/`null`/`{}` | 写任何键报 `usage` |
