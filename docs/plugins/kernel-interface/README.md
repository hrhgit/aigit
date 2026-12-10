# 内核接口清单

内核是管主干的程序库，给命令行和插件调，分三类来往：

- **读现状**：除 `main`、`merge` 外，单次库读走同一个 WAL 快照；`changes` 可同快照附带事件。
- **带条件地写**：每种写按内容幂等，不再使用 `request_id`；防并发覆盖统一用 `expect` 对象。
- **等变化**：事件按序号读（`events`），或登记 `on-event` 被推送。

协议号现为 `2`（顶层必填 `"protocol": 2`，不留旧别名）。命令行经 `aigit request` 原样转发请求给内核：发请求前不做命令行自己的顺手动作（不对齐 `main` 分支、不关已消失目录的改动、不登记事件游标）；回答外层由 `aigit request` 补上 `protocol: 2` 和 `ok: true`（出错时 `ok: false`），并仅为 `main` 补 `mirror`、为 `changes` 补 `dir.gone`（`advance` 推进主干后命令行同步对齐一次 `main` 分支）。

所有请求在顺手重算冲突等环节出了不挡路的错时，回答顶层附带可选的 `warnings`（字符串数组）；没有时不带此键。不认识的参数或 `with`/`expect` 键一律报 `usage`。新增或删改任何接口前先过 `AGENTS.md` 的三问；命令行和内核的固定边界记在 `../../core/kernel-line.md`。测试 `crates/aigit/tests/kernel_interface.rs` 自动核对下表的请求 `op` 与 `aigit.*` 配置键和代码一致。

## 各页

| 篇 | 讲什么 |
|---|---|
| `reads.md` | 5 个读请求（`main`、`changes`、`events`、`queue`、`merge`）的参数、回答字段与错码 |
| `writes.md` | 7 个写请求（`publish`、`close`、`enqueue`、`cancel`、`verdict`、`advance`、`connect`）与 `expect` 细则 |
| `events.md` | 全部 15 种事件的触发条件与字段总表 |
| `errors.md` | 内核全部错误码与 `data` 字段总表 |

## 请求（`op`）

| `op` | 做什么 | 谁在用 |
|---|---|---|
| `main` | 读主干、最新事件序号 `last_event`、排着的条目数 `wanted`、机器号 `machine`、合并规则指纹 `merge_rules`（`mirror` 由命令行层补） | `aigit-web`、`aigit-readfs`、`aigit-setup`、`aigit-plugin-kit`、命令行 |
| `changes` | 统一读改动：按 `ids`、`open: true`、`all: true`（最多一个）及筛选 `attached: true`、`dir_id`、`heads` 组合查询（AND），按 `with` 附明细，可同快照带 `events` | `aigit-plugin-kit`（供 `aigit-agent`、`aigit-bigfile`、`aigit-crosscheck`）、命令行（`aigit-web` 经 `ls`/`show`） |
| `events` | 按序号、`change`、`kinds`/`exclude` 读事件，交出前保证序号已落盘（`on_disk: true` 只读已落盘不刷盘） | 命令行（`events`/`plugin run`；`aigit-plugin-kit`、`aigit-web` 等经 `aigit events`） |
| `queue` | 列出排着的条目或全部条目（`all: true`），或按 `entry` 查单条；每条带 `checks` 与现算的 `state` | `aigit-web`、命令行（`queue ls`/`queue wait`/`queue run`/`queue retry`） |
| `merge` | 按内核唯一合并规则和缓存做三方合并；可带可选 `theirs`（提交或树），省略时用当前主干 | 命令行（`sync`/`merge`/重放与接上版本） |
| `publish` | 记下改动的新版本、基线、标题、标签、工作目录 `dir` 与 `head`；支持 `expect.latest` | 命令行（`publish`/`sync`/`land`；`aigit-agent` 等经命令行） |
| `close` | 关闭改动并在 `queue.lock` 内取消它排着的 `land` 条目；支持 `expect.queued: false` | 命令行（`close`/`abandon`/自动收尾与消失目录清理） |
| `enqueue` | 排入条目：落一版（`change`+`version`，可带 `files`）、撤回一次落地（`revert`）、或退回到某个提交（`to`+必填 `expect.main`） | `aigit-agent`、`aigit-web`、命令行（`land`/`revert`） |
| `cancel` | 取消尚未结束的条目（按 `entry`，支持 `expect.version`）；已结束的直接返回现状 | 命令行（`queue cancel`；`aigit-web` 经命令行） |
| `verdict` | 写下或撤掉（`decision: null`）一个检查程序对某个提交的结论（`pass`/`fail`/`pending`）；回答 `used` 并看一遍队列 | 命令行（`queue run`/`queue retry`）、外部检查程序 |
| `advance` | 把队列外用 git 做的提交并进主干（主干只往前加），支持 `expect.main` | 命令行（`mirror::intake`） |
| `connect` | 记一个 `dir_connected` 事件（`dir`、可选 `dir_id` 与 `branch`），落盘后回答事件序号 `seq`；不存别的状态，重复发重复记 | 命令行（`aigit connect`） |

