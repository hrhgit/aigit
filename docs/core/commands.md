# 命令

外部命令包括 [who](../plus/agent/who.md)、[review](../plus/review.md)、[test local 和 exec](../plus/test-local.md)、[board 和 message](../multi/max.md)。[plugins](../plugins/packages.md) 管理本机安装的独立发行包。单数 `plugin ls` 列仓库登记的插件点。`dirs --status` 逐目录列进展、冲突和撤回情况，全中心的插件警报用 `aigit status --all` 查看。

`aigit agent turns [--since <Unix 秒>] [--json]` 查看本机的[请求记录](../plus/agent/turns.md)。

给人用和给 agent 用的：`init`、`connect`、`sync`、`merge`、`land`、`status`、`new`、`close`、`abandon`、`revert`、`hold`。日常手动落地建议带 `-m "<说明>"`（例如 `aigit land -m "修登录校验"`），或先做 `git commit`；未给 `-m` 且无待落地的本地提交时，主干提交说明会使用改动默认标题（目录名），并在落地输出里顺带提示。不认识的命令（如 `aigit log`）按 git 习惯先说明“不是 aigit 的命令，见 aigit --help”并列出相近或常用对应命令（如 `git log` / `aigit events` / `aigit ls --all`），只有在像调用外部插件（已登记、知名插件名、配置了 `aigit.pluginPath` 或带插件子命令）时才附带 `aigit.pluginPath` 提示。

`aigit revert <落地提交 | 改动号>` 撤回一次落地；`aigit revert --to <提交>` 把主干退回到那个提交的内容（见 `merge.md` 的“撤回一次落地与退回到某个提交”）。两种都和 `land` 一样等结果（被拒或失败时退出码 1，需人工处理的还要等时 2），加 `--no-wait` 排上队就返回；`-m` 给撤回提交写说明。它包的是请求 `{"op":"enqueue",...}`：撤回一次落地发 `revert`（命令行给改动号时先用 `changes` 查出最近未撤回落地再发；本机中心查不到时再在主干最近 10000 步可达历史里按 `Aigit-Change` 尾注找最近未撤回的落地提交，仍找不到再报 `not_found` 并提示改传主干上的落地提交号），退回到某个提交发 `to` 与必填的 `expect.main`（先读当前主干再发，对不上报 `changed`）。请求还可以带可选字段 `who`（三段名字对象 `{"name","email","machine","machine_id","agent"}`，见 `names.md`），写发起撤回的那一方；不写或写 `null` 时用中心所在仓库的本机身份。撤回发生冲突时，清单列出主干历史里既在被撤落地之后，又改过冲突文件的提交，按拓扑从新到旧排列。落地列在 `data.blocking`（`commit`、`change`、`title`，其中 `title` 取主干落地提交说明第一行，首行为空时退回改动标题），普通提交列在可选的 `data.blocking_commits`（`commit`、`title`）。合并提交和经合并带进来的侧支也列。只有清单中的落地才提示用 `aigit revert` 撤回。他机落地的版本还没传来时，改动号和标题取自落地提交。加 `--no-wait` 时，如果撤回已经落地，命令返回前就检查并关闭无人挂着且没有排队的本机重开改动。等待结果的 `land` / `revert` 在落成后（`aigit.follow` 开启时）会提前拉起后台对齐并最多等 1.5 秒待 `main` 分支和主检出跟上，超时仍落后或受阻时在输出里照实说明（`revert` 的 `--json` 一并带上 `mirror`）。

偏向给程序用的命令：`publish`、`events`、`ls`、`show`、`dirs`、`hold`、`queue ls|run|retry|cancel|wait`、`plugin ls|run|add|remove`、`request`。除 `request` 默认输出 JSON 外，其余所有命令默认都输出给人看的中文文字，加 `--json` 才输出固定字段的 JSON（字段只加不改）。所有命令都接受全局选项 `-C <目录>`（在指定目录运行）和 `--json`。插件当命令用时（`aigit <插件> …`），`--json` 写在插件名前面也交给插件，`aigit --json <插件> …` 和 `aigit <插件> --json …` 一样；两处都写了只交一个。

常用子命令参数与退出码：

