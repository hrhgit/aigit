# 命令

给人和 agent 用的：`init`、`connect`、`sync`、`merge`、`land`、`status`、`new`、`close`、`abandon`、`revert`。

`aigit revert <落地提交 | 改动号>` 撤回一次落地；`aigit revert --to <提交>` 把主干退回到那个提交的内容（见 `merge.md` 的“撤回一次落地”和“退回到某个提交”）。两种都和 `land` 一样等结果（退回时退出码 1，还要等时 2），加 `--no-wait` 排上队就返回；`-m` 给撤回提交写说明。它包的是请求 `{"op":"revert",...}`：退回到某个提交是这个请求多了一个可选字段 `to`，所以不加协议版本号；旧的中心不认识 `to`，只给了 `to` 的请求在那里报 `usage`，不会退错。请求还可以带可选字段 `who`（三段名字对象 `{"name","email","machine","machine_id","agent"}`，见 `names.md`），写发起撤回的那一方；不写或写 `null` 时用中心所在仓库的本机身份，让远端撤回和本机走同一条路。

偏向给程序用的命令：`publish`、`events`、`ls`、`show`、`dirs`、`queue ls|run|retry|cancel|wait`、`plugin ls|run|add|remove`、`request`。除 `request` 默认输出 JSON 外，其余所有命令默认都输出给人看的中文文字，加 `--json` 才输出固定字段的 JSON（字段只加不改）。所有命令都接受全局选项 `-C <目录>`（在指定目录运行）和 `--json`。插件当命令用时（`aigit <插件> …`），`--json` 写在插件名前面也交给插件，`aigit --json <插件> …` 和 `aigit <插件> --json …` 一样；两处都写了只交一个。

常用子命令参数与退出码：

| 命令 | 常用参数 | 退出码 |
|---|---|---|
| `init` / `connect` | `init [--main <分支>]`；`connect <路径> [--name <名字>]`（路径已是本仓库工作树含主检出时直接登记、不快进不开改动、重跑提示已接上；非本仓库工作树已有路径报 `not_a_workdir`） | 0 成功，1 失败 |
| `sync` | `[--title <标题>] [--label <键=值>…]` | 0 成功（无阻断并入的冲突），1 遇冲突并不进来（输出与 JSON 字段照旧，`pending` 非空）或失败（如已有未解冲突标记 `unresolved`） |
| `merge` | `[--title <标题>] [--label <键=值>…]` | 0 成功（含将冲突标记写进文件供解决，与 `git merge` 遇冲突返回 1 不同，因本命令专为写出冲突标记），1 失败（如已有未解冲突标记 `unresolved`） |
| `publish` | `[--title <标题>] [--label <键=值>…] [--path <路径>…] [--release-hold <键>…]` | 0 成功（只记版本不并主干，已有冲突在 `status.conflicts` 中报告），1 失败（如已有未解冲突标记 `unresolved`） |
| `land` / `revert` | `[-m <说明>] [--no-wait]`；`land` 可带标题和标签；`revert` 接 `<落地\|改动>` 或 `--to <提交>` | 0 落地、排上队或已交给带 `auto: true` 的插件，1 被退回/失败，2 需人工处理的还要等或上一版被插件拿着（`held`） |
| `status` | `[--no-plugins]` | 0 成功，1 失败 |
| `events` / `ls` / `queue ls` | `events [--since N] [--change ID] [--limit N] [--wait 秒] [--kind 种类…] [--exclude 种类…]`；`ls`/`queue ls` 可加 `--all` | 0 成功，1 失败 |
| `queue cancel` / `retry` | `cancel <号>`；`retry <号>` | `cancel` 未取消成返回 1；`retry` 不在等仍返回 0 |
| `queue wait` | `<号> [--timeout 秒] [--settled]` | 0 落了或已在主干里，1 被退回、取消或出错，2 需人工处理的还要等（带 `auto: true` 会接着等），3 到时限还在排 |
| `hold` | `[<键> \| --key <键>] [--for <秒>] [--release] [--list]`（不带参数或 `--list` 只看不写；不连中心） | 0 成功，1 失败 |
| `plugin add` / `remove` | `<名字> [--on-event [--events <种类>…]] [--pre-land] [--status]` | 0 成功，1 失败 |
| `request` | `[--stream]` | 0（`--stream` 时每行各自说成没成） |

