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
| `aigit request`，`{"op":"main"}` | 主干，和最新的事件序号 `last_event`：要从现在起看事件，从它往后读；`lands` 说这个中心推不推进主干（`aigit.landHere`）；`mirror` 给 `main` 分支的当前位置 `at`、对齐状态 `state` 与原因 `reason` |
| `aigit request`，`{"op":"status","change":…,"events":{"since":…}}` | 改动的现状和它 `since` 之后的事件，同一次读出来（`events`、`next`），什么都不写、不挪谁的位置；位置由读的人自己记 |
| `aigit queue ls --json` | 队列 |
| `aigit queue wait <号> --timeout <秒> --json` | 等一个请求离开队列（落了 0、hook 说还要等 2、被退回 1、到时限还在排 3）；加 `--settled` 时还要等也接着等。不用自己隔一会儿问一次 |
| `aigit plugin ls --json` | 登记了哪些插件，各自的情况 |
| `aigit request`，`{"op":"latest","ids":[…]}` 或 `{"op":"latest","open":true}` | 一批改动（或所有开着的改动）各自最新的一版，按问的次序一个号一项，找不到的那项单独说；每项有 `latest_landed`（最新一版已在主干上）、`first_base`（第一版的基线）、`change.opened_seq`，带 `"conflicts":true` 时有冲突；顶层 `main` 是同一刻的主干（见 `docs/core/commands.md`）。要看很多改动时用它，不用一个一个 `show` |
| `aigit request`，`{"op":"enqueue",…,"files":3}` | 请求落地，落地提交第一行列出这次落地让主干变了的文件，最多 3 个 |
| `aigit request`，`{"op":"enqueue",…,"request_id":"…"}` | 请求落地。一个改动只有一条在排的请求：比在排的或已经落了的版本旧，报 `replaced`（`data` 里是更新的那一版 `version`，和排着的请求号 `by` 或那次落地 `landed`）；`request_id` 此前没排到就被撤回的，不论内容直接报 `withdrawn` 拒收。带的请求号存进排队记录，回答、`aigit queue --json`、`show` 的 `queue` 里的 `request_id` 就是它，没带的是 `null`；撤回和退回也一样。`enqueue`、`revert`（含退回主干）的回答（含重放已有请求）带和 `op:"entry"` 一样的条目字段，包括 `live` |
| `aigit request`，`{"op":"queue","request_prefix":"…"}` | 按请求号前缀查仍在排队的请求（从 `asked` 表按前缀索引查，含合进别人条目的请求，只列未结束、未撤回且未被原位换版的，返回项里的 `request_id` 是命中的那个号；加 `"all":true` 查全部历史） |
| `aigit request`，`{"op":"entry","request_id":"…"}` | 按请求号找它拿到的那条排队记录（现在的样子）：带号的 `enqueue`、`revert`，包括并进别人那条的，永久认得；没排到就被撤回的（记在 `withdrawn_requests` 表）回答 `withdrawn: true`、`queued: false`、`entry: null`，不答 `not_found`；都没记过才报 `not_found`。同时核对主干，返回 `live`（`landed` 条目在主干上是否仍然生效，未撤回/未退回为 `true`，否则 `false`；非 `landed` 为 `null`）、`withdrawn`（该请求号是否已撤回）、`replaced`（该条目是否已换版）、`queued`（是否排到过条目）以及撤回/退回条目的发起人 `who` |
| `aigit request`，`{"op":"cancel","entry":…,"if_request":"…"}` 或 `{"op":"cancel","if_request":"…"}` | 按请求号条件取消：带 `entry` 时只在条目仍是那个请求号要落的那一版时撤回它，已换版或不是这个号排的报 `replaced`（`data` 里是那条现在的 `version` 和 `request_id`），什么也不动。可只带 `if_request` 不带 `entry`：已排到条目时与上面完全一致并带 `queued: true`；还没排到时在独立表 `withdrawn_requests` 永久记下该请求号已撤回，回答取消成功（`entry: null`、`state: "canceled"`、`withdrawn: true`、`queued: false`、`live: null`），之后 `enqueue`/`revert` 带这个号来一律报 `withdrawn` 拒收。多个请求合在同一个条目上时，只撤回这一个请求并回答 `withdrawn: true`、条目留在队里；全部请求都撤回后才真的取消条目。已在落地或已终结时不标撤回（`withdrawn: false`），并带和 `op:"entry"` 一样的条目字段，包括核对主干后的 `live`。查和撤回在同一次写里，中间换不了版本 |
| `aigit request`，`{"op":"advance","commit":…,"base":…,"merge":…,"landings":…,"landings_from":…}` | 把别处用 git 做的提交并进主干：带调用方看到的主干 `base`，主干被退回过就报 `rewound`；要合并写 `merge: true`；带落地说明行的报 `landing_outside`，跟着会落地的中心走时写 `landings: true`，只担保某个提交能到的落地时写 `landings_from: <提交>`（不能和 `landings: true` 同时写，见 `docs/core/main-branch.md`）。不要自己 `git update-ref refs/aigit/main` |
| `aigit request`，`{"op":"set_main","to":…,"expect":…,"why":…}` | 在 `queue.lock` 与 `branch.lock` 下非快进地把主干设为 `to`（`why` 可选）：主干已不是 `expect` 报 `stale`（`data.main` 为当前主干），`to` 不存在或不是提交报 `invalid`；按与外部挪主干相同的 `reconcile` 路径发 `main_advanced`、`landings_dropped`（带 `why`），回答带 `main`、`from`、`dropped`。不要自己 `git update-ref refs/aigit/main` |
| `aigit -C <目录> hold --key <名字> --for <秒> --json` | 占着这个目录一阵：这期间主干的新内容不自动并进来，到时自动放开；`--release` 提前放开，`--list` 看谁在占。回答有 `dir`、`held`、`holds`（每项 `key`、`until`、`left`）。后台在用目录时用它，不用自己起进程拿锁（见 `docs/core/workdir.md`） |
| `aigit request`，`{"op":"revert","to":…,"upto":…}` | 把主干退回到 `to`。带了 `upto`（你看到的主干）而中心的主干已经不是它，报 `main_moved`（`data` 里有 `upto`、`main`），什么也不排 |
| `aigit request` | 从标准输入读一个 JSON 请求，做内核的一个操作。请求可以写 `"protocol":1`，说它按第几版的格式写；中心不认的版本报 `protocol`，什么也不做。回答里的 `protocol` 是中心认到的最新一版 |
| `aigit request --stream` | 一行一个请求、一行一个回答，读到标准输入结束才退出。要连着问很多句时只起一个 aigit |

**请求号。** 带 `request_id` 的写请求，改了中心的回答保存 7 天、同号重发取回；没改动任何东西的（取消时已经在落、重问时不在等）不存，同号再发重新做一次。排队的请求拿到哪一条永久记着（见 `docs/core/commands.md`）。

运行 aigit 时用环境变量 `AIGIT_EXE` 里的那个程序：它就是叫起你的那个 aigit，不依赖 PATH 上有没有、是不是同一个版本。

用 Rust 写的插件可以直接用 `aigit-plugin-kit` 的 `center`：`request`、`answer`（失败时把错误码、`message`、`data` 原样交回，`Refused`）、`advance`、`latest_open`、`last_event`、`events`、`queue_wait`，和开着的 `Stream`；登记用 `aigit::set_points`，占目录用 `aigit::hold`，`pre-land` 的回答用 `aigit::pre_land_answer` 拼。
