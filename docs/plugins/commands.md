# 命令

## 当命令用

有人运行 `aigit <名字> 参数…`，而 aigit 自己没有这条命令时，就运行 `aigit-<名字> 参数…`：在那个人所在的目录里，标准输入输出原样接上，你的退出码就是这条命令的退出码。找不到 `aigit-<名字>` 时报 `plugin_not_found`（`data` 里有 `name`、`program`），和插件自己报的 `usage` 分得开：要知道装没装某个插件，运行它、看这个错误码就行，不用自己去 PATH 上找。

常见的用法是给插件带一条安装命令：`aigit <名字> install` 运行 `aigit plugin add <名字> …` 登记要接的点（有 `status` 的加上 `--status`），`aigit <名字> uninstall` 用同样的点 `aigit plugin remove`。aigit 自己不管插件的下载、版本和卸载。

注意第一个参数：`pre-land`、`on-event` 和 `status` 是 aigit 叫你时用的，自己的子命令不要拿它们做别的事（`status` 本来就是给人和 aigit 看情况的，`--json` 时按 `conventions.md` 输出）。

`aigit --json <名字> 参数…` 也交给你 `--json`，放在最前面：你收到的是 `--json 参数…`，和别人写 `aigit <名字> --json 参数…` 一样。

## 自己去查、去做

插件要知道什么、要做什么，都是运行 aigit 的命令。所有命令加 `--json` 之后输出一个 JSON：

- 成功：`{"ok":true, …}`，内容直接在最外面一层。
- 失败：`{"ok":false,"error":"<错误码>","message":"<给人看的话>","data":null}`（有附加数据时 `data` 为 `{…}`，无附加数据时为 `null`），退出码非 0。

常用的：