`aigit plugin add <名字> [--on-event [--events <种类>…]] [--pre-land] [--status]` 把插件登记到本机仓库配置 `aigit.onEvent`、`aigit.preLand`、`aigit.status`（至少选一个点，重复登记不重复写；`--events` 需配合 `--on-event`，写入多值配置 `aigit.<名字>.events` 按事件种类过滤投递），并把在 `aigit.pluginPath` 或 PATH 上找到的程序记在 `aigit.<名字>.program`（见 `plugins.md`，`--json` 里是 `program`，没找到也没记过时是 `null`）；`aigit plugin remove <名字> [--on-event] [--pre-land] [--status]` 撤掉登记（不带点选项时每个点都撤，撤 `on-event` 时一并撤 `aigit.<名字>.events`，撤 `status` 时一并删 `.git/aigit/<名字>/status.json`，每个点都撤了时程序位置也撤；没登记不报错）。两者的 `--json` 固定给出 `ok`、`name`、`installed`、`changed`、`points`。

`aigit status [--no-plugins]` 严格只读（绝不写 `aigit-work.json`），在裸仓库里也能运行：显示中心的部分（主干、`mirror`、`main_note`、队列 `queue`、`queue_alarms`、插件状态 `plugins`），不显示工作目录的部分（`--json` 里 `workdir`、`branch`、`base`、`head`、`behind`、`status` 均为 `null`）。git 在裸仓库里跑 `status` 会报错，这里不照做，原因是服务器就是裸仓库，同样需要一条命令看中心和插件状态，而 `aigit ls`、`queue ls`、`events` 本来就能在裸仓库里跑。在工作目录里，顶层的 `main`/`base`/`behind` 与 `status`/`mirror` 共享同一次主干快照（同一进程内主干未动时 `Store::reconcile` 直接复用）。除了工作目录本身的状态（含未收尾的并入主干提交 `merging` 与并入提交之下的本地提交提示 `commits_under_catch_up`），只在有属于本目录、还没落盘的可见事件时才把这些事件落盘（释放目录锁之后），没有可见新事件时不写库也不刷盘；文本输出会在当前版本已落地未撤回时直说“当前版本已落地”，`last_landed` 一直显示到下一条会写的命令（`sync`/`publish`/`land`）把它换掉或清掉，`catch_up_error` 只在主干未变且目录未到主干时现算显示。它读取主干上的 git notes（`refs/notes/aigit`）时在最近 50 个第一父提交里按来源各自往回找最新一段，不同插件的说明互不覆盖，较早提交上的说明标明“非当前主干”。同时并行问 `status` 点上的程序：`hooks/status` 和登记在 `aigit.status` 里的每个插件（有 `.git/aigit/<名字>/status.json` 直接读文件不起进程，否则运行 `aigit-<名字> status --json`，单个时限 `aigit.pluginStatusTimeout`，默认 2 秒；加 `--no-plugins` 跳过；这个点上一个都没有时照旧经 `hook::programs` 问 `aigit.preLand`、`aigit.onEvent` 里的插件，过渡用，见 `plugins.md`）。`--json` 的 `plugins` 数组给每个程序列 `name`（`hooks/status` 是空字符串）、`ok`、`error`、`alarm_count`、`alarms`、`held_count`、`held`；`held` 是可选的，插件没给时是空数组。找不到程序、超时、退出非 0 或输出不是合法 JSON 对象时 `ok` 为 false 并写明 `error`。`aigit.pluginPath` 里若有相对路径或找不到的目录，会忽略并在 `--json` 的 `plugin_path_warnings`（及文字输出的插件部分）提示一次，不报错停下。`--json` 另有 `queue_alarms`：既含排上队超过 `aigit.queueAlarm` 还没离开队列的请求（按号排，每项有 `entry`、`kind`、`change`、`version`、`state`、`enqueued`、`waited`、`ahead`、`by` 和 `message`），也含最近一次回答出现环境故障的 `pre-land` 程序警报（`alarm: "hook_infra"`、`program`、`by`、`infra: true`、`kind`、`entry`、`first_seen`、`last_seen`、`message`，该程序下次正常回答或移出配置即自动撤掉），见 `merge.md` 第 4 节与 `../plugins/pre-land.md`。给人看的输出末尾一段“警报：”，把排得久的请求、`pre-land` 故障、`main` 分支对齐异常和插件的警报放在一起，一条一行。没有警报不多说。退回事件只在还算数时显示——改动最新一条落地请求的状态（`last_entry_state`）是 `"rejected"`、被退回的版本仍是改动当前最新版本且尚未落地，不再靠事件窗口过滤；内核 `op:"status"`、`op:"changes"` 与带 `"queue": true` 的 `op:"latest"` 均带上 `last_entry_state`。

