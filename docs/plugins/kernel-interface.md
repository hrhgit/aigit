# 内核接口清单

列出内核接受的全部 JSON 请求（`crates/aigit-core/src/request/dispatch.rs`）和内核与命令行读取的全部 `aigit.*` 配置项（`crates/aigit-core/src`、`crates/aigit/src`）。测试 `crates/aigit/tests/kernel_interface.rs` 自动核对这份清单和代码一致；新增或增删任何一项前，先过 `AGENTS.md` 里往内核加接口的三问。协议号现为 `2`（只认 `2`），不再支持 `request_id`。命令行和内核的固定边界记在 `../core/kernel-line.md`。

## 请求（`op`）

| `op` | 做什么 | 谁在用 |
|---|---|---|
| `main` | 读主干、最新事件序号 `last_event`、在排想落数 `wanted`、机器号 `machine`、合并规则指纹 `merge_rules` 与 `mirror` 状态 | `aigit-web`、`aigit-readfs`、`aigit-setup`、`aigit-plugin-kit`、命令行 |
| `changes` | 统一读改动：按 `ids`、`open: true`、`all: true`（最多一个）及筛选 `attached: true`（本机仍附着）、`dir_id`、`heads`（至少有一版的 `head` 在其中）组合查询（意思是都满足），按 `with`（`versions`/`conflicts`/`landings`/`queue`/`dir`）附明细，可同快照带 `events` | `aigit-agent`、`aigit-bigfile`、`aigit-crosscheck`、`aigit-web`、`aigit-plugin-kit`、命令行 |
| `events` | 按序号、`change`、`kinds`/`exclude` 读取事件；返回前保证交出的最后一条序号已落盘（记水位 `events_durable`，已落过的不重复落盘；`on_disk: true` 只读已落盘部分、不刷盘） | `aigit-plugin-kit`、命令行（`events`/`plugin run`） |
| `queue` | 列出队列里未结束或全部（`all: true`）想落，或按 `entry` 查单条；每条带 `checks` 与现算的 `state` | `aigit-web`、命令行（`queue ls`/`queue wait`/`queue run`） |
| `merge` | 按内核唯一合并规则和缓存三方合并；可带可选 `theirs`（提交或树），不给就是当前主干 | 命令行（`sync`/`merge`/重放与接上版本） |
| `publish` | 记下改动的新版本、基线、标题、标签、来源目录 `dir` 与 `head`；支持 `expect.latest` 条件写 | 命令行（`publish`）；`aigit-agent` 等经命令行 |
| `close` | 关闭改动并在锁内取消该改动未结束的落地想落；支持 `expect.queued: false` 条件写 | `aigit-web`、命令行（`close`/`abandon`） |
| `enqueue` | 排入想落：落一版（`change`+`version`，可带 `files`）、撤回一次落地（`revert`）、或退回主干（`to`+必填 `expect.main`）；写后看一遍队列 | `aigit-agent`、`aigit-web`、命令行（`land`/`revert`） |
| `cancel` | 取消尚未结束的想落（按 `entry`，支持 `expect.version` 条件写） | `aigit-web`、命令行（`queue cancel`） |
| `verdict` | 写下或撤掉（`decision: null`）一个检查对某个提交的结论（`pass`/`fail`/`pending`）；回答 `used` 并看一遍队列 | 命令行（`queue run`/`queue retry`）、外部检查程序 |
| `advance` | 把队列外用 git 做的提交并进主干（主干只往前加），支持 `expect.main` 条件写，写后看一遍队列 | `aigit-plugin-kit`、命令行（`mirror::intake`） |
| `connect` | 记一个 `dir_connected` 事件（`dir`、可选 `dir_id` 与 `branch`），落盘后回答事件序号 `seq`；不存别的状态，重复发就重复记 | 命令行（`aigit connect`） |

`connect` 放进内核的理由：事件只有内核这一条流，“一个工作目录接上了中心”是中心的事实，订它的程序不止一个。

所有请求的回答在本次请求里顺手做的事（重算冲突等）出了不挡路的错时，会带一个可选的 `warnings`（字符串数组）；没有时不带这个键。命令行把它们打到标准错误，`aigit request` 原样透出去。

## `changes` 的回答

顶层返回 `changes`（数组：`ids` 按问的顺序，其余按 `created, id` 升序）、`main`（当前主干提交或 `null`）、`last_event`（最新事件序号）；带 `events` 对象时同快照另加 `events` 与 `next`（单个 `ids` 仅含该改动事件，其余为中心级）。`ids` 里找不到或写法不对的项为 `{"id":<原值>,"ok":false,"error","message","data"?}`，不连累其余项；`ids` 与 `attached`/`dir_id`/`heads` 联用时，不满足筛选的已有改动直接略过。`publish` 与 `close` 返回同一个单项结构（含 `conflicts`/`landings`/`queue`）加顶层 `main`（`publish` 另带 `added`）。

