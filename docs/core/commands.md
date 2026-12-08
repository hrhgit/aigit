# 命令

给人和 agent 用的：`init`、`connect`、`sync`、`merge`、`land`、`status`、`new`、`close`、`abandon`、`revert`。

`aigit revert <落地提交 | 改动号>` 撤回一次落地；`aigit revert --to <提交>` 把主干退回到那个提交的内容（见 `merge.md` 的“撤回一次落地”和“退回到某个提交”）。两种都和 `land` 一样等结果（退回时退出码 1，还要等时 2），加 `--no-wait` 排上队就返回；`-m` 给撤回提交写说明。它包的是请求 `{"op":"revert",...}`：退回到某个提交是这个请求多了一个可选字段 `to`，所以不加协议版本号；旧的中心不认识 `to`，只给了 `to` 的请求在那里报 `usage`，不会退错。请求还可以带可选字段 `who`（三段名字对象 `{"name","email","machine","machine_id","agent"}`，见 `names.md`），写发起撤回的那一方；不写或写 `null` 时用中心所在仓库的本机身份，让远端撤回和本机走同一条路。

偏向给程序用的命令：`publish`、`events`、`ls`、`show`、`dirs`、`queue ls|run|retry|cancel`、`plugin ls|run|add|remove`、`request`。除 `request` 默认输出 JSON 外，其余所有命令默认都输出给人看的中文文字，加 `--json` 才输出固定字段的 JSON（字段只加不改）。所有命令都接受全局选项 `-C <目录>`（在指定目录运行）和 `--json`。插件当命令用时（`aigit <插件> …`），`--json` 写在插件名前面也交给插件，`aigit --json <插件> …` 和 `aigit <插件> --json …` 一样；两处都写了只交一个。

常用子命令参数与退出码：

| 命令 | 常用参数 | 退出码 |
|---|---|---|
| `init` / `connect` | `init [--main <分支>]`；`connect <路径> [--name <名字>]` | 0 成功，1 失败 |
| `sync` / `merge` / `publish` | `[--title <标题>] [--label <键=值>…]`；`publish` 另有 `[--path <路径>…]` | 0 成功，1 失败 |
| `land` / `revert` | `[-m <说明>] [--no-wait]`；`land` 可带标题和标签；`revert` 接 `<落地\|改动>` 或 `--to <提交>` | 0 落地或排上队，1 被退回/失败，2 hook 说还要等 |
| `status` | `[--no-plugins]` | 0 成功，1 失败 |
| `events` / `ls` / `queue ls` | `events [--since N] [--change ID] [--limit N] [--wait 秒]`；`ls`/`queue ls` 可加 `--all` | 0 成功，1 失败 |
| `queue cancel` / `retry` | `cancel <号>`；`retry <号>` | `cancel` 未取消成返回 1；`retry` 不在等仍返回 0 |
| `plugin add` / `remove` | `<名字> [--on-event] [--pre-land]` | 0 成功，1 失败 |

`aigit plugin add <名字> [--on-event] [--pre-land]` 把插件登记到本机仓库配置 `aigit.onEvent`、`aigit.preLand`（至少选一个点，重复登记不重复写）；`aigit plugin remove <名字> [--on-event] [--pre-land]` 撤掉登记（不带点选项时两边都撤，没登记不报错）。两者的 `--json` 固定给出 `ok`、`name`、`installed`、`changed`、`points`。

