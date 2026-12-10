# 内核接口清单

列出内核接受的全部 JSON 请求（`crates/aigit-core/src/request/dispatch.rs`）和内核与命令行读取的全部 `aigit.*` 配置项（`crates/aigit-core/src`、`crates/aigit/src`）。测试 `crates/aigit/tests/kernel_interface.rs` 自动核对这份清单和代码一致；新增或增删任何一项前，先过 `AGENTS.md` 里往内核加接口的三问。命令行这一层尚未改走请求、直接用到内核库的地方，另记在 `../core/kernel-line.md`。

## 请求（`op`）

| `op` | 做什么 | 谁在用 |
|---|---|---|
| `main` | 读主干、最新事件序号 `last_event`、机器号、合并规则指纹、`lands` 与 `mirror` 状态 | `aigit-upstream`、`aigit-web`、`aigit-readfs`、`aigit-setup`、`aigit-plugin-kit`、命令行 |
| `status` | 读单个改动的版本、冲突与排队现状，可同快照附带事件（`events`） | 命令行（`status`/`publish`/`sync`/`land`） |
| `changes` | 列出开着或全部改动及最新一版摘要 | `aigit-upstream`（旧服兼容）、命令行（`ls`） |
| `show` | 读单个改动的全部版本、已落地记录、冲突、排队与来源目录 `dir` | `aigit-upstream`、命令行（`show`）；`aigit-web`/`aigit-test` 经命令行 |
| `latest` | 批量查指定改动（`ids`）或全部开着改动（`open: true`）的最新一版、冲突与排队 | `aigit-agent`、`aigit-bigfile`、`aigit-crosscheck`、`aigit-upstream`、`aigit-plugin-kit`、命令行 |
| `events` | 按序号、`change`、`kinds`/`exclude` 读取事件 | `aigit-upstream`（服务端）、`aigit-plugin-kit`、命令行（`events`/`plugin run`） |
| `queue` | 列出队列里在排或全部请求，可按 `request_prefix` 过滤 | `aigit-upstream`、命令行（`queue ls`） |
| `entry` | 按队列号或 `request_id` 查一条排队记录及 `live`/`withdrawn`/`replaced`/`queued` | `aigit-upstream`、`aigit-web`、命令行（`queue wait`） |
| `merge` | 按内核唯一合并规则把工作目录树与主干三方合并 | 命令行（`sync`/`merge`） |
| `publish` | 记下改动的新版本、基线、标题、标签、来源目录 `dir` 与 `head` | `aigit-upstream`、命令行（`publish`）；`aigit-agent` 等经命令行 |
| `close` | 关闭改动（可带 `unless_queued: true` 在仍有在排落地时保留打开） | `aigit-upstream`、命令行（`close`/`abandon`） |
| `enqueue` | 把改动的某版排进落地队列（可带 `files`、`request_id`） | `aigit-agent`、`aigit-upstream`、`aigit-web`、命令行（`land`） |
| `revert` | 排队撤回单次落地（`landing`/`change`）或把主干退回到指定提交（`to`/`upto`） | `aigit-upstream`、命令行（`revert`） |
| `cancel` | 取消排队中的请求，或按 `if_request` 条件撤回并记入 `withdrawn_requests` 围栏 | `aigit-upstream`、命令行（`queue cancel`） |
| `retry` | 让停在一边等（`waiting`）的排队请求重新入队问 hook | `aigit-upstream`、命令行（`queue retry`） |
| `advance` | 把队列外用 git 做的提交并进主干，或带 `rewind: true` 在锁下非快进挪动主干 | `aigit-upstream`、`aigit-plugin-kit`、命令行（`mirror::intake`） |

## 配置（`aigit.*`）

| 配置项 | 做什么 | 默认值 |
|---|---|---|
| `aigit.main` | 主干镜像对应的 git 分支名 | `aigit init` 所在分支（未设时 `main`） |
| `aigit.name` | 版本的作者名 | git `user.name` 或登录名 |
| `aigit.email` | 版本的作者邮箱 | git `user.email` 或 `<name>@aigit.local` |
| `aigit.machineName` | 这台机器给人看的名字（三段名字的机器段） | 本机主机名 |
| `aigit.landHere` | 本机中心是否亲自推进主干（见 `../core/main-branch.md` 的“这个中心跟着别的中心”） | `true` |
| `aigit.landingsFrom` | 担保真落地来源的引用名（见 `../core/main-branch.md` 的“这个中心跟着别的中心”） | 不设 |
| `aigit.preLand` | 落地前被问的插件名列表（多值） | 空 |
| `aigit.hookTimeout` | `pre-land` 程序单次超时秒数 | `3600` |
| `aigit.reaskAfter` | `waiting` 超过多少秒由内核兜底重问（`0` 不重问） | `600` |
| `aigit.queueAlarm` | 请求排上队超过多少秒记 `queue_alarm`（`0` 不报） | `1800` |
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
| `aigit.mainHook` | 主检出 git 钩子（`post-commit`/`reference-transaction`）开关 | `true` |
| `aigit.mainHookChained` | `aigit init` 记下哪些主检出钩子串联了原仓库钩子 | 不设 |

## 错码区分：`upto_stale` 与 `main_moved`

- `upto_stale`：`op: "revert"` 带 `to` 与 `upto` 退回主干时，中心主干已经不是 `upto`（`data` 带 `upto`、`main`）。这个请求的 `upto` 固定，重发不会成功，调用方应同步后重新发起。原先这里也报 `main_moved`，外部程序分不清“该重来”还是“永远不会成”（要么按请求种类开特例，要么把并发冲突误判成内容被拒），因此单独拆出 `upto_stale`。
- `main_moved`：只表示“主干在并发写入或落地时动了，再试一次”——`op: "advance"` 比较交换试满返回此错码；队列落地试满 `MAX_ATTEMPTS` 结束为 `rejected` / `main_moved` 时，在 `detail` 里带 `infra: true`，表示基础设施没赶上而非内容不行。

## 落地提交说明行

- `Aigit-Change`、`Aigit-Version`：落地提交对应的改动号与版本提交号，核对主干时按 `(change, version)` 把未结束的本机落地条目记成 `landed`。
- `Aigit-Revert`：撤回提交或退回主干提交撤回的落地提交号，核对主干时按 `landing` 把未结束的本机撤回条目记成 `landed`。
- `Aigit-Rollback`、`Aigit-Rollback-Upto`：退回主干提交的目标提交（`to`）与排队时定下的主干提交（`upto`）；两行同时存在时，核对主干按 `(to, upto)` 把未结束的本机退回条目都记成 `landed`（只带 `Aigit-Rollback` 的旧提交由 `store/compat.rs` 过渡按候选提交号认）。
- `op: "advance"`（`landings: false` 且未由 `aigit.landingsFrom` 担保）拒绝携带以上五种说明行的外来提交（`landing_outside`）。