`aigit queue cancel <号>` 没取消成（已经在落、已经落了、被退回了、没有要落的、号不存在）时退出码 1，`--json` 是 `ok: false`，`error` 是 `cannot_cancel`（号不存在是 `not_found`），`message` 说清原因，`data` 是请求现在的样子；顶层也照旧给请求现在的各个字段（`entry`、`state`、`detail` 等，和这个回答还不是错误时一样，字段只加不改），只有 `message` 是原因，请求自己的说明在 `data.message` 里。已经取消了的再取消照样成功。`aigit queue retry <号>` 遇到不在等的请求不算错：退出码 0，回答是请求现在的样子，另有 `retried`（现在是不是排着或正在问）和 `message`（没重问时说为什么）。

`aigit request` 从标准输入读一个 JSON 请求、输出 JSON 回答，是内核唯一的入口，其余命令都是它的包装。以后多机传输就是把这个请求送到另一台机器上去执行。

**请求的格式有版本号。** 发请求的和中心不一定是同一个版本的 aigit：插件、别的机器上的 aigit 都会发请求。请求里的 `protocol` 说它是按第几版的格式写的，不写就是第 1 版，现在只有这一版。中心认第 1 版到它自己的那一版；比这新的（或者不到 1 的）一律拒绝，错误码 `protocol`，`data` 里写着请求的版本和中心认的范围（`oldest`、`newest`），什么也不做，不猜。`protocol` 不是整数报 `usage`。`aigit request` 的每个回答都带上 `protocol`，是中心认到的最新一版，发请求的从任何一个回答就知道对面认到哪一版。格式改了不兼容的地方才加一版；只是加了新的操作或新的可选字段不加，旧的中心对不认识的操作照样报错。写 `"protocol":1` 和不写是同一个请求，带同一个请求号重发不算换了内容。`protocol` 是大到存不下的整数，也按“比中心新”拒绝。

**拒绝之前什么都不做。** 请求不是合法的 JSON、格式版本不认、`request_id` 不是字符串（写 `null` 和不写一样）：这几样在打开中心之前就查，被拒绝的请求什么都没做，连每条命令开头的那些事（对齐分支、结束目录已经不在的改动）也没做。被拒绝时，`aigit request` 的错误回答里同样带着中心认到的 `protocol`。

请求可以带字符串 `request_id`。aigit 对去掉 `request_id` 后的规范化 JSON 求摘要。同号、摘要相同的请求在 7 天内返回第一次保存的成功回答。同号、摘要不同报 `request_reused`，旧记录没有摘要时在过期前报 `request_unknown`，都指出请求号。**回答只在请求改了中心时按号存下**（这次写留下了事件）：没改动任何东西的回答不存，比如取消时那条已经在落（`state` 是 `landing`）、`close` 带 `unless_queued` 而还有请求在排、`retry` 时那条不在等，同号再发会按那时的状态重新做一次。**排队的请求（`enqueue`、`revert`）拿到的是哪一条，按号永久记下**（库里的 `asked`），不随 7 天过期，也不因为这一版已经有别的请求在排、并进了那一条而认不出：过了 7 天同号、同内容再发，回答这条排队记录现在的样子，不再排一次；内容不同照样报 `request_reused`。`publish` 的回答和 `status` 一样是改动的现状，在冲突重算完之后读（这期间别人关了它、请求落地了它、又发了更新的一版，都在回答里；发的人按 `version.commit` 认出自己发的是不是最新一版），另加 `added`；`requests.response` 只存重放要用的 `{"added":…}`，同号重发时先核对主干（`reconcile`），只在本改动自己仍标着要重算时补算冲突，再按当前库现算回答。核对主干、读 git 对象、写版本引用等准备工作在库写锁外完成；查号、操作在库里的修改和保存回答由同一个写事务原子提交，进程在提交前退出时库里的修改和回答一起回滚；提交后再在锁外做提示性的冲突重算或引用清理，不把锁持有到 git 子进程或冲突重算上。写带号请求时删掉超过 7 天的记录。