`aigit status [--no-plugins]` 除了工作目录本身的状态，还先将待交事件落盘再返回（所以刚落地就能马上看到 `landed` 事件；高频的 `publish` 照旧只看已落盘事件不刷盘），文本输出会在当前版本已落地未撤回时直说“当前版本已落地”，并在 `catch_up` 自动关闭改动后的下一次 `status` 一次性带上“上一个改动 … 已落地”（JSON 里的 `last_landed`）。它读取主干上的 git notes（`refs/notes/aigit`）时在最近 50 个第一父提交里按来源各自往回找最新一段，不同插件的说明互不覆盖，较早提交上的说明标明“非当前主干”。同时并行调用登记在 `aigit.preLand`、`aigit.onEvent` 里的每个插件的 `aigit-<名字> status --json`（单个时限 `aigit.pluginStatusTimeout`，默认 2 秒；加 `--no-plugins` 跳过）。`--json` 的 `plugins` 数组给每个插件列 `name`、`ok`、`error`、`alarm_count`、`alarms`、`held_count`、`held`；找不到程序、超时、退出非 0 或输出不是合法 JSON 时 `ok` 为 false 并写明 `error`。`--json` 另有 `queue_alarms`：排上队超过 `aigit.queueAlarm` 还没离开队列的请求，按号排，每项有 `entry`、`change`、`version`、`state`、`enqueued`、`waited`（排了几秒）、`ahead`（前面还有几个）、`by` 和 `message`（停在一边等时，等谁、它说的原因；别的状态是 `null`），见 `merge.md` 第 4 节。给人看的输出末尾一段“警报：”，把排得久的请求、`main` 分支对齐异常（被挡住、冲突、无共同历史或符号引用）和插件的警报放在一起，一条一行：请求说号、改动、排了多久、卡在哪；主干分支说原因的第一行；插件每个最多列 3 条警报，各取 `text` 的第一行，多的说还有几条。没有警报不多说。

`aigit queue cancel <号>` 没取消成（已经在落、已经落了、被退回了、没有要落的、号不存在）时退出码 1，`--json` 是 `ok: false`，`error` 是 `cannot_cancel`（号不存在是 `not_found`），`message` 说清原因，`data` 是请求现在的样子；顶层也照旧给请求现在的各个字段（`entry`、`state`、`detail` 等，和这个回答还不是错误时一样，字段只加不改），只有 `message` 是原因，请求自己的说明在 `data.message` 里。已经取消了的再取消照样成功。`aigit queue retry <号>` 遇到不在等的请求不算错：退出码 0，回答是请求现在的样子，另有 `retried`（现在是不是排着或正在问）和 `message`（没重问时说为什么）。

`aigit request` 从标准输入读一个 JSON 请求、输出 JSON 回答，是内核唯一的入口，其余命令都是它的包装。以后多机传输就是把这个请求送到另一台机器上去执行。

**请求的格式有版本号。** 发请求的和中心不一定是同一个版本的 aigit：插件、别的机器上的 aigit 都会发请求。请求里的 `protocol` 说它是按第几版的格式写的，不写就是第 1 版，现在只有这一版。中心认第 1 版到它自己的那一版；比这新的（或者不到 1 的）一律拒绝，错误码 `protocol`，`data` 里写着请求的版本和中心认的范围（`oldest`、`newest`），什么也不做，不猜。`protocol` 不是整数报 `usage`。`aigit request` 的每个回答都带上 `protocol`，是中心认到的最新一版，发请求的从任何一个回答就知道对面认到哪一版。格式改了不兼容的地方才加一版；只是加了新的操作或新的可选字段不加，旧的中心对不认识的操作照样报错。写 `"protocol":1` 和不写是同一个请求，带同一个请求号重发不算换了内容。`protocol` 是大到存不下的整数，也按“比中心新”拒绝。

**拒绝之前什么都不做。** 请求不是合法的 JSON、格式版本不认、`request_id` 不是字符串（写 `null` 和不写一样）：这几样在打开中心之前就查，被拒绝的请求什么都没做，连每条命令开头的那些事（对齐分支、结束目录已经不在的改动）也没做。被拒绝时，`aigit request` 的错误回答里同样带着中心认到的 `protocol`。

请求可以带字符串 `request_id`。aigit 对去掉 `request_id` 后的规范化 JSON 求摘要。同号、摘要相同的请求在 7 天内返回第一次保存的成功回答。同号、摘要不同报 `request_reused`，旧记录没有摘要时在过期前报 `request_unknown`，都指出请求号。核对主干、读 git 对象、写版本引用等准备工作在库写锁外完成；查号、操作在库里的修改和保存回答由同一个写事务原子提交，进程在提交前退出时库里的修改和回答一起回滚；提交后再在锁外做提示性的冲突重算或引用清理，不把锁持有到 git 子进程或冲突重算上。写带号请求时删掉超过 7 天的记录。

