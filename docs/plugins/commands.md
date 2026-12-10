# 命令

## 当命令用

有人运行 `aigit <名字> 参数…`，而 aigit 自己没有这条命令时，就运行 `aigit-<名字> 参数…`：在那个人所在的目录里，标准输入输出原样接上，你的退出码就是这条命令的退出码。找不到 `aigit-<名字>` 时报 `plugin_not_found`（`data` 里有 `name`、`program`），和插件自己报的 `usage` 分得开：要知道装没装某个插件，运行它、看这个错误码就行，不用自己去 PATH 上找。

常见的用法是给插件带一条安装命令：`aigit <名字> install` 运行 `aigit plugin add <名字> …` 登记要接的点（有 `status` 的加上 `--status`），`aigit <名字> uninstall` 用同样的点 `aigit plugin remove`。aigit 自己不管插件的下载、版本和卸载。

注意第一个参数：`pre-land`、`on-event` 和 `status` 是 aigit 叫你时用的，自己的子命令不要拿它们做别的事（`status` 本来就是给人和 aigit 看情况的，`--json` 时按 `conventions.md` 输出）。

`aigit --json <名字> 参数…` 也交给你 `--json`，放在最前面：你收到的是 `--json 参数…`，和别人写 `aigit <名字> --json 参数…` 一样。

## 自己去查、去做

插件要知道什么、要做什么，都是运行 aigit 的命令。所有命令加 `--json` 之后输出一个 JSON：

- 成功：`{"ok":true, …}`，内容直接在最外面一层。
- 失败：`{"ok":false,"error":"<错误码>","message":"<给人看的话>","data":{…}}`，退出码非 0。

常用的：

| 命令 | 给什么 |
|---|---|
| `aigit dirs --json` | 每个工作目录和它正在做的改动 |
| `aigit -C <目录> publish --json` | 记下这个目录现在的版本，不动任何文件。知道改了哪些文件时加 `--path <文件>`（可以写多个）：aigit 只看这些，不读整个目录。agent 的“改完文件”hook、监视文件的程序用这个；没说到的改动留到下一次不带 `--path` 的 `publish` 或者 `sync`、`land` |
| `aigit -C <目录> status --json` | 这个目录的改动、它现在和谁撞上了（`status.conflicts`）、排队的情况。和 `publish` 一样带着这个目录的 HEAD 在哪个提交（`head`）、文件基于主干的哪个提交（`base`），用不着再起一个 git 去问 |
| `aigit ls --json`、`aigit show <改动> --json` | 所有改动；一个改动的细节，包括它是从哪个目录交上来的（`dir`） |
| `aigit events --since <序号> --kind <种类> --wait <秒> --json` | 自己按序号读事件，只要某几种时写 `--kind`（可以写多个，`--exclude` 反过来），没有新事件时最多等这么久 |
| `aigit request`，`{"protocol":2,"op":"main"}` | 主干，和最新的事件序号 `last_event`：要从现在起看事件，从它往后读；`machine` 是中心机器号，`merge_rules` 是合并规则指纹；`mirror` 给 `main` 分支的当前位置 `at`、对齐状态 `state` 与原因 `reason` |
| `aigit request`，`{"protocol":2,"op":"changes",…}` | 统一读改动：按 `ids`、`open: true` 或 `all: true` 三选一，按 `with`（`versions`/`conflicts`/`landings`/`queue`/`dir`）附明细，可带 `events`（`since`/`limit`/`kinds`/`exclude`/`on_disk`）同快照读事件；顶层有 `changes`、`main`、`last_event`（见 `kernel-interface.md` 的“`changes` 的回答”） |
| `aigit queue ls --json` | 队列 |
| `aigit queue wait <号> --timeout <秒> --json` | 等一个请求离开队列（落了 0、hook 说还要等 2、被退回 1、到时限还在排 3）；加 `--settled` 时还要等也接着等。不用自己隔一会儿问一次 |
| `aigit plugin ls --json` | 登记了哪些插件，各自的情况 |
| `aigit request`，`{"protocol":2,"op":"publish",…,"expect":{"latest":…}}` | 记下新版本；带 `expect.latest`（最新版提交号或 `null`）做条件写，对不上报 `changed`（`data.latest` 为现状） |
| `aigit request`，`{"protocol":2,"op":"close","change":…,"expect":{"queued":false}}` | 关闭改动；带 `expect.queued: false` 时若还有在排落地请求则不关并报 `changed`（`data.queued: true`） |
| `aigit request`，`{"protocol":2,"op":"enqueue",…,"files":3}` | 请求落地，落地提交第一行列出这次落地让主干变了的文件，最多 3 个。一个改动只有一条在排的请求：比在排或已落且未撤回的版本旧报 `replaced`（`data` 带 `version` 及 `by` 或 `landed`） |
| `aigit request`，`{"protocol":2,"op":"queue","all":false}` | 列出队列里在排（或 `all: true` 全部）请求 |
| `aigit request`，`{"protocol":2,"op":"entry","entry":…}` | 按队列号 `entry` 查一条排队记录（不存在报 `not_found`） |
| `aigit request`，`{"protocol":2,"op":"cancel","entry":…}` | 取消队列里尚未开始落地的请求 |
| `aigit request`，`{"protocol":2,"op":"advance","commit":…,"base":…,"merge":…,"message":…,"who":…}` | 把队列外用 git 做的提交并进主干（主干只往前加）：带 `base` 防退回（报 `rewound`），分叉要合并写 `merge: true`，带落地说明行的提交一律报 `landing_outside`，多余或已去掉的参数报 `usage`。详见 `docs/core/main-branch.md`。不要自己 `git update-ref refs/aigit/main` |
| `aigit -C <目录> hold <名字> --for <秒> --json` | 占着这个目录一阵：这期间主干的新内容不自动并进来，到时自动放开；`--release <名字>` 提前放开，`--list`（或不带参数）看谁在占。回答有 `dir`、`held`、`holds`（每项 `key`、`until`、`left`）。后台在用目录时用它，不用自己起进程拿锁（见 `docs/core/workdir.md`） |
| `aigit request`，`{"protocol":2,"op":"revert","to":…,"upto":…}` | 把主干退回到 `to`。带了 `upto`（你看到的主干）而中心的主干已经不是它，报 `upto_stale`（`data` 里有 `upto`、`main`），什么也不排 |
| `aigit request` | 从标准输入读一个 JSON 请求，做内核的一个操作。协议号现为 `2`（只认 `"protocol":2`，不写或旧版本报 `protocol`，不再支持 `request_id`）。回答里的 `protocol` 是中心认到的版本 |
| `aigit request --stream` | 一行一个请求、一行一个回答，读到标准输入结束才退出。要连着问很多句时只起一个 aigit |

运行 aigit 时用环境变量 `AIGIT_EXE` 里的那个程序：它就是叫起你的那个 aigit，不依赖 PATH 上有没有、是不是同一个版本。

用 Rust 写的插件可以直接用 `aigit-plugin-kit` 的 `center`：`request`、`answer`（失败时把错误码、`message`、`data` 原样交回，`Refused`）、`latest_open`、`last_event`、`events`、`queue_wait`，和开着的 `Stream`；登记用 `aigit::set_points`，占目录用 `aigit::hold`。