只读操作 `status`、`show`、`latest`、`events`、`queue`、`entry`、`main`、`changes` 每次查询当前状态，忽略请求号。`publish` 先核对改动未关，再建立按提交号命名的版本引用；若写事务拒收（如并发 `closed`、`stale`），删掉本次新建的版本引用，不留孤立引用；已关闭改动的同提交重发直接报 `closed`（不改写 `origins.attached`）；已关闭改动的幂等 `close` 照样把 `origins.attached` 清为 0。进程在提交事务前退出，重发仍用这个提交号和引用，再补写版本记录。`merge` 可能留下按内容寻址的对象，重发时以当时的主干重新算。`enqueue`、`cancel`、`retry` 和 `close` 对队列或改动的修改都在库里。

**改动是从哪个目录交上来的。** `publish` 可以带 `dir`：一个对象，说这个版本是从哪个工作目录交上来的。中心按拆出的列（`machine`、`path`、`git_dir`、`dir_id`）存下每个改动最近一次说的那个，改动关了也留着，不再写旧的 `dir` JSON 列；`show` 和 `latest` 的回答里据此拼出 `dir`（没人说过是 `null`）。命令行在工作目录里发版本时写上 `machine`（哪台机器：本机中心第一次用时起的一个随机号）、`path`（目录）、`git_dir`（它的 git 目录，相对仓库的 git 公共目录）、`id`（目录自己的号，认出删掉又建的同名目录）。目录还在不在只有它那台机器看得出，所以由命令行这一层在 `show` 的 `dir` 里加上 `gone`：`true` 是 git 已经没有这个目录、那里现在是后来建的同名目录、或者目录本身没了；`false` 是还在；别的机器上的目录是 `null`。以后接上游，别的机器的目录也放得下，不用改格式。`dir` 是可选字段，不加协议版本；不是对象报 `usage`。

`close` 可以带 `"unless_queued": true`：改动还有排着、正在问、正在落或在等的落地请求（撤回请求不算）时不关，回答里改动还开着；查和关在同一个写事务里。目录没了时结束改动用的就是它。关掉改动不取消撤回它的落地的请求。

**一次问一批改动：`latest`。** `{"op":"latest","ids":[改动号…]}` 一次给出一批改动最新的一版，照 git 的 `cat-file --batch`：回答的 `changes` 按问的次序一个号一项，每项带 `id`（问的号，可以是前缀）和 `ok`。找到的一项有 `show` 里除了历史以外的那些：`change`、`version`（最新的一版）、`versions`（共几版）、`dir`（命令行同样加上 `gone`）；不带 `all_versions`、`landed`、`conflicts`、`queue`。找不到、号写得不对的那一项 `ok` 是 `false`，带 `error`、`message`，不连累别的。`ids` 不是列表、超过 1000 个时整个请求报 `usage`。是只读操作，新加的操作，不加协议版本；旧的中心报 `usage`。

**落地提交列出改了的文件：`enqueue` 的 `files`。** 落地请求可以带 `"files": N`：落地提交的第一行后面接上“：a、b、c 等 M 个文件”，列的是这次落地让主干变了的文件（候选比主干），按名字排，最多列 N 个，多了写总数。在做候选的那一刻算，主干又动了重做候选时重算，所以不会把作者并进来的主干内容、或者主干上已经一样的文件算进去。不写或写 0 不列，照旧。不是不小于 0 的整数报 `usage`。`entry` 的回答里有 `files`。可选字段，不加协议版本。