只读操作 `status`、`show`、`latest`、`events`、`queue`、`entry`、`main`、`changes` 每次查询当前状态，忽略请求号。`publish` 先建立按提交号命名的版本引用。进程在提交事务前退出，重发仍用这个提交号和引用，再补写版本记录。`merge` 可能留下按内容寻址的对象，重发时以当时的主干重新算。`enqueue`、`cancel`、`retry` 和 `close` 对队列或改动的修改都在库里。

**改动是从哪个目录交上来的。** `publish` 可以带 `dir`：一个对象，说这个版本是从哪个工作目录交上来的。中心按原样记下每个改动最近一次说的那个，改动关了也留着；`show` 的回答里是 `dir`（没人说过是 `null`）。命令行在工作目录里发版本时写上 `machine`（哪台机器：本机中心第一次用时起的一个随机号）、`path`（目录）、`git_dir`（它的 git 目录，相对仓库的 git 公共目录）、`id`（目录自己的号，认出删掉又建的同名目录）。目录还在不在只有它那台机器看得出，所以由命令行这一层在 `show` 的 `dir` 里加上 `gone`：`true` 是 git 已经没有这个目录、那里现在是后来建的同名目录、或者目录本身没了；`false` 是还在；别的机器上的目录是 `null`。以后接上游，别的机器的目录也放得下，不用改格式。`dir` 是可选字段，不加协议版本；不是对象报 `usage`。

`close` 可以带 `"unless_queued": true`：改动还有排着、正在问、正在落或在等的落地请求（撤回请求不算）时不关，回答里改动还开着；查和关在同一个写事务里。目录没了时结束改动用的就是它。关掉改动不取消撤回它的落地的请求。

**一次问一批改动：`latest`。** `{"op":"latest","ids":[改动号…]}` 一次给出一批改动最新的一版，照 git 的 `cat-file --batch`：回答的 `changes` 按问的次序一个号一项，每项带 `id`（问的号，可以是前缀）和 `ok`。找到的一项有 `show` 里除了历史以外的那些：`change`、`version`（最新的一版）、`versions`（共几版）、`dir`（命令行同样加上 `gone`）；不带 `all_versions`、`landed`、`conflicts`、`queue`。找不到、号写得不对的那一项 `ok` 是 `false`，带 `error`、`message`，不连累别的。`ids` 不是列表、超过 1000 个时整个请求报 `usage`。是只读操作，新加的操作，不加协议版本；旧的中心报 `usage`。

**落地提交列出改了的文件：`enqueue` 的 `files`。** 落地请求可以带 `"files": N`：落地提交的第一行后面接上“：a、b、c 等 M 个文件”，列的是这次落地让主干变了的文件（候选比主干），按名字排，最多列 N 个，多了写总数。在做候选的那一刻算，主干又动了重做候选时重算，所以不会把作者并进来的主干内容、或者主干上已经一样的文件算进去。不写或写 0 不列，照旧。不是不小于 0 的整数报 `usage`。`entry` 的回答里有 `files`。可选字段，不加协议版本。

**中心机器号与合并规则指纹。** `{"op":"main"}`、`{"op":"status",...}` 和 `aigit status --json` 的回答都带上 `machine`（本机中心的持久随机机器号，建中心或首次查询时自动生成，不用等到第一次发版本）和 `merge_rules`（当前生效的 `merge.*` 配置和 `info/attributes` 经统一规范化后的 16 位十六进制 FNV-1a 指纹，内置 git 库和 `git` 进程结果一致，供 `aigit-upstream`、`aigit-mergedriver` 等插件核对合并规则）。只加字段，不加协议版本。

**按类型过滤事件：`events` 的 `exclude`。** `{"op":"events",...}` 可以带可选字段 `exclude`（字符串列表，如 `["main_advanced"]`），在查询数据库时先跳过这些类型的事件再截断 `limit`，避免大量全局事件把小窗口占满；当返回条数少于 `limit` 时，`next` 仍前进到窗口内最新事件序号，并在非 `on_disk` 时先落盘。可选字段，不加协议版本。
