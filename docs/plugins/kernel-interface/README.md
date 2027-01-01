# 内核接口清单

内核是管主干的程序库，给命令行和插件调，分三类来往：

- **读现状**：除 `main`、`merge` 外，单次查询使用同一个存储快照；`changes` 可同快照附带事件。
- **带条件地写**：每种写按内容幂等，不再使用 `request_id`；防并发覆盖统一用 `expect` 对象。
- **等变化**：事件按序号读（`events`），或登记 `on-event` 被推送。

协议号现为 `2`（顶层必填 `"protocol": 2`，不留旧别名）。命令行经 `aigit request` 原样转发请求给内核：发请求前不做命令行自己的顺手动作（不对齐 `main` 分支、不关已消失目录的改动、不登记事件游标）；回答外层由 `aigit request` 补上 `protocol: 2` 和 `ok: true`（出错时 `ok: false`），并仅为 `main` 补 `mirror`、为 `changes` 补 `dir.gone`（`advance` 推进主干后与 `enqueue`/`verdict` 一致，由命令收尾按需在后台拉起 `aigit queue run` 对齐 `main` 分支，不做同步对齐）。

所有请求在顺手重算冲突等环节出了不挡路的错时，回答顶层附带可选的 `warnings`（字符串数组）；没有时不带此键。不认识的顶层参数（含写请求传 `on_disk`、读请求传 `expect`）、不认识的 `with`/`expect`/`changes.events`/`publish.dir`/`who` 键，以及全部顶层与嵌套对象参数的类型不对，均在打开中心前由 `request::check` 统一报 `usage`（`message` 点出键名与要求的类型）。新增或删改任何接口前先过 `AGENTS.md` 的三问；命令行和内核的固定边界记在 `../../core/kernel-line.md`。测试 `crates/aigit/tests/kernel_interface.rs` 核对请求参数、条件、明细、请求错码、事件种类、主要回答字段和配置读取方。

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
| `main` | 读主干、最新事件序号 `last_event`、排着的条目数 `wanted`、机器号 `machine`、合并规则指纹 `merge_rules`（`mirror` 由命令行层补） | `aigit-web`、`aigit-setup`、`aigit-plugin-kit`、命令行 |
| `changes` | 统一读改动：按 `ids`、`open: true`、`all: true`（最多一个）及筛选 `attached: true`、`dir_id`、`heads` 组合查询（AND），按 `with` 附明细，可同快照带 `events` | `aigit-plugin-kit`（供 `aigit-agent`、`aigit-bigfile`、`aigit-crosscheck`、`aigit-card`、`aigit-web`）、命令行（`ls`/`show`） |
| `events` | 按序号、`change`、`kinds`/`exclude` 读事件，`wait_ms` 可等到有匹配项。交出前保证序号已落盘（`on_disk: true` 只读已落盘不刷盘） | 命令行（`events`/`plugin run`）、`aigit-multi`、经 `aigit events` 读取的网页等 |
| `queue` | 列出排着的条目或全部条目（`all: true`），或按 `entry` 查单条；每条带 `checks` 与现算的 `state` | `aigit-web`、命令行（`queue ls`/`queue wait`/`queue run`/`queue retry`） |
| `merge` | 按内核唯一合并规则和缓存做三方合并；可带可选 `theirs`（提交或树），省略时用当前主干 | 命令行（`sync`/`merge`/重放与接上版本） |
| `publish` | 记下改动的新版本、基线、标题、标签、工作目录 `dir` 与 `head`；支持 `expect.latest` | 命令行（`publish`/`sync`/`land`；`aigit-agent` 等经命令行） |
| `close` | 关闭改动并在 `queue.lock` 内取消它排着的 `land` 条目；支持 `expect.queued: false` | 命令行（`close`/`abandon`/自动收尾与消失目录清理） |
| `enqueue` | 排入条目：落一版（`change`+`version`，可带 `files` 和 `expect.queue`）、撤回一次落地（`revert`）、或退回到某个提交（`to`+必填 `expect.main`） | `aigit-agent`、`aigit-web`、命令行（`land`/`revert`） |
| `cancel` | 取消尚未结束的条目（按 `entry`，支持 `expect.version`）；带 `expect.version` 时无论条目是否已结束均先核对，不符报 `changed`，相符或未带时已结束条目直接返回现状 | 命令行（`queue cancel`；`aigit-web` 经命令行） |
| `verdict` | 写下或撤掉（`decision: null`）一个检查程序对某个提交的结论（`pass`/`fail`/`pending`）；回答 `used` 并看一遍队列 | 命令行（`queue run`/`queue retry`）、外部检查程序 |
| `advance` | 把队列外用 git 做的提交并进主干（主干只往前加），支持 `expect.main` 与共有主干 `shared: true` | 命令行（`mirror::intake`）、多机同步 |
| `connect` | 记一个 `dir_connected` 事件（`dir`、可选 `dir_id` 与 `branch`），落盘后回答事件序号 `seq`；不存别的状态，重复发重复记 | 命令行（`aigit connect`） |

`connect` 放进内核的理由：事件只有内核这一条流，“一个工作目录接上了中心”是中心的事实，订它的程序不止一个。

## 核对主干、排队与落盘