| 命令 | 常用参数 | 退出码 |
|---|---|---|
| `init` / `connect` | `init [--main <分支>]`；`connect <路径> [--name <名字>]`（路径已是本仓库工作树含主检出时直接登记、不快进不开改动、重跑提示已接上；非本仓库工作树已有路径报 `not_a_workdir`） | 0 成功，1 失败 |
| `sync` | `[--title <标题>] [--label <键=值>…]` 或 `--recover [<确认码>]` | 0 成功（无阻断并入的冲突），1 遇冲突并不进来（输出与 JSON 字段照旧，`pending` 非空）或失败（如已有未解冲突标记 `unresolved`） |
| `merge` | `[--title <标题>] [--label <键=值>…]` | 0 成功（含将冲突标记写进文件供解决，与 `git merge` 遇冲突返回 1 不同，因本命令专为写出冲突标记），1 失败（如已有未解冲突标记 `unresolved`） |
| `publish` | `[--title <标题>] [--label <键=值>…] [--path <路径>…] [--release-hold <键>…] [--catch-up] [--agent-on-change]` | 0 成功（默认只记版本；`--catch-up` 先释放指定的占位，有错过的自身落地时先跟随，忙或受阻时报 `busy` 或 `blocked`。仅有同伴更新时先记本地版本，再尝试安全跟随，跟随受阻不否定已经完成的发布。已有冲突在 `status.conflicts` 中报告），1 失败（如已有未解冲突标记 `unresolved`） |
| `land` / `revert` | `[-m <说明>] [--no-wait]`；`land` 可带标题和标签（未给 `-m` 且未给 `--title` 时，若待落地版本的树与 HEAD 一致，默认取基线和主干之外最新的非合并提交完整说明并去 git 注释行，否则用改动标题）；`revert` 接 `<落地\|改动>` 或 `--to <提交>` | 0 落地、排上队或已交给带 `auto: true` 的插件，1 被拒或失败，2 需人工处理的还要等 |
| `status` | `[--no-plugins] [--record-only] [--all-reverted \| --all]` | 0 成功，1 失败 |
| `events` / `ls` / `queue ls` | `events [--since N] [--change ID] [--limit N] [--wait 秒] [--kind 种类…] [--exclude 种类…]`；`ls --all` 列出全部改动并按关闭原因标出 `[已落地]`/`[已撤回]`/`[已放弃]`/`[已关闭]`（`--json` 带 `close_reason`）；`queue ls` 可加 `--all` | 0 成功，1 失败 |
| `queue cancel` / `retry` | `cancel <号>`；`retry <号>` | `cancel` 未取消成返回 1；`retry` 不在等仍返回 0 |
| `queue wait` | `<号> [--timeout 秒] [--settled]` | 0 落了或已在主干里，1 被拒、取消或出错，2 需人工处理的还要等（带 `auto: true` 会接着等），3 到时限还在排 |
| `hold` | `[<键>] [--for <秒>] [--release] [--list]`（`--for` 默认 `600` 秒；不带参数或 `--list` 只看不写；不连中心） | 0 成功，1 失败 |
| `plugin add` / `remove` | `<名字> [--on-event [--events <种类>…]] [--pre-land] [--status]` | 0 成功，1 失败 |
| `request` | `[--stream [--after-finish]]` | 单次成功返回 0，失败返回 1。流式请求逐行报告结果，读到头返回 0 |

`publish` 的 `carried_version` 是本目录当前携带的版本，未携带时为 `null`。`status.version.commit` 是中心的最新版本。别人代发后，本地内容没变时重复发布仍成功，`published` 为 `null`。自动落地前要核对两个版本一致，有差异先用 `aigit sync` 接上。`--agent-on-change` 只在需要记新版本时写当前身份，单独切换身份不会触发发布。

`aigit plugin add <名字> [--on-event [--events <种类>…]] [--pre-land] [--status]` 把插件登记到本机仓库配置 `aigit.onEvent`、`aigit.preLand`、`aigit.status`（至少选一个点，重复登记不重复写；`--events` 需配合 `--on-event`，写入多值配置 `aigit.<名字>.events` 按事件种类过滤投递；带 `--on-event` 且中心已初始化时，当场记下初始 `event_seen:<名字>` 游标，从当前已落盘的最新事件算起），未指定 `aigit.<名字>.program` 时，把在 `aigit.pluginPath` 或 PATH 上找到的程序记在 `aigit.<名字>.registered`（见 `plugins.md`，`--json` 里是 `program`，没找到也没记过时是 `null`；带 `--on-event` 时另含 `events`）；`aigit plugin remove <名字> [--on-event] [--pre-land] [--status]` 撤掉登记（不带点选项时每个点都撤；撤 `on-event` 时一并撤 `aigit.<名字>.events`，仓库外也不再配置时删 `event_seen:<名字>`/`event_failed:<名字>`；撤 `--pre-land` 且仓库外不再配置时一并删 `hook_health:<名字>`；本地各点都撤了时清除自动登记，保留显式路径；没登记不报错）。两者的 `--json` 固定给出 `ok`、`name`、`installed`、`changed`、`points`；`add` 另带 `program`（及 `--on-event` 时的 `events`），`remove` 不带 `program`、固定另带 `still`（仍在仓库外配置里登记着的点）。