**中心机器号与合并规则指纹。** `{"op":"main"}`、`{"op":"status",...}` 和 `aigit status --json` 的回答都带上 `machine`（本机中心的持久随机机器号，建中心或首次查询时自动生成，不用等到第一次发版本）和 `merge_rules`（当前生效的合并规则——见 `merge-check.md` 的“合并规则”——经统一规范化后的 16 位十六进制 FNV-1a 指纹，内置 git 库和 `git` 进程结果一致，供 `aigit-upstream`、`aigit-mergedriver` 等插件核对合并规则）。只加字段，不加协议版本。

**按类型过滤事件：`events` 的 `exclude`。** `{"op":"events",...}` 可以带可选字段 `exclude`（字符串列表，如 `["main_advanced"]`），在查询数据库时先跳过这些类型的事件再截断 `limit`，避免大量全局事件把小窗口占满；当返回条数少于 `limit` 时，`next` 越过跳过的事件，但只越到已经落了盘的最新序号为止：交出去的序号都已落盘，又不为别人的事件等磁盘（还没落盘的那几条下次再看一眼）。可选字段，不加协议版本。

**按类型过滤事件：`kinds`。** `{"op":"events",...}` 还可以带 `kinds`（字符串列表，只要这几种；空列表和不写一样，都要），和 `exclude` 可以一起写，同样在截断 `limit` 之前查。没有合适的事件时 `next` 一样越过看过的，读的人下次接着往后读。`aigit events` 的 `--kind`、`--exclude` 就是这两个字段，`--wait` 时只等合适的事件。只想要某几种事件的插件（`aigit-test` 只看 `landed`、`main_advanced`、`reverted`）不用再一批批读完全部。可选字段，不加协议版本。

**改动和它的事件一次读：`status` 的 `events` 与 `on_disk`。** `{"op":"status","change":…,"events":{"since","limit","kinds","exclude","on_disk"}}` 在同一次读（一个快照）里给出改动的现状和这个改动 `since` 之后的事件（字段同 `op:"events"` 带 `change`），回答多出 `events` 和 `next`，两者不会对不上。请求带 `on_disk: true`（顶层或 `events.on_disk`）时，回答里交出的序号（`next`、`last_event`、未落盘的 `opened_seq`）一律截到 `events_durable`（超过 `events_durable` 的 `opened_seq` 为 `null`），`request::handle` 不刷盘；不带时统一在回答离开前落盘（见 `merge.md`）。`events` 不是对象报 `usage`。命令行的 `status`、`publish`、`sync`、`land` 都用它读本目录的改动和事件。只加字段。

**最新的事件序号：`main` 的 `last_event`。** `{"op":"main"}` 的回答带 `last_event`：现在最新的事件序号，交出来之前已落盘，从它往后读不会漏，也不会被以后的事件占用。要“从现在起看”的插件问它，不再借 `aigit plugin ls` 或从 `since: 0` 翻到头。只加字段。

**一次看所有开着的改动：`latest` 的 `open`、`conflicts` 和 `queue`。** `{"op":"latest","open":true}` 不写 `ids`，给出所有开着的改动，先开始的在前（同一秒按号）；`ids` 和 `open` 只能写一个，都不写报 `usage`。每项另有 `latest_landed`（最新的一版已经落地、没被撤回）、`first_base`（第一版的基线：目录后来跟上了主干，基线往前走，这个不变）；带 `"conflicts": true` 时每项另有 `conflicts`，和 `status` 的一样；带 `"queue": true` 时每项另有 `queue`（最近一次落地请求）和 `last_landed`（`{version, head, main}`，最近一次落成且未撤回的版本）。回答顶层有 `main`：读这一批的那一刻的主干，和各项在同一次读里。看所有改动的插件（`aigit-bigfile`、`aigit-crosscheck`、`aigit-web`）用一次 `latest`，不再 `ls` 之后一个一个 `show`。`aigit dirs --status --json` 复用这一条查询，一次给出全部工作目录及其当前开着改动的 `status`（含 `version`、`queue`、`last_landed`、`conflicts`）与顶层 `main`，给按批次处理事件的插件一次读全多个目录的现状。