`connect` 放进内核的理由：事件只有内核这一条流，“一个工作目录接上了中心”是中心的事实，订它的程序不止一个。

## 核对主干、排队与落盘

以下按当前代码逐个请求列出：

| `op` | 开头核对主干 / 同步合并规则 | 跑排队（`queue::pass`） | 回答交出前落盘与 `on_disk` |
|---|---|---|---|
| `main` | `reconcile`（核对主干并同步规则） | 主干动了且有排着的条目时跑 | `last_event` 刷到 `events_durable`；`on_disk: true` 截断不刷盘 |
| `changes` | `reconcile`（核对主干并同步规则） | 主干动了且有排着的条目时跑 | `last_event`/`next`/`opened_seq` 刷盘；顶层或 `events.on_disk: true` 截断不刷盘 |
| `events` | 不核对，不同步规则 | 不跑 | `next` 刷盘；`on_disk: true` 只读已落盘不刷盘 |
| `queue` | 仅带 `entry` 时 `reconcile`；列表不核对 | 仅带 `entry` 且主干动了且有排着的条目时跑 | 不交事件序号，不刷盘；不接受 `on_disk` |
| `merge` | 缺 `theirs` 或带 `change` 时 `reconcile`；带 `theirs` 且无 `change` 仅同步规则 | 仅核对分支主干动了且有排着的条目时跑 | 不交事件序号，不刷盘；不接受 `on_disk` |
| `publish` | `reconcile`（核对主干并同步规则） | 主干动了且有排着的条目时跑 | 按回答里的 `opened_seq` 刷盘（首版刷盘，后续版若 `opened_seq` 已落盘则不刷）；`on_disk: true` 截断 `opened_seq` 不刷盘 |
| `close` | 同步规则，持 `queue.lock` 跑 `record_main` | 主干动了且有排着的条目时写前跑 | 状态变更或取消条目时 `hand_out` 刷盘；不接受 `on_disk` |
| `enqueue` | 同步规则，持 `queue.lock` 跑 `record_main` | 写前总是跑，有变更时写后跑 | 有变更 `hand_out` 刷盘，无变更 `ensure_events_durable` 刷盘；不接受 `on_disk` |
| `cancel` | 同步规则，持 `queue.lock` 跑 `record_main` | 主干动了且有排着的条目时写前跑 | 取消成功时 `hand_out` 刷盘；不接受 `on_disk` |
| `verdict` | 同步规则，持 `queue.lock` 跑 `record_main` | 写前、写后总是跑 | 不刷盘（回答不含事件序号，未调 `hand_out`）；不接受 `on_disk` |
| `advance` | 同步规则，持 `queue.lock` 跑 `record_main`（最多 5 轮） | 主干有新提交且有排着的条目时写前跑；推进或已在主干后跑 | `durable_to(last_event)` 刷盘；不接受 `on_disk` |
| `connect` | 不核对，不同步规则 | 不跑 | `hand_out` 刷盘后返回 `seq`；不接受 `on_disk` |

