# 读请求

全部 5 个读请求（`main`、`changes`、`events`、`queue`、`merge`）。每个请求顶层均必填 `"protocol": 2` 和 `"op"`；不认识的顶层或嵌套参数键、参数类型不对一律在打开中心前由 `request::check` 报 `usage`（`changes.ids` 数组内非字符串元素除外，逐项报 `usage`）。成功回答外层由 `aigit request` 附 `"ok": true` 与 `"protocol": 2`；顺手重算冲突等环节出了不挡路的错时，回答顶层附带可选 `warnings`（字符串数组）。

## `main`

读中心主干与摘要。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `on_disk` | bool | 否 | `false` | 为 `true` 时把 `last_event` 截到 `events_durable`、不刷盘 |

回答字段（内核返回 7 个键）：

| 字段 | 类型 | 含义 |
|---|---|---|
| `main` | string \| null | 当前主干 `refs/aigit/main` 提交号（完整 SHA） |
| `ref` | string | 固定 `"refs/aigit/main"` |
| `branch` | string | `aigit.main` 配置的分支短名 |
| `machine` | string | 本机中心的持久随机机器号（UUID） |
| `merge_rules` | string | 当前合并规则的 16 位十六进制 FNV-1a 指纹 |
| `last_event` | i64 | 最新事件序号（`on_disk: true` 时截到 `events_durable`） |
| `wanted` | i64 | 当前排着的条目数 |

命令行包装层 `aigit request` 在上述回答之上另补 `mirror` 对象（`main` 分支对齐状态，见 `../../core/main-branch.md`）；直接调用内核 `request::handle` 不含 `mirror`。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `changes`

在同一个存储快照里统一读改动，可按筛选组合并同快照附带事件。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `ids` | array（元素应为 string） | 与下五项至少填一 | 无 | 改动号或前缀列表（最多 1000 个）；非数组报 `usage`，数组内非字符串元素逐项返回 `usage` 错误而不整批拒绝；与 `open`/`all` 互斥 |
| `open` | bool（仅 `true`） | 同上 | `false` | 选全部开着的改动；与 `ids`/`all` 互斥 |
| `all` | bool（仅 `true`） | 同上 | `false` | 选全部改动（含已关闭）；与 `ids`/`open` 互斥 |
| `attached` | bool（仅 `true`） | 否 | `false` | 筛选本机中心仍附着工作目录且开着的改动（`attached=1` 且 `machine=本机` 且 `state='open'`） |
| `dir_id` | 非空 string | 否 | 无 | 筛选最近来自指定工作目录编号的改动 |
| `heads` | 非空 string[] | 否 | 无 | 筛选至少有一版 `head` 在列表中的改动 |
| `with` | string[] | 否 | `[]` | 附加明细，只认 `versions`、`conflicts`、`landings`、`queue`、`dir` |
| `events` | object | 否 | 无 | 同快照立即读事件，可写 `since`/`limit`/`kinds`/`exclude`/`on_disk` |
| `on_disk` | bool | 否 | `false` | 截断 `last_event`、`next` 与未落盘的 `opened_seq` 到 `events_durable`、不刷盘 |

作用域（`ids`/`open`/`all`，最多填一个）与筛选（`attached`/`dir_id`/`heads`）可自由组合（逻辑与，至少填一项）。不写作用域而只写 `dir_id` 或 `heads` 时查询范围包含已关闭改动；只写 `attached: true` 仅含开着的改动。

顶层回答：

- `changes`：改动数组。按 `ids` 查时按问的顺序一项一个；找不到、写法不对或非字符串元素的项为 `{"id":<原值>,"ok":false,"error","message","data"?}`（非字符串项报 `usage`、`message` 为 `"ids 里要写字符串"`）不连累其余项；`ids` 与筛选联用时，已有但不满足筛选条件的改动直接略过。其余查询按 `(created, id)` 升序。
- `main`（string \| null）：当前主干提交号。
- `last_event`（i64）：快照内最新事件序号（顶层 `on_disk: true` 或 `events.on_disk: true` 时截到 `events_durable`），不小于同回答内任意事件和 `opened_seq` 的序号。
- `events`、`next`：仅在请求带 `events` 时给出。带 `ids` 时只返回所命中且通过筛选的改动的事件，不含 `change_id IS NULL` 中心级事件（`ids` 为空或全部未命中/被滤掉时返回空列表）；`open`/`all` 或仅带筛选条件（`attached`/`dir_id`/`heads`，不写 `ids`）的查询返回中心全部事件（含 `change_id IS NULL` 中心级事件）。