`aigit status [--no-plugins] [--all-reverted | --all]` 不恢复中断的写盘、不收尾目录里的 `merging`/`following`、不改名坏掉的状态文件（坏了就报出来，留给下一条写的命令；照常叫醒后台跑队列、让内核落排队的条目，并在主检出没有中断或损坏状态时按 `aigit.follow` 带主检出跟主干），在裸仓库里也能运行：显示中心的部分（主干、`mirror`、`main_note`、队列 `queue`、`queue_alarms`、插件状态 `plugins`），不显示工作目录的部分（`--json` 里 `workdir`、`dir_id`、`branch`、`base`、`head`、`behind`、`status`、`unpublished`、`record` 均为 `null`）。git 在裸仓库里跑 `status` 会报错，这里不照做，原因是服务器就是裸仓库，同样需要一条命令看中心和插件状态，而 `aigit ls`、`queue ls`、`events` 本来就能在裸仓库里跑。在工作目录里，顶层的 `main`/`base`/`behind` 与 `status`/`mirror` 共享同一次主干快照（同一进程内主干未动时 `Store::reconcile` 直接复用）。除了工作目录本身的状态（含未收尾的并入主干提交 `merging`、并入提交之下的本地提交提示 `commits_under_catch_up`、挡住自动跟主干的本地文件 `catch_up_blocked` 与尚未发布的本地提交 `unpublished: {"commits","files"}`），只在有还没落盘的新事件时才把事件落盘（释放目录锁之后），所有事件均已落盘时不写库也不刷盘；记录着未解冲突（`unresolved`）时，给人看的文字输出只检查这几个文件磁盘上是否仍有冲突标记（不扫整个工作区），标记已全去掉时提示“冲突标记已去掉，运行 aigit sync 收尾”（`--json` 的 `unresolved` 保持原记录）；当 `HEAD` 相对基线（或当前改动最新版本）有尚未发布的提交且树有变化时，`unpublished` 给出提交数与改动文件数，文字输出明确提示有几个提交、改了几个文件还没发布并指引运行 `aigit land`（或先 `aigit publish`），不再误说“没有进行中的改动”（`unpublished` 只读提交和树对象）；文本输出会在当前版本已落地未撤回时直说“当前版本已落地”；有 `last_landed` 时核对那次落地还算不算数（`--json` 里附 `reverted` 及重落后的 `relanded`），只在仍算数时写“上一个改动 … 已落地”，已撤回时显示撤回事实，一直显示到下一条会写的命令（`sync`/`publish`/`land`）把它换掉或清掉，`catch_up_error` 只在主干未变且目录未到主干时现算显示，`reverted` 数组列出本目录被撤的落地（每项 `landing`、`revert_commit`、`change`、`version`、`title`、`reason`、`reason_body`、`default_reason`、`superseded`、`files`），排法见下段；文字输出也列这份清单（标题之外有正文时一并印出前 4 行并去掉 `Aigit-` 尾注行，正文已包含 `git show <落地提交>` 时不重复附指引，否则附一行 `git show <落地提交>` 查看原改动；该目录在某次撤回之后又落地了新改动的，旧撤回在文字输出里收成一行计数，传 `--all` 或 `--all-reverted` 及 `--json` 照旧全给），超出时说还有几次、用 `aigit status --all-reverted` 看全部。它读取主干上的 git notes（`refs/notes/aigit`）时在最近 50 个第一父提交里按来源各自往回找最新一段，不同插件的说明互不覆盖，`main_note.latest` 每项另带从首行认出的结构化结论 `outcome`（`pass`/`ok`/`flaky`/`fail` 或 `null`）；给人看的文字输出里当前主干（`behind == 0`）上的说明照报，较早提交（`behind > 0`）上的说明只在 `outcome` 为 `fail` 时显示并标明“非当前主干”及之后还有几个提交未测（`tests` 来源）或无新说明，`pass`/`ok`/`flaky` 等不再常驻，同来源更早的失败仍被更新结果盖掉；默认只列每个来源的首行。`--all` 或裸中心另为 `outcome` 为 `fail` 的说明带出正文第一段（到第一个空行为止，最多 5 行，超出写“还有 N 行，git notes --ref aigit show <提交>”），其余照旧一行。冲突行超过 5 个文件时只列前 5 个并加“等共 N 个文件”；`sync`/`merge`/`status` 里已在并入冲突或未解文件行里列出的主干冲突文件不再重复打印第二遍；和其他未落地改动冲突时在括号里带上对方目录名（重名时给完整路径，目录已不在时不写），若对方最新一版无未提交改动且其提交已是当前 `HEAD` 的祖先或经 `git cherry` 确认都已存在，行尾注一句“（它的提交都已在这个目录里，像是接力留下的，可以关掉）”；`--json` 的 `status.conflicts` 保持与内核一致。同时并行问 `status` 点上的程序：`hooks/status` 和登记在 `aigit.status` 里的每个插件（[状态快照](../plugins/status.md#状态快照)可用时直接读取，否则运行 `aigit-<名字> status --json`，单个时限 `aigit.pluginStatusTimeout`，默认 10 秒；加 `--no-plugins` 跳过；没配 `aigit.status` 且没有 `hooks/status` 时不问谁）。`--json` 的 `plugins` 数组给每个程序列 `name`（`hooks/status` 是空字符串）、`ok`、`error`、`alarm_count`、`alarms`、`held_count`、`held`；`held` 是可选的，插件没给时是空数组。插件提供的 `notifications` 数组会一并透传。找不到程序、超时、退出非 0 或输出不是合法 JSON 对象时 `ok` 为 false 并写明 `error`。`aigit.pluginPath` 里若有相对路径或找不到的目录，会忽略并在 `--json` 的 `plugin_path_warnings`（及文字输出的插件部分）提示一次，不报错停下。`--json` 另有 `queue_alarms`：既含排上队超过 `aigit.queueAlarm` 还没离开队列的条目（按号排，每项有 `entry`、`kind`、`change`、`version`、`state`、`enqueued`、`waited`、`ahead`、`by` 和 `message`；等待 `hooks/pre-land` 时 `by` 为 `"pre-land"`，未卡在具体检查程序时为 `null`），也含最近一次回答出现环境故障的检查程序警报（`alarm: "hook_infra"`、`program`、`by`[对 `hooks/pre-land` 为 `"pre-land"`]、`infra: true`、`kind`、`entry`、`first_seen`、`last_seen`、`message`，该程序下次正常回答或移出配置即自动撤掉），见 `merge.md` 第 4 节与 `../plugins/pre-land.md`。

每次 `status` 都核对当前目录。`--json` 中的 `record` 给出本目录的结果，`record_dirs` 给出其他目录最近的未记差异或未知原因。`queue run` 在检查队列和跟随之后核对到期目录，并在等待期满时补记版本。见[改动核对与补记](record-check.md)。

文字输出先列本目录与本目录警报，再列主干摘要。当前主干的测试失败能对上投递记录时，按负责目录列已通知的块。中心警报包括排得久的条目、检查程序故障、`main` 分支对齐异常和缺少目录的插件警报。本目录和中心各列每个插件的前 3 条，其他目录的警报合计一行。`--all` 展开各目录警报和旧撤回，`--all-reverted` 只展开旧撤回。裸中心列出所有目录的警报。`--json` 始终给完整列表。详见[状态与查看](../plugins/status.md)。

被拒事件只在还算数时显示——改动最新一条 `land` 条目的状态（`last_entry_state`）是 `"rejected"`、被拒的版本仍是改动当前最新版本且尚未落地，不再靠事件窗口过滤；内核 `op:"changes"` 始终带上 `last_entry_state`。

`sync --recover` 只预演证据不足的中断步骤，不并主干、不发布，也不触发后台跟随。先看 `status` 的 `unfinished_write_detail` 和预演结果里的 `recover.paths`、`publish`、`reverts`。能自动处理的步骤直接运行普通 `sync`。不能识别的新版记录须换能读懂的版本。

核对后运行 `sync --recover <确认码>`。目录、分支、HEAD、索引、文件或记录有变，须重新预演。若发布会原样撤掉同伴的修改，先核对并恢复有关文件。确认只备份现场并归档记录，文件、暂存区和分支都保留。结果给出 `recover.backup`，同一确认码在记录已归档后重跑会带 `already: true`。之后再运行普通 `sync`。详见[中断恢复](workdir.md)。

`status`、`publish`、`sync`、`merge` 和 `land` 的 JSON 中，`dir_id` 是本工作目录的标识号（裸仓库或未登记时为 `null`）；`missed_landing` 是最早尚未跟过的自身落地，跟完为 `null`；`unfinished_write` 表示本目录或主检出存在未做完的写盘记录（`aigit-apply.json`、`mainhook.json` 或旧版 `applying`，`status` 只提示不恢复）。`caught_up_steps` 最多列最近 20 步，每步是一个四项数组，依次给基线提交、目标主干提交、两端的树；`caught_up_step_list` 是同样的几步，每步一个对象 `{"base","main","before_tree","after_tree"}`，新读者用它。主检出快进给提交树，三方并入给实际写入的树。写命令消费这份记录。`reverted` 按**撤回提交**在主干上的先后排，最新的撤回在前；同一个撤回提交撤了几笔（`revert --to`）时，再按落地在主干上的先后，新的在前。默认最多 20 条，`aigit status --all-reverted` 不设上限；`reverted_total` 给本目录被撤落地的全部条数，`reverted_skipped` 给因撤回目标提交已不存在而跳过的条数。排序只读这些落地和撤回提交跨过的那一段历史，`dirs --status` 各目录共用一次排序。`landing_agent` 和 `revert_agent` 分别取落地和撤回提交的 `Aigit-Agent`，缺失时为 `null`。`reason` 是撤回提交的说明（去掉末尾和调用方传入的 `Aigit-` 尾注行，兼容单段与多段两种格式）；`reason_body` 按 git 规矩（第一段是标题，单段多行时首行是标题）给出标题以外的正文（无正文或默认说明时为空字符串）；`default_reason` 为 `true` 表示它是程序生成的默认说明（没给 `-m` 的“撤回：<落地提交首行>”，首行为空时用改动号前 8 位或落地提交前 12 位；`--to` 的“退回到 …”），不是谁写的原因。`aigit show <改动>` 文本输出里标为 `[已撤回]` 的版本一并带上落地提交号、撤回提交号和 `git show <落地提交>` 指引。`dirs --status` 的 JSON 共用撤回事实与 `catch_up_blocked` 阻塞文件信息（读本地状态不另扫工作区），文字逐目录列出现状，并与 `status` 共用被撤回落地（含新落地后的旧撤回收起）及本地修改挡住自动跟主干的表述。

`aigit queue cancel <号>` 没取消成（已经落了、被拒了、没有要落的、号不存在）时退出码 1，`--json` 是 `ok: false`，`error` 是 `cannot_cancel`（号不存在是 `not_found`），`message` 说清原因，`data` 是条目现在的样子；顶层也照旧给条目现在的各个字段（`entry`、`state`、`detail` 等，字段只加不改），只有 `message` 是原因，条目自己的说明在 `data.message` 里。已经取消了的再取消照样成功。`aigit queue retry <号>` 只撤掉这条条目里每条 `pending` 结论各自所指对象（`about` 指定的候选或版本）上的 `pending` 结论，不动同一检查程序在另一对象上或别的检查程序已有的 `pass`/`fail` 结论，并由命令退出时拉起排队的后台程序；遇到已经结束、不在等或没有 `pending` 结论的条目不算错：退出码 0，`retried` 为 `false`，`message` 说为什么。

`aigit request` 从标准输入读一个 JSON 请求、原样转发给内核、输出 JSON 回答，是内核唯一的命令行入口，其余命令都是它的包装。多机同步不转发请求，由各台机器的同步程序各自调本机中心（见 `../multi/README.md`）。

**请求的格式有版本号。** 发请求的和中心不一定是同一个版本的 aigit。协议号现为 `2`：请求必须写 `"protocol": 2`，不写（视作旧版 `1`）或写别的整数一律拒绝，错误码 `protocol`，`data` 里写着请求的版本和中心认的范围（`oldest: 2`、`newest: 2`），什么也不做，不猜。`protocol` 不是整数报 `usage`；大到存不下的整数按“比中心新”拒绝。`aigit request` 的每个回答都带上 `protocol: 2`，发请求的从任何一个回答就知道对面认哪一版。

**原样转发与拒绝前什么都不做。** 请求不是合法的 JSON，或未通过 `request::check`（`protocol` 不是 `2`、不认识的 `op`、不认识的顶层参数[含写请求传 `on_disk`、读请求传 `expect` 及已去掉的旧参数]、任一顶层或嵌套参数类型不对、不认识的 `expect`/`with`/`changes.events`/`publish.dir`/`who` 键，均报 `usage` 或 `protocol`）：这些都在打开中心之前就查，被拒绝的请求什么都没做，错误回答里同样带着中心认到的 `protocol`。合法请求经 `aigit request` 发给内核之前，命令行不做自己的顺手动作（不对齐 `main` 分支、不关已消失目录的改动、不登记事件游标）。

**幂等与条件写（`expect`）。** 写请求不再使用 `request_id`，各自靠内容幂等：同一提交 `publish` 两次、同一版 `enqueue` 两次、重复 `cancel`、`close` 或 `verdict` 都直接返回现状。带条件的写统一放在请求里的 `expect` 对象里（键不在该请求认的集合里或类型不对报 `usage`），与现状不符（含不存在的提交）时统一报 `changed`，`data` 用和 `expect` 相同的键给出当前值：`publish` 支持 `expect.latest`；`close` 支持 `expect.queued: false`；`enqueue` 退回到某个提交（`to`）必须带 `expect.main`；`advance` 支持 `expect.main`；`cancel` 支持 `expect.version`。全部 12 个请求都拒绝不认识的参数（含旧操作 `status`/`show`/`latest`/`entry`/`revert`/`retry` 和旧参数 `request_id`/`previous`/`unless_queued`/`if_request`/`request_prefix`/`base`/`upto`），报 `usage`。`publish` 和 `close` 的回答和 `op:"changes"` 的单项一致（含 `conflicts`、`landings`、`queue`）另加顶层 `main`（`publish` 另加 `added`，并在冲突重算完之后现算回答）。

只读操作 `changes`、`events`、`queue`、`main`、`merge` 每次查询当前状态（统一的核对主干、推进排队与落盘规则见 `../plugins/kernel-interface/README.md`）。`publish` 先核对改动未关，再建立按提交号命名的版本引用；若写事务拒收（如并发 `closed`、`changed`），删掉本次新建的版本引用，不留孤立引用；已关闭改动的同提交重发直接报 `closed`（不会重新挂上目录）；已关闭改动的幂等 `close` 照样清掉目录附着状态。`merge` 可能留下按内容寻址的对象，重发时以当时的主干或 `theirs` 重新算。`enqueue`、`cancel`、`verdict`、`advance` 和 `close` 在 `queue.lock` 内修改队列或改动。

**改动是从哪个工作目录交上来的。** `publish` 可以带 `dir`：一个对象，说这个版本是从哪个工作目录交上来的。中心按字段（`machine`、`path`、`git_dir`、`dir_id`）存下每个改动最近一次说的那个，改动关了也留着；`op:"changes"` 带 `with: ["dir"]` 时拼出 `dir`（四项全空是 `null`）。命令行在工作目录里发版本时写上 `machine`（哪台机器：本机中心第一次用时起的一个随机号）、`path`（目录）、`git_dir`（它的 git 目录，相对仓库的 git 公共目录）、`id`（目录自己的号，认出删掉又建的同名目录）。目录还在不在只有它那台机器看得出，所以由命令行这一层在 `op:"changes"`（带 `dir`）和 `show` 的 `dir` 里加上 `gone`：`true` 是 git 已经没有这个目录、那里现在是后来建的同名目录、或者目录本身没了；`false` 是还在；别的机器上的目录是 `null`。`dir` 不是对象报 `usage`。

`close` 带 `"expect": {"queued": false}` 时：改动还有排着的 `land` 条目（撤回条目不算）就不关，报错误码 `changed`（`data.queued: true`）；查和关在 `queue.lock` 与同一个写事务里。目录消失或无人挂着的撤回重开改动都用这个条件关闭。关掉改动不取消它的撤回条目。

**统一读改动：`changes`。** `{"protocol":2,"op":"changes",…}` 取代原来的 `status`、`show`、`changes`、`latest` 四个请求，统一在同一个存储快照里返回：

- 选哪些与筛选：`ids`（改动号或前缀列表，最多 1000 个，回答按问的次序一项一个，找不到或写法不对的项为 `{"id","ok":false,"error","message","data"?}` 不连累别的）、`open: true`（所有开着的改动，按 `created, id` 升序）、`all: true`（全部改动）最多写一个；另可配筛选 `attached: true`（本机仍附着且开着）、`dir_id`（指定工作目录）、`heads`（至少有一版的 `head` 在其中），可以组合（逻辑与），作用域和筛选至少写一个，否则报 `usage`。`ids` 与筛选联用时，已有但不满足筛选条件的改动直接略过。
- 要哪些明细（可选 `with` 字符串列表，不认识的名字报 `usage`）：`versions`、`conflicts`、`landings`、`queue`、`dir`。完整字段表见 `../plugins/kernel-interface/reads.md`。
- 同快照附带事件（可选 `events` 对象：`since`、`limit`、`kinds`、`exclude`、`on_disk`）：回答多出 `events` 和 `next`（带 `ids` 时只含所命中且通过筛选的改动的事件、不含中心级事件；`open`/`all` 或仅带筛选条件的非 `ids` 查询含中心全部事件）。顶层 `last_event` 始终为快照内最新事件序号；带 `on_disk: true`（仅 5 个读请求接受，写请求一律拒收；`changes` 顶层或 `events.on_disk` 写 `true` 均生效）时，只读已落盘事件并把交出的序号（`next`、`last_event`、未落盘的 `opened_seq`）截到 `events_durable` 不刷盘，否则在回答离开前只要有新事件就统一落盘（见 `merge.md`）。

命令行 `status`、`show`、`ls`、`dirs --status`、`publish`、`sync`、`land`、`close` 都发 `op:"changes"`，在命令行层把回答对回各自的 `--json` 旧字段名（如 `version`/`all_versions`/`landed`/`last_landed`），命令行 `--json` 输出保持不变。

**落地提交列出改了的文件：`enqueue` 的 `files`。** 落地条目可以带 `"files": N`：落地提交的第一行后面接上“：a、b、c 等 M 个文件”，列的是这次落地让主干变了的文件（候选比主干），按名字排，最多列 N 个，多了写总数。在做候选的那一刻算，主干又动了重做候选时重算。不写或写 0 不列，照旧。不是不小于 0 的整数报 `usage`。`queue` 的回答里有 `files`。

**中心机器号与合并规则指纹。** `{"protocol":2,"op":"main"}` 和 `aigit status --json` 的回答带上 `machine`（本机中心的持久随机机器号，建中心或首次查询时自动生成）和 `merge_rules`（当前生效的合并规则——见 `merge-check.md` 的“合并规则”——经统一规范化后的 16 位十六进制 FNV-1a 指纹，内置 git 库和 `git` 进程结果一致）。

**按类型过滤事件。** `{"protocol":2,"op":"events",…}` 可带 `kinds`（只要这几种，空列表和不写一样）和 `exclude`（跳过这几种，如 `["main_advanced"]`），两者可一起写，在截断 `limit` 之前过滤。没有合适的事件或返回条数少于 `limit` 时，`next` 越过跳过的事件，只越到已落盘的最新序号为止。`aigit events` 的 `--kind`、`--exclude` 就是这两个字段。

**等到有合适的事件。** `aigit events --wait 秒` 把秒数换成 `events` 请求的 `wait_ms`（非负整数毫秒）。有匹配项立即返回，到时仍没有就返回空列表和 `next`。等待中放开读锁，其他命令可以写入和整理数据文件。网页和多机程序可以使用同一个[读请求](../plugins/kernel-interface/reads.md#events)。

**最新的事件序号与排着的条目数：`main` 的 `last_event` 与 `wanted`。** `{"protocol":2,"op":"main"}`（以及 `op:"changes"`）的回答带 `last_event`（已落盘的最新事件序号）；`main` 另带 `wanted`（排着的条目数），命令出口靠这一条查询判断空队列。

**改动是什么时候开始的：`opened_seq`。** `op:"changes"` 的每项和每个冲突（以及命令行 `status`、`show`）都带 `opened_seq`：那个改动的 `opened` 事件的序号（和主干的冲突或事件没了是 `null`）。两个改动谁先开始，比这两个数就知道，不用读事件。

**等一条队列条目：`aigit queue wait`。** `aigit queue wait <号>` 和 `land`、`revert` 共用同一个等待循环：进入循环前先拉起一次排队的后台程序并读一次 `op:"queue" {entry}`，之后轮询轻量的 `op:"main"`（`on_disk: true`）的 `last_event`，仅在 `last_event` 变化时再读 `op:"queue" {entry}`（每两秒照常检查并按需拉起排队的后台程序）；在检查程序里运行立即报 `nested`。落了或内容已在主干里退出码 0，需人工处理的还要等退出码 2，带 `auto: true` 的还要等默认接着等到终结或到时限，被拒、取消报 `rejected`、`canceled`（条目在 `data.entry`），退出码 1。撤回冲突与直接运行 `revert` 给出相同的 `blocking`、`blocking_commits` 和 `detail`。加 `--settled` 时所有还要等都接着等。`--timeout <秒>` 到了还在排，退出码 3，回答是 `{"entry":…,"timed_out":true}`。不用插件自己隔几十毫秒反复起一个 `aigit request` 去问。

**一个进程问很多句：`aigit request --stream`。** 从标准输入一行读一个请求，一行写一个回答，按次序，答完一句才读下一句；空行跳过；读到头就退出（退出码 0），所以内核仍然不常驻。与单次 `aigit request` 一样原样转发，发请求之前不做对齐 `main` 分支、关闭已消失目录或登记事件游标等顺手动作：JSON 解析或协议预检未通过的行只写错码回答（带 `protocol`），不打开中心，也不执行收尾和缓存清理，接着读下一行；合法请求打开或复用中心（`state.db`、`cli/state.db` 或 git 配置与钩子变更时重开）并转发，若内核回答带 `warnings`，原样留在 JSON 里并打印到标准错误，接着先把该行回答写出并刷出（`flush`），再按实际状态执行收尾（拉起排队的后台程序和投递事件的后台程序，不等流结束），最后调 `center.done()` 通知内核清除每请求缓存（`store.done`）。要连着问很多句的插件用它，整批只起一个 aigit。

需要等收尾完成再启动其他程序时，用 `aigit request --stream --after-finish`。每行在收尾和清理完成后再输出同一份回答。只等本轮发起后台工作，不等后台工作结束。普通流仍先回答。

两种流都会在下一条有效请求时重新核对主分支和事件订阅，包括 Git 配置引入的其他文件。补全浅克隆的历史或修改本地父提交关系后，重新判断两个提交的先后关系。

**把别处的提交并进主干：`advance` 与写结论：`verdict`。** `{"op":"advance","commit":…}` 带可选的 `expect.main`、`merge`、`shared`、`message`、`who`，按主干只往前加的规则推进主干并看一遍队列（对不上 `expect.main` 报 `changed`；未带 `shared: true` 时带落地说明行报 `landing_outside`，见 `main-branch.md`；带 `shared: true` 时与 `merge` 互斥，动主干前校验 `main..commit` 对象齐全，只要 `commit` 是当前主干的后代就直接前进且认其中的落地，返回前因同锁跑 `pass`，回答里的 `main` 可能已越过 `commit`）。`{"op":"verdict","by":…,"commit":…,"decision":…}` 写下（`pass`/`fail`/`pending`）或撤掉（`null`）结论，回答 `used` 并看一遍队列。经 `aigit request` 发 `{"op":"main"}` 时，命令行包装层另在回答里补上 `mirror`（`main` 分支对齐状态、`at`、`reason` 等）。

**被拒条目的 `detail.infra`。** 条目与 `rejected` 事件里的 `detail.infra: true` 表示“这个版本没有被判定为不行，是环境没办成”：包括检查程序答了不放行并写明 `infra: true`（它自己坏了、没答成的放行并报警，见 `../plugins/pre-land.md`）、内核内部出错（`reason: "error"`），以及处理时需要的对象或记录缺了（`reason: "missing"`）。内容上的拒绝（检查程序正常判定不放行、冲突 `conflict` 等）不标 `infra`。

**版本的 HEAD 与最近落成：`head` 和 `last_landing`。** `publish` 可以带可选字符串 `head`（工作目录当时的 `HEAD` 提交号），存在版本记录里（没传的旧版本为 `null`）；`op:"changes"` 里的每个版本和队列条目（`queue`、`changes[*].queue`）都带 `head`。`op:"changes"` 始终带 `last_landing`：`{"version","head","main_commit"}`（最近一次落成且未撤回的版本，没有是 `null`；命令行 `status`/`show`/`dirs --status` 的 `--json` 仍映射为 `last_landed: {"version","head","main"}`）。