**改动是什么时候开始的：`opened_seq`。** `status`、`show`、`latest` 里的 `change` 和 `status` 的每个冲突都带 `opened_seq`：那个改动的 `opened` 事件的序号（和主干的冲突是 `null`；事件没了也是 `null`）。两个改动谁先开始，比这两个数就知道，不用读事件。只加字段。

**等一个请求：`aigit queue wait`。** `aigit queue wait <号>` 和 `land`、`revert` 共用同一个等待循环：进入循环前先踢一次队列处理程序，之后每两秒再看有没有活或到期的 `waiting`；在 `pre-land` hook 里运行立即报 `nested`。落了或内容已在主干里退出码 0，需人工处理的还要等退出码 2，带 `auto: true` 的还要等默认接着等到终结或到时限，被退回、取消报 `rejected`、`canceled`（请求在 `data.entry`），退出码 1。加 `--settled` 时所有还要等都接着等。`--timeout <秒>` 到了还在排，退出码 3，回答是 `{"entry":…,"timed_out":true}`。只读库、不读 git，不用插件自己隔几十毫秒起一个 `aigit request` 去问。

**一个进程问很多句：`aigit request --stream`。** 从标准输入一行读一个请求，一行写一个回答，按次序，答完一句才读下一句；不是请求的那一行回答它的错误（带 `protocol`），接着读；空行跳过；读到头就退出，所以内核仍然不常驻。每一行和单独跑一条命令走同一套开头核对和收尾：开头按文件戳记只缓存自上一行以来没变的部分（`state.db` 换了重开中心，git 配置或钩子目录变了重读配置并登记新插件，主干引用或工作树清单变了重做对齐分支与 `close_gone`），答完立即按实际状态拉起队列/铺主干处理程序、向插件交付新事件、把 `refresh_errors` 和 `dropped` 写到标准错误，不等流结束。转发很多请求的程序（`aigit-upstream` 的服务器那一端）、要连着问很多句的插件用它，整批只起一个 aigit。
**把别处的提交并进主干或改写主干：`advance`。** `{"op":"advance","commit":…}` 带可选的 `base`、`merge`、`landings`、`rewind`、`why`、`message`、`who`，按主干本来的规则把用 git 做的提交并进主干；带 `rewind: true` 时在 `queue.lock` 与 `branch.lock` 下核对主干等于必填的 `base`（不对报 `stale`），允许非快进地把主干设到 `commit` 并复用 `reconcile` 路径发 `main_advanced` 与 `landings_dropped`（带 `why`），回答另带 `dropped`，`aigit request` 在该请求前跳过自动对齐、请求后按需补齐 `branch_seen`。详见 `main-branch.md` 的“把用 git 做的提交并进主干”和“这个中心跟着别的中心”。新加的操作，不加协议版本；旧的中心报 `usage`。`{"op":"main"}` 的回答另带 `lands`（见 `main-branch.md` 的“这个中心跟着别的中心”）和 `mirror`（`main` 分支对齐状态、`at`、`reason` 等）。

**退回请求的 `detail.infra`。** 队列记录与 `rejected` 事件里的 `detail.infra: true` 表示“这个版本没有被判定为不行，是环境没办成”：包括 `pre-land` hook 环境/协议故障（找不到程序、配置不合法、启动失败、超时、输出超限、回答不合法或插件显式报 `infra: true`）、内核内部出错（`reason: "error"`）、处理时需要的对象或记录缺了（`reason: "missing"`），以及落地时主干持续变动试满重试仍没赶上（`reason: "main_moved"`）。内容上的拒绝（hook 正常判定不放行、冲突 `conflict` 等）不标 `infra`。

**版本的 HEAD 与最近落成：`head` 和 `last_landed`。** `publish` 可以带可选字符串 `head`（工作目录当时的 `HEAD` 提交号），存在版本记录里（老库或没传的旧版本为 `null`）；`status`、`show`、`latest` 里的每个版本和排队记录（`entry`、`queue`、`status.queue`）都带 `head`。`status`、`show` 以及带 `"queue": true` 的 `latest` 另带 `last_landed`：`{version, head, main}`（这个改动最近一次落成且没被撤回的版本，没有是 `null`）。只加字段。