`changes[*]` 单项字段（成功项）：

| 字段 | 何时给 | 类型与含义 |
|---|---|---|
| `ok` | `changes[*]` 总是 | `true`（`publish`/`close` 单项回答不含 `ok`） |
| `id` | 总是 | 完整改动号 |
| `title` / `name` / `who` | 总是 | 标题、作者名、三段名字对象 |
| `state` / `created` / `closed` / `close_reason` | 总是 | `open`\|`closed`、创建与关闭 Unix 秒（未关为 `null`）、关闭原因（未关为 `null`） |
| `opened_seq` | 总是 | i64 \| null：`opened` 事件序号（无或被 `on_disk` 截断为 `null`） |
| `behind` | 总是 | bool：最新版基线是否不等于当前主干 |
| `latest` | 总是 | 最新一版对象或 `null`（11 键：`commit`/`change`/`seq`/`tree`/`base`/`name`/`who`/`title`/`labels`/`created`/`head`，无顶层 `email`，邮箱在 `who.email`） |
| `first_base` | 总是 | string \| null：第 1 版的基线提交 |
| `latest_landed` | 总是 | bool：最新版是否已有未撤回落地 |
| `last_landing` | 总是 | `{"version","head","main_commit"}` 或 `null`（按主干位置 `(step_no, batch_ord)` 排序的最近一次未撤回落地，不随 `publish` 写入次序变化） |
| `last_entry_state` | 总是 | string \| null：最近一条 `land` 条目的现算 `state` |
| `version_count` / `conflict_count` / `landing_count` | 总是 | i64：总版本数、当前冲突数、未撤回落地数 |
| `versions` | `with` 含 `versions` | 全部版本对象数组（按 `seq` 升序，每项 11 键同 `latest`） |
| `conflicts` | `with` 含 `conflicts` | 当前冲突数组。与主干冲突 5 键：`with: null`、`with_who: null`、`paths`、`since`（i64）、`opened_seq: null`；与另一改动冲突 8 键：另含 `title`、`name`、`who`（与 `with_who` 同为对方作者），`with` 为对方改动号、`opened_seq` 为对方 `opened` 序号 |
| `landings` | `with` 含 `landings` | 本机已有版本且曾经生效的落地，每个提交一条，按主干位置升序；待认版本的落地和同一第一父步内落了又撤的不列，但本机落的（落地提交的 `Aigit-Machine` 是本机）照列：它在本机主干上生效过，比如本机落了又让路退回、之后被共有主干的合并带进同一步。每条带 `version`、`main_commit`、`live`、`reverted`（撤回提交或 `null`）、`who`、`head`。 |
| `queue` | `with` 含 `queue` | 最近一条 `land` 条目的 20 键对象（同 `queue` 单条）或 `null` |
| `dir` | `with` 含 `dir` | 工作目录对象或 `null`。`machine`/`path`/`git_dir`/`id` 四个均为空时返回 `null`，否则省略为空的键，始终含 `attached`（bool；关闭后及撤回重开未再发版时为 `false`）；`gone` 由命令行层 `aigit request` 补上 |

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`（`ids` 单项错误可为 `usage`[含歧义前缀 `data.candidates`]、`invalid`、`not_found`）。

## `events`

按序号读事件流（开头照统一规则核对主干并同步合并规则）。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `since` | i64 | 否 | `0` | 只读 `seq > since` 的事件 |
| `limit` | i64 | 否 | `1000` | 最多返回条数，钳制到 `[1, 100000]` |
| `change` | string | 否 | 无 | 改动号或前缀；同时返回该改动事件与 `change_id IS NULL` 中心级事件 |
| `kinds` | string[] | 否 | `[]` | 只保留这些种类（空列表等同不筛选） |
| `exclude` | string[] | 否 | `[]` | 跳过这些种类（与 `kinds` 可同时写） |
| `on_disk` | bool | 否 | `false` | 只读 `seq <= events_durable` 的事件且不刷盘 |
| `wait_ms` | i64 | 否 | `0` | 没有匹配项时最多等多少毫秒，非负。省略、零或 `null` 立即读一次 |

仅单独的 `events` 请求支持等待。等到匹配项就返回，到时再核对一次，仍无匹配项则返回空数组和当前游标。流式调用按行顺序处理，等待期间该连接的下一条请求也要等。调用方按回答的 `next` 续读。

回答：`{"events": [{"seq","time","kind","change","data"}], "next": i64}`。使用 `kinds`/`exclude` 且返回条数少于 `limit` 时，`next` 越过已落盘的跳过事件（不超过 `events_durable`）。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`（含歧义 `change` 前缀 `data.candidates`）、`invalid`、`not_found`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。