## 配置（`aigit.*`）

共 21 项，全部存在 git 配置里且各有默认值。其中**仅 5 项由内核读取**（`aigit.main`、`aigit.name`、`aigit.email`、`aigit.machineName`、`aigit.preLand`），其余 **16 项只由命令行读取**，内核不读：

| 配置项 | 谁读 | 做什么 | 默认值 |
|---|---|---|---|
| `aigit.main` | 内核、命令行 | `main` 分支对应的 git 分支名 | `aigit init` 所在分支（未设时 `main`） |
| `aigit.name` | 内核、命令行 | 版本的作者名 | git `user.name` 或登录名 |
| `aigit.email` | 内核、命令行 | 版本的作者邮箱 | git `user.email` 或 `<name>@aigit.local` |
| `aigit.machineName` | 内核 | 这台机器给人看的名字（三段名字的机器段） | 本机主机名 |
| `aigit.preLand` | 内核、命令行 | 落地前要看结论的检查程序名列表（多值） | 空 |
| `aigit.hookTimeout` | 命令行 | 排队的后台程序运行 `pre-land` 程序单次超时秒数 | `3600` |
| `aigit.reaskAfter` | 命令行 | 排队的后台程序对 `pending` 结论过多少秒重问（`0` 不重问） | `600` |
| `aigit.queueAlarm` | 命令行 | `aigit status` 现算报警：排上队超过多少秒列出（`0` 不报） | `1800` |
| `aigit.onEvent` | 命令行 | 接收事件投递的插件名列表（多值） | 空 |
| `aigit.eventTimeout` | 命令行 | `on-event` 单次投递超时秒数 | `60` |
| `aigit.eventRetry` | 命令行 | `on-event` 失败后首次退避重试秒数（指数加倍至一小时） | `60` |
| `aigit.status` | 命令行 | `aigit status` 询问情况的插件名列表（多值） | 空 |
| `aigit.pluginStatusTimeout` | 命令行 | `aigit status` 询问单个插件的超时秒数 | `2` |
| `aigit.pluginPath` | 命令行 | 查找插件程序 `aigit-<名字>` 时先于 `PATH` 搜索的绝对目录列表（多值；相对路径或不存在的目录忽略并在 `aigit status` 提示一次） | 空 |
| `aigit.<name>.program` | 命令行 | `aigit plugin add` 记下的插件程序完整路径 | 不设（依次按 `aigit.pluginPath`、`PATH` 查找） |
| `aigit.<name>.events` | 命令行 | 插件在 `on-event` 订阅的事件种类列表（多值） | 不设（收全部事件） |
| `aigit.follow` | 命令行 | 自动跟上主干总开关（带动 `main` 分支与对空闲工作目录铺主干） | `true` |
| `aigit.followCommand` | 命令行 | 替 aigit 把主干新内容写入工作目录的外部命令（见 `../follow.md`） | 不设 |
| `aigit.followTimeout` | 命令行 | `aigit.followCommand` 单次执行超时秒数 | `120` |
| `aigit.mainHook` | 命令行 | 主检出 git 钩子（`post-commit`）开关 | `true` |
| `aigit.mainHookChained` | 命令行 | `aigit init` 记下 `post-commit` 钩子是否串联了原仓库钩子 | 不设 |

## 落地提交说明行

- `Aigit-Change`、`Aigit-Version`：落地提交对应的改动号与版本提交号，核对主干时按 `(change, version)` 把排着的本机落地条目记成 `landed`。
- `Aigit-Revert`：撤回提交或退回提交撤回的落地提交号，单个撤回提交核对主干时按 `landing` 把排着的本机撤回条目记成 `landed`。
- `Aigit-Rollback`、`Aigit-Rollback-Upto`：退回提交的目标提交（`to`）与排队时定下的主干提交（`upto`）；两行同时存在时，核对主干按 `(to, upto)` 把排着的本机退回条目记成 `landed`。
- `op: "advance"` 一律拒绝携带以上五种说明行的外来提交（错码 `landing_outside`，`data: {"commits","main"}`）。