| 命令 | 给什么 |
|---|---|
| `aigit dirs --json` | 每个工作目录和它正在做的改动 |
| `aigit -C <目录> publish --json` | 记下这个目录现在的版本，不动任何文件。知道改了哪些文件时加 `--path <文件>`（可以写多个）：aigit 只看这些，不读整个目录。agent 的“改完文件”hook、监视文件的程序用这个；没说到的改动留到下一次不带 `--path` 的 `publish` 或者 `sync`、`land` |
| `aigit -C <目录> status --json` | 这个目录的改动、它现在和谁撞上了（`status.conflicts`）、排队的情况与现算的 `queue_alarms`。和 `publish` 一样带着这个目录的 HEAD 在哪个提交（`head`）、文件基于主干的哪个提交（`base`），用不着再起一个 git 去问 |
| `aigit ls --json`、`aigit show <改动> --json` | 所有改动；一个改动的细节，包括它是从哪个工作目录交上来的（`dir`） |
| `aigit events --since <序号> --kind <种类> --wait <秒> --json` | 自己按序号读事件，只要某几种时写 `--kind`（可以写多个，`--exclude` 反过来），没有新事件时最多等这么久 |
| `aigit request`，`{"protocol":2,"op":"main"}` | 主干、引用名 `ref`、分支名 `branch`、最新事件序号 `last_event`、排着的条目数 `wanted`、中心机器号 `machine`、合并规则指纹 `merge_rules`（经 `aigit request` 另由命令行补 `mirror` 状态） |
| `aigit request`，`{"protocol":2,"op":"changes",…}` | 统一读改动：按 `ids`、`open: true`、`all: true`（最多一个）及筛选 `attached: true`、`dir_id`、`heads` 组合查询（AND），按 `with`（`versions`/`conflicts`/`landings`/`queue`/`dir`）附明细，可带 `events`（`since`/`limit`/`kinds`/`exclude`/`on_disk`）同快照读事件；顶层有 `changes`、`main`、`last_event`（见 `kernel-interface/reads.md`） |
| `aigit queue ls --json` | 队列 |
| `aigit queue wait <号> --timeout <秒> --json` | 等一条条目离开队列（落了 0、检查程序说还要等 2、被拒/取消 1、到时限还在排 3）；加 `--settled` 时还要等也接着等。不用自己隔一会儿问一次 |
| `aigit plugin ls --json` | 登记了哪些插件，各自的情况 |
| `aigit request`，`{"protocol":2,"op":"publish",…,"expect":{"latest":…}}` | 记下新版本；带 `expect.latest`（最新版提交号或 `null`）做条件写，对不上报 `changed`（`data.latest` 为现状） |
| `aigit request`，`{"protocol":2,"op":"close","change":…,"expect":{"queued":false}}` | 关闭改动并在锁内取消该改动排着的 `land` 条目；带 `expect.queued: false` 时有排着的 `land` 条目报 `changed` |
| `aigit request`，`{"protocol":2,"op":"enqueue",…}` | 三选一排入条目：落一版（`change`+`version`，可带 `files`）、撤回一次落地（`revert`）、或退回到某个提交（`to`+必填 `expect.main`，对不上报 `changed`）。不要检查程序时回答里就已经是 `landed` |
| `aigit request`，`{"protocol":2,"op":"queue","all":false}` 或 `{"entry":N}` | 列出排着的或全部（`all: true`）条目，或按 `entry` 查单条；每条带 `checks` 与现算的 `state` |
| `aigit request`，`{"protocol":2,"op":"cancel","entry":…,"expect":{"version":…}}` | 取消排着的条目；可选 `expect.version` 对不上报 `changed` |
| `aigit request`，`{"protocol":2,"op":"verdict","by":…,"commit":…,"decision":…}` | 写下（`pass`/`fail`/`pending`）或撤掉（`null`）一个检查程序对某个提交的结论；可带 `message`/`paths`/`auto`/`infra`，回答 `used` 并推动队列 |
| `aigit request`，`{"protocol":2,"op":"advance","commit":…,"expect":{"main":…},"merge":…,"shared":…,"message":…,"who":…}` | 推进主干（主干只往前加）：带 `expect.main` 防退回（报 `changed`）；不带 `shared` 时分叉合并写 `merge: true`，带落地说明行报 `landing_outside`；带 `shared: true`（与 `merge` 互斥）动主干前校验 `main..commit` 对象齐全、接受带落地说明行的任意后代提交，返回前同锁跑 `pass`，回答 `main` 可能已越过 `commit`。详见 `kernel-interface/writes.md` 与 `../core/main-branch.md` |
| `aigit -C <目录> hold <名字> --for <秒> --json` | 占着这个工作目录一阵（`--for` 默认 `600` 秒）：这期间主干的新内容不自动并进来，aigit-agent 也会暂缓自动落地，到时自动放开；`--release <名字>` 提前放开，`--list`（或不带参数）看谁在占。回答有 `dir`、`held`、`holds`（定时占位含 `key`/`until`/`left`；进程占位含 `key`/`pid`，`until` 和 `left` 为 `null`） |
| `aigit request` | 从标准输入读一个 JSON 请求，原样转发给内核（发请求前不做对齐分支、关闭消失目录或登记游标）。协议号现为 `2`（只认 `"protocol":2`，不写或旧版本报 `protocol`）。回答里的 `protocol` 是中心认到的版本 |
| `aigit request --stream` | 一行一个请求、一行一个回答，按次序，读到标准输入结束才退出。要连着问很多句时只起一个 aigit |

运行 aigit 时用环境变量 `AIGIT_EXE` 里的那个程序：它就是叫起你的那个 aigit，不依赖 PATH 上有没有、是不是同一个版本。

用 Rust 写的插件可以直接用 `aigit-plugin-kit` 的 `center`：`request`、`answer`（失败时把错误码、`message`、`data` 原样交回，`Refused`）、`changes_open` / `changes`（内部发 `op:"changes"`）、`last_event`、`events`、`queue_wait`，和开着的 `Stream`；登记用 `aigit::set_points`，占目录用 `aigit::hold`。

Rust 的 `center::request`、`center::answer` 和 Go 的 `kit.Request` 自动复用一条 `request --stream`。一次运行内按工作目录、aigit 程序和 `AIGIT_AGENT` 分开，同一条流依次收发。插件退出时关流，Go 的入口沿用 `defer app.Recover()`。发出后丢了回答，只读请求重开重发一次，写请求返回 `result_unknown`，调用方先核对实际结果。