## `queue`

读队列条目。不论列出活跃条目、全部条目还是按 `entry` 查单条，开头均核对主干并先尝试跑一趟 `pass`（队列为空时不拿 `queue.lock`，锁忙或被祖先进程持有时跳过 `pass` 直接读）。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `all` | bool | 否 | `false` | `false` 只列排着的条目，`true` 含已结束；与 `entry` 互斥 |
| `entry` | i64 | 否 | 无 | 只查这一条；与 `all: true` 互斥 |
| `on_disk` | bool | 否 | `false` | 为 `true` 时回答返回前不触发事件落盘（不改变条目结果，也不跳过开场核对与 `pass`） |

回答总是 `{"entries": [...]}`（按 `entry` 查也是单元素数组；列表按 `entry` 升序）。

每条有以下 20 个键：`entry`（i64 \| null）、`kind`（`land`\|`revert`\|`rollback`）、`change`（string \| null）、`version`（string，退回为空串）、`message`（string）、`state`、`reason`（string，未结束为 `""`）、`detail`（object \| null）、`candidate`（string \| null）、`main`（string \| null，做候选或结算时的主干）、`attempts`（i64，做过几次候选）、`enqueued`（i64）、`ended`（i64 \| null）、`reverts`（string \| null）、`to`（string \| null）、`upto`（string \| null）、`files`（i64）、`head`（string \| null）、`who`（Who \| null）、`checks`（数组）。

`state` 共 6 种：`queued`（排着，无 `pending` 结论）、`waiting`（排着，至少一个必需检查程序的生效结论是 `pending`）、`landed`、`rejected`、`noop`、`canceled`。前两种读时现算，两种条目的 `outcome` 均为空。

`checks[*]` 对应当前配置的每个必需检查程序（`hooks/pre-land` 排最先且 `by` 为 `"pre-land"`，后接 `aigit.preLand`），每项固定 9 个键：`by`（string）、`decision`（`pass`\|`fail`\|`pending`\|`null`）、`about`（`candidate`\|`version`\|`null`）、`commit`（string \| null）、`message`（string，无结论为 `""`）、`paths`（string[] \| null）、`auto`（bool）、`infra`（string \| null）、`time`（i64 \| null）。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`not_found`、`no_main`、`bad_ref`、`git`、`db`、`io`。

## `merge`

按内核唯一三方合并规则与缓存做一次合并。

| 参数 | 类型 | 必填 | 默认值 | 含义 |
|---|---|---|---|---|
| `tree` | string | 是 | 无 | 我方树（提交或树号） |
| `base` | string | 是 | 无 | 基础提交或树号；带 `change` 时要是提交（给树号报 `usage`） |
| `change` | string | 否 | 无 | 改动号或前缀；给定时按已落地有效基线规则算 `base_tree` |
| `version` | 非空 string | 否 | 无 | 须同时带 `change`（否则报 `usage`）：`tree` 只带着这个改动到这一版为止的内容，有效基线只认这一版及更早版本的落地（不是该改动的版本报 `not_found`）。省略时认该改动任何一版的落地 |
| `theirs` | 非空 string | 否 | 无 | 对方提交或树号；省略时用当前主干。短号和引用名先解析成完整提交号；和 `change` 一起给、且是主干位置表中的提交时，这个改动的落地和撤回按该提交可达的历史算（`../../core/merge.md`） |
| `on_disk` | bool | 否 | `false` | 为 `true` 时回答返回前不触发事件落盘（不改变合并结果，也不跳过开场核对） |

回答固定 6 键（带与不带 `theirs` 开头均核对主干）：`main`、`main_tree`、`theirs_tree`（省略 `theirs` 时等于 `main_tree`）、`base_tree`、`tree`、`conflicts`（string[]）。

会报的错码：`reconcile`（核对时队列无法前进）、`protocol`、`usage`、`invalid`、`not_found`、`path`、`no_main`、`bad_ref`、`git`、`db`、`io`、`nested`。