| 字段 | 何时给 | 含义 |
|---|---|---|
| `ok` | `changes[*]` 总是 | `true`（失败项为 `false`） |
| `id` | 总是 | 完整 32 位改动号 |
| `title` / `name` / `who` | 总是 | 标题、作者名、三段名字对象 |
| `state` / `created` / `closed` / `close_reason` | 总是 | 状态（`open`/`closed`）、创建/关闭时间戳、关闭原因 |
| `opened_seq` | 总是 | `opened` 事件序号（无或被 `on_disk` 截断为 `null`） |
| `behind` | 总是 | 最新版基线是否不等于当前主干（布尔） |
| `latest` | 总是 | 最新一版对象（`commit`/`change`/`seq`/`tree`/`base`/`name`/`email`/`title`/`labels`/`created`/`who`/`head`）或 `null` |
| `first_base` | 总是 | 第 1 版的基线提交或 `null` |
| `latest_landed` | 总是 | 最新版是否已落地且未撤回（布尔） |
| `last_landing` | 总是 | 最近一次未撤回落地 `{"version","head","main_commit"}` 或 `null` |
| `last_entry_state` | 总是 | 最近一条 `land` 排队记录的状态或 `null` |
| `version_count` / `conflict_count` / `landing_count` | 总是 | 总版本数、当前冲突数、未撤回落地数 |
| `versions` | `with` 含 `versions` | 全部版本对象列表（按 `seq` 升序，字段同 `latest`） |
| `conflicts` | `with` 含 `conflicts` | 当前冲突列表（`with`/`with_title`/`with_name`/`who`/`with_who`/`opened_seq`/`paths`） |
| `landings` | `with` 含 `landings` | 全部落地记录（含已撤回，按落地顺序：`version`/`main_commit`/`reverted`/`who`/`head`） |
| `queue` | `with` 含 `queue` | 最近一条 `land` 排队记录对象（含 `checks`）或 `null` |
| `dir` | `with` 含 `dir` | 来源目录 `{"machine","path","git_dir","id","attached","gone"}` 或 `null`（`gone` 由命令行层补上；`attached` 为布尔值，撤回后重开仍为 `false`） |

## 配置（`aigit.*`）

（`aigit.hookTimeout`、`aigit.reaskAfter`、`aigit.queueAlarm` 只由命令行读，内核不读。）

| 配置项 | 做什么 | 默认值 |
|---|---|---|
| `aigit.main` | 主干镜像对应的 git 分支名 | `aigit init` 所在分支（未设时 `main`） |
| `aigit.name` | 版本的作者名 | git `user.name` 或登录名 |
| `aigit.email` | 版本的作者邮箱 | git `user.email` 或 `<name>@aigit.local` |
| `aigit.machineName` | 这台机器给人看的名字（三段名字的机器段） | 本机主机名 |
| `aigit.preLand` | 落地前要看结论的检查名列表（多值） | 空 |
| `aigit.hookTimeout` | 命令行运行 `pre-land` 程序单次超时秒数 | `3600` |
| `aigit.reaskAfter` | 命令行后台程序对 `pending` 结论过多少秒重问（`0` 不重问） | `600` |
| `aigit.queueAlarm` | `aigit status` 现算报警：排上队超过多少秒列出（`0` 不报） | `1800` |
| `aigit.onEvent` | 接收事件投递的插件名列表（多值） | 空 |
| `aigit.eventTimeout` | `on-event` 单次投递超时秒数 | `60` |
| `aigit.eventRetry` | `on-event` 失败后首次退避重试秒数（指数加倍至一小时） | `60` |
| `aigit.status` | `aigit status` 询问情况的插件名列表（多值） | 空 |
| `aigit.pluginStatusTimeout` | `aigit status` 询问单个插件的超时秒数 | `2` |
| `aigit.pluginPath` | 查找插件程序 `aigit-<名字>` 时先于 `PATH` 搜索的绝对目录列表（多值；相对路径或不存在的目录忽略并在 `aigit status` 提示一次） | 空 |
| `aigit.<name>.program` | `aigit plugin add` 记下的插件程序完整路径 | 不设（依次按 `aigit.pluginPath`、`PATH` 查找） |
| `aigit.<name>.events` | 插件在 `on-event` 订阅的事件种类列表（多值） | 不设（收全部事件） |
| `aigit.follow` | 自动跟上主干总开关（带动 `main` 分支与对空闲工作目录铺主干） | `true` |
| `aigit.followCommand` | 替 aigit 把主干新内容写入工作目录的外部命令（见 `follow.md`） | 不设 |
| `aigit.followTimeout` | `aigit.followCommand` 单次执行超时秒数 | `120` |
| `aigit.mainHook` | 主检出 git 钩子（`post-commit`）开关 | `true` |
| `aigit.mainHookChained` | `aigit init` 记下 `post-commit` 钩子是否串联了原仓库钩子 | 不设 |

## 错码

- `changed`：带 `expect` 的条件写与现状不符（`publish` 的 `expect.latest`、`close` 的 `expect.queued`、`enqueue` 退回的 `expect.main`、`advance` 的 `expect.main`、`cancel` 的 `expect.version`），`data` 用和 `expect` 相同的键给出当前值；`expect` 里写不存在的提交也报 `changed`。
- `protocol`：协议号不是 `2`（`data` 带 `protocol`、`oldest: 2`、`newest: 2`）。
- `usage`：缺字段、类型不对、写了不认识的参数或 `with`/`expect` 键，或传了已去掉的操作或参数（`entry`/`revert`/`retry`、`request_id`/`previous`/`unless_queued`/`if_request`/`request_prefix`/`base`/`upto`）。
- `main_moved`：`op: "advance"` 比较交换试满仍遇并发移动主干时返回，提示重发。

## 落地提交说明行

- `Aigit-Change`、`Aigit-Version`：落地提交对应的改动号与版本提交号，核对主干时按 `(change, version)` 把未结束的本机落地条目记成 `landed`。
- `Aigit-Revert`：撤回提交或退回主干提交撤回的落地提交号，单个撤回提交在核对主干时按 `landing` 把未结束的本机撤回条目记成 `landed`。
- `Aigit-Rollback`、`Aigit-Rollback-Upto`：退回主干提交的目标提交（`to`）与排队时定下的主干提交（`upto`）；两行同时存在时，核对主干按 `(to, upto)` 把未结束的本机退回条目记成 `landed`。
- `op: "advance"` 一律拒绝携带以上五种说明行的外来提交（`landing_outside`）。