全部 12 个请求统一走三条规则（不再逐请求分情况）：

1. **开头核对一次主干并同步合并规则**：每个请求开头都查合并规则并与 `refs/aigit/main` 核对一次（`close`/`enqueue`/`cancel`/`verdict`/`advance` 在 `queue.lock` 内核对，其余在锁外核对；长开着的把手在同一进程内主干和规则未变时复用核对结果）。主干动了且队列里有排着的条目时，拿 `queue.lock` 推进一趟排队（`queue::pass`）；放开 `queue.lock` 后补算冲突。
2. **推进排队**：除主干动了触发开场 `pass` 外，`queue` 每次读之前都会先尝试推进一趟 `pass`（队列为空时不拿 `queue.lock`，锁忙或被祖先进程持有时跳过 `pass` 直接读）；可能改变队列进展的写操作（`enqueue` 新增、换版或命中排着的条目、`verdict`、`advance`）在锁内写完后再推进一趟 `pass`。
3. **交出回答前按事件水位落盘**：非 `on_disk: true` 的请求在回答返回前，只要最新事件序号高于落盘水位 `events_durable`，就同步已发布的追加日志，再推进落盘水位；事件已全部落盘的读请求或未产生新事件的写（例如仍需等别的检查程序放行的 `verdict` 或撤回结论）不触发额外落盘，产生新事件的写（含各版 `publish`、发 `waiting` 或触发 `pass` 产生事件的 `verdict`、`connect`、`enqueue`、`cancel`、`close`、`advance`）返回前各落盘一次。`on_disk: true` 只有 5 个读请求（`main`、`changes`、`events`、`queue`、`merge`）接受，7 个写请求一律拒收（报 `usage`）：它会跳过返回前的事件落盘，对返回事件或事件序号的请求（`main`、`changes`、`events`）改为只读已落盘内容并将 `last_event`/`next`/`opened_seq` 截到 `events_durable`（`changes` 顶层 `on_disk: true` 或 `events.on_disk: true` 均生效）。

## 配置（`aigit.*`）

共 24 项，全部存在 git 配置里且各有默认值。其中**仅 5 项由内核读取**（`aigit.main`、`aigit.name`、`aigit.email`、`aigit.machineName`、`aigit.preLand`），其余 19 项在内核外使用。

| 配置项 | 谁读 | 做什么 | 默认值 |
|---|---|---|---|
| `aigit.main` | 内核、命令行 | `main` 分支对应的 git 分支名 | `aigit init` 所在分支（未设时 `main`） |
| `aigit.name` | 内核、命令行 | 版本的作者名 | git `user.name` 或登录名 |
| `aigit.email` | 内核、命令行 | 版本的作者邮箱 | git `user.email` 或 `<name>@aigit.local` |
| `aigit.machineName` | 内核 | 这台机器给人看的名字（三段名字的机器段） | 本机主机名 |
| `aigit.preLand` | 内核、命令行 | 落地前要看结论的检查程序名列表（多值，空值清掉它前面的） | 空 |
| `aigit.hookTimeout` | 命令行 | 排队的后台程序运行 `pre-land` 程序单次超时秒数 | `3600` |
| `aigit.recordAfter` | 命令行 | 工作目录核对间隔与补记等待秒数 | `600` |
| `aigit.reaskAfter` | 命令行 | 排队的后台程序对 `pending` 结论过多少秒重问（`0` 不重问） | `600` |
| `aigit.queueAlarm` | 命令行 | `aigit status` 现算报警：排上队超过多少秒列出（`0` 不报） | `1800` |
| `aigit.onEvent` | 命令行 | 接收事件投递的插件名列表（多值） | 空 |
| `aigit.eventTimeout` | 命令行 | `on-event` 单次投递超时秒数 | `60` |
| `aigit.eventRetry` | 命令行 | `on-event` 失败后首次退避重试秒数（指数加倍至一小时） | `60` |
| `aigit.status` | 命令行 | `aigit status` 询问情况的插件名列表（多值） | 空 |
| `aigit.daemon.<name>` | 命令行、后台服务 | 按仓库登记定期调用的插件，`v1` 表示启用 `_tick`，换版和卸载时一并核对 | 不设 |
| `aigit.pluginStatusTimeout` | 命令行 | `aigit status` 询问单个插件的超时秒数 | `10` |
| `aigit.pluginPath` | 命令行 | 查找插件程序 `aigit-<名字>` 时先于 `PATH` 搜索的绝对目录列表（多值；相对路径或不存在的目录忽略并在 `aigit status` 提示一次） | 空 |
| `aigit.<name>.program` | 命令行 | 用户指定的完整程序路径，自动装卸不修改 | 不设（使用自动登记） |
| `aigit.<name>.registered` | 命令行 | `aigit plugin add` 记下的插件程序完整路径 | 不设（依次按 `aigit.pluginPath`、`PATH` 查找） |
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
- `op: "advance"` 未带 `shared: true` 时一律拒绝携带以上五种说明行的外来提交（错码 `landing_outside`，`data: {"commits","main"}`）；带 `shared: true` 时不拒收，由核对主干按够得着的历史认落地。

同时含多种说明行或识别字段有空值的提交计为外来。退回的 `Aigit-Revert` 行列出它撤去的落地提交。
