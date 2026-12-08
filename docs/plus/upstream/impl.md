# `aigit-upstream`：这一版怎么做的

**线上说什么。** 一行一个 JSON。往上是请求 `{"call":<号>,"op":…}`，回答 `{"re":<号>,"ok":…}`；服务器主动推的是轻量提示 `{"push":"events","next":<序号>}` 和 `{"push":"mail","count":<封数>}`（不双传完整载荷，服务端按连接游标与机器号过滤掉该机器自己的版本/关闭事件及冲突事件，避免自回声）。`op` 是 `publish`、`close`、`enqueue`、`revert`、`cancel`、`entry`、`show`、`latest`、`events`、`main`、`queue`、`changes`、`status` 时，去掉 `call` 原样交给服务器上的 `aigit request`；另有这里自己的四个：

| `op` | 做什么 |
|---|---|
| `hello` | 连上。带 `machine`（本机中心的机器号）和 `since`（读到服务器的第几个事件；新机首次同步传 `null`，服务端从当前尾号起监听）。回答 `protocol`（现在是 1，对不上本机不连）、服务器现在的主干 `main`、合并规则指纹 `merge_rules` 和最后一个事件的序号 `last_event`（本机读到的位置比它还大，就从头读，`gaps.md` 第 6 条） |
| `main_in` | 本机主干有服务器没有的提交（先推到服务器的 `refs/aigit/upstream/in/<机器号>`）：先核对并记住服务器被 git 退回掉的旧主干 tip（存在 `upstream/server.db`），若新来的提交带着被退掉的提交一律不动、回答 `rewound`。服务器主干在它的第一父提交线上就直接前进；不然做一个合并提交，第一个父提交是服务器主干（第一父提交线上的落地记录不变），带着读到的旧位置移动主干，再让中心认下、`main` 分支跟上。冲突时不动，回答 `conflict` 和冲突的文件。新来的提交按原始提交说明（`%B`）最后一段检查，有带落地说明行（`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`）的一律不动，回答 `landing_outside` 和这些提交（`gaps.md` 第 7、8、9 条） |
| `mail` | 给 `machine` 的、还没回报的信 |
| `mail_done` | 回报一封信：`state` 是 `done`、`failed`、`aborted` 或 `dir_gone`，`result` 是输出 |

推下来的提示只当成“该去看看了”：本机照样按自己记的序号去读事件，所以推的丢了、重了、乱了都不要紧。服务端在 `Server::open` 时通过 `{"op":"main"}` 校验仓库是否已 `aigit init`，不探测内核私有文件名。

**git 对象。** 版本推到服务器的 `refs/aigit/v/<改动>/<提交>`；主干拉到本机的 `refs/aigit/upstream/main`；别的机器的版本先拉到 `refs/aigit/upstream/v/<改动>`，在本机 `publish` 之后删掉。用的是 `aigit-upstream.remote` 那个远端；设了 `aigit-upstream.ssh` 时 git 也用它（`GIT_SSH_COMMAND`）。

**远端地址。** 照 git 认：`ssh://…`、`主机:路径` 经 ssh，叫起服务器上的 `aigit-upstream serve '<路径>'`（命令照 `GIT_SSH_COMMAND` 的写法用 sh 运行）；本机路径（和 `file://`）不经 ssh，直接起 `aigit-upstream serve <路径>`，测试就用这个。HTTP 等别的地址报错。

**一次同步做什么**（`aigit upstream` 和本机服务每次被叫醒都一样）：先查 `aigit.preLand` 顺序（断网也查）→ `hello`（核对协议、比对两边 `merge_rules` 指纹；新机首次同步用 `{"op":"changes","all":false}` 只记仍开着的改动并把事件位置置到 `last_event`，跳过历史上已关闭的改动） → 空库/启动时核对本机活跃队列，补回 `waiting` 项（记成 `sending`） → 本机主干送上去（`main_in`） → 读本机的事件（经 `exclude` 排除 `conflict_found` 等无关高频事件），记下有新版本、关掉了、被撤回重开的本机改动 → 送这些改动（先按序补送尚未上传的待落地中间版本、再送最新一版；一批改动经本机 `latest` 问一次、一次 `git push` 上去再逐个 `publish`；服务器已关而本机仍有未送新版本时记 `server_closed:<改动>` 警报而不覆盖 `sent`；关了的带重开事件号 `up/close/<改动>/<重开号>/<原因>` 调 `close`，防止撤回重开后再次关闭撞上旧请求号缓存） → 送还没送的落地/撤回/退回请求（`enqueue` / 带 `who` 的 `revert`） → 拉服务器主干（更新 `refs/aigit/upstream/seen`：服务器前进、或退回后本机未带着退掉的提交时直接移过去）、本机主干只快进过去 → 查服务器上排着的请求有没有结果 → 自动清掉主干上已 `revert` 的 `cancel_late:<改动>@<版本>` → 读服务器的事件（经 `exclude` 排除 `opened`、`conflict_*`、队列事件等，保留 `version`、`closed`、`reverted`） → 拿进来（服务器 `latest` 一次问出一批，跳过从未导入且已关闭的历史改动，一次 `git fetch` 下来再逐个 `publish`，关了的幂等 `close`；服务器上直接关掉的本机改动在无未送新版本且无在途请求时跟着关，有未送新版本时记 `server_closed:<改动>`；服务器还不认 `latest` 时的兼容代码在 `src/batch.rs`，服务器都换新以后删掉） → 取信、跑、回报。

**记在哪里。** 本机这一边的事都在数据目录的 `upstream/state.db`（SQLite，写事务统一用 `BEGIN IMMEDIATE` 避免并发升级锁绕过 `busy_timeout`）：读到本机、服务器的第几个事件，要送、要拿的改动，每个本机改动送到了哪一版和重开号，每个落地/撤回请求的情况，取到过的信（已回报超过 30 天的自动清理），警报。每一步先记“要做什么”，再把读事件的位置往前移，做完再记“做完了”。进程在哪一步被杀，下一次从库里接着做；做过的再做一遍也一样，因为请求都带请求号。服务器上的信箱在服务器数据目录的 `upstream/mail.db`（正常 `done` 超过 30 天在回报时自动清理，未完成和异常信永久保留；`dismiss` 把异常信记 `dismissed` 时间戳，保留审计记录而 `status` 跳过，由部分索引 `mail_undone_active` 过滤）；服务器侧另在 `upstream/server.db` 记被 git 退回的旧主干 tip（`rewound_tips`）与转发入队记录号对应的 `request_id`（`queue_requests`）。这些都能从本机中心和服务器现在的状态重新算出来：库丢了，重连后先从本机活跃队列补回 `waiting` 项，再按服务器当前状态认下请求和开放改动（`gaps.md` 第 5、6 条）。

**机器号。** 直接向本机中心的 `{"op":"main"}` 查询 `machine` 并缓存在 `upstream/state.db`；即使新机器还没发过任何改动，首次同步时也能拿到准确的机器号（`main_in` 推到 `refs/aigit/upstream/in/<机器号>`，信箱也能立刻收信）。旧版内核未提供 `main.machine` 时退回从 `dir.machine` 学。

**落地与撤回。** `aigit-upstream install` 把自己登记在 `aigit.preLand` 的最后（已经登记、但不在最后时挪到最后）和 `aigit.onEvent`。被问时不连网：把请求记下、回答“还要等”（原因“在服务器上排队（aigit-upstream）”），顺手看一眼本机服务在不在。单次撤回（`reverts`）和退回主干（`revert --to`）走同一条路，带着本机 `pre-land` 收到的发起人 `who` 转发给服务器（`revert --to` 先核对服务器主干仍在发起时看到的 `upto`，避免误退还没看到的新落地）。服务器落了，本机拉回主干时中心自己认出来，请求记成已落地（`revert --to` 再调一次 `queue retry` 让本机自然收尾）；服务器退回时本机 `aigit queue retry` 照抄服务器原因；服务器 `noop` 时先跟上主干再 `queue retry` 让本机自然结成 `noop`；服务器 `canceled` 时调本机 `queue cancel` 结成 `canceled`，不扭曲成 `rejected`。没配 `aigit-upstream.remote` 时一律放行。请求落 `v1` 后又发了 `v2` 时，同步按序先补送 `v1` 再送 `v2`，`v1` 照常精确落地、`v2` 仍是最新版；只有服务器已收到更新版本且跳过该旧版时才明确拒绝。请求号带着目标（版本或撤回提交）：本机原位换了新版本时清掉旧的服务器排队号、把服务器上被换掉的旧请求取消，送上去是另一个请求。送请求前先问服务器 `show`：已落、仍在排、或最后一条请求的 `request_id` 就是本条请求号时（哪怕 `state.db` 丢掉 `sending` 回到 `new`）都认下不再排；送前先记成 `sending`，回答丢了的下次连已结束的结果也认下（`gaps.md` 第 2 条）。结果记在 `state.db`，落地前程序被问时照它答（第 5 条）。本机取消的请求转给服务器取消；取消晚了记警报 `cancel_late:…`，主干上 `revert` 掉该落地后在同步时自动清除，也可手动 `dismiss`（第 4 条）。配了上游但不在 `aigit.preLand` 最后时记警报 `not_installed`，每次同步开始断网也查（第 7 条）。

**信箱。** 本机取到一封信先记下再跑，所以同一封重复取到只跑一次；跑到一半本机服务被杀，下次不再跑，明确回报成中断：状态 `aborted`，说明“中断：……没有再跑”（宁可少跑，不跑两遍），留在服务器的 `mail` 与顶层 `alarms` 里（`failed`、`dir_gone` 也一样），可用 `aigit upstream dismiss` 标为已清（保留审计记录、`status` 跳过）。所以保证的是最多一次；模型里“稳定后恰好一次”只在跑信的中途没被杀时成立（`gaps.md` 第 1 条）。已回报的号保留 30 天防重，过期自动清理。目录是看本机中心 `show` 这个改动的 `dir`：不是信里那个目录、或者 `gone` 是 `true`、或者目录不在了，回报 `dir_gone`。`at` 的改动目录就在服务器这台机器上时直接跑，不进信箱。

**本机服务。** 进程号直接写在已锁的 `upstream/daemon.lock`（不再单独写 `daemon.pid`，停服或锁空时清空，只读 `status` 不建锁文件；Windows 强制锁无法跨进程读时回退读 `state.db`），日志在 `upstream/daemon.log`。它连着服务器时，一边等服务器推下来的轻量提示（收到立刻处理），一边用 `aigit events --wait` 看本机事件（过滤掉 `down::import`、`down::follow_main` 和本插件的 `queue retry`，只在真有本机变动时攒 `interval` 秒再送）；都没事时半分钟同步一次。连着时每秒热检完整配置快照（`aigit-upstream.*` 和 `remote.<name>.url`）：改远端/地址/ssh 立刻重连，改 `interval`/`alarmAfter` 原位生效；临时配置出错记 `config` 警报并退避重试，不退出服务。断了按 1、2、4…秒重连，最长 1 分钟，同步成功一次就从头算。仓库没了、上游配置拿掉了，它自己退出。同一时间只做一个同步（`upstream/pass.lock`）。测试时设环境变量 `AIGIT_UPSTREAM_NO_DAEMON=1` 不自动拉起。

**命令。**

| 命令 | 做什么 |
|---|---|
| `aigit upstream` | 前台同步一次就退出；连不上报 `offline` |
| `aigit upstream start`、`stop` | 起、停本机服务 |
| `aigit upstream status` | 本机服务在不在、两边的主干、两边的合并规则指纹（`merge_rules`、`upstream_merge_rules`）、警报（`alarms`：`offline`、`protocol`、`config` 配置读取失败、`merge_rules_mismatch` 两边合并规则指纹不同、`apart`、`main_conflict`（带 `conflict` 或 `landing_outside`）、`rewound`、`not_installed`、`cancel_late:…`、`send:<改动>`、`server_closed:<改动>`、`mail:<状态>:<号>`）、还在等的落地/撤回请求（`requests`），在服务器上还有信箱里未清除且没跑完的信（`mail`） |
| `aigit upstream dismiss <kind>\|--all` | 清除一次性警报：`cancel_late:*`（删本机记录）和服务器异常信 `mail:<failed\|aborted\|dir_gone>:<号>`（记 `dismissed` 保留审计、`status` 跳过）；状态型警报与状态为 `new` 的信显式拒绝并说明原因 |
| `aigit upstream at <改动> -- <参数…>` | 在服务器上给改动所在的目录放一条 aigit 命令 |
| `aigit upstream install`、`uninstall` | 登记、撤掉（撤掉时停掉本机服务） |
| `aigit-upstream serve <仓库>` | 服务器那一端，由 ssh 叫起 |

**配置。**

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-upstream.remote` | 不写 | git 远端的名字。不写就不同步，落地前一律放行 |
| `aigit-upstream.interval` | 1 | 本机有事后攒几秒一起送 |
| `aigit-upstream.ssh` | `ssh` | 连服务器的命令，照 `GIT_SSH_COMMAND` |
| `aigit-upstream.alarmAfter` | 300 | 连不上超过这么多秒记一条警报 |

**测试。** `aigit-plus/aigit-upstream/tests/`，都是默认级：`flow.rs`（1、2、3、8）、`offline_main.rs`（5、6）、`mailbox.rs`（7 和 `dir_gone`、`dir_unknown`）、`daemon.rs`（11 的“一两秒内到”，重连和警报，被告诉事件时自己起来）、`ssh.rs`（`主机:路径` 的远端经 `aigit-upstream.ssh`，连服务器和 git 推拉都经过它）、`close_and_dismiss.rs`（服务器关本机改动、统一 `dismiss` 与 `revert` 自动清 `cancel_late`）。`sim/` 是模拟：服务器那一端（`Server::handle`）和几台机器的本机这一边（`Machine::pass`）在一个进程里，之间是假网络 `sim/net.rs`，按种子丢请求、丢回答、重复、延迟后打乱次序送到、git 推拉失败、断网、同步做到第几步时杀掉。`sim/invariants.rs` 查 Lean 模型（`formal/`）的四条：已落地只由服务器产生（本机主干都在服务器主干的历史里）、本机主干只快进、信每条最多跑一次且稳定后恰好一次、落地请求不丢不重（服务器为一个本机请求最多排一次，稳定后本机请求都有结果、和服务器对得上）。确定的 4、9、10 也在这里；`sim/gaps.rs` 是 `gaps.md` 定下的第 2、4、6、7、8、9 条及 Lean 模型第 14、15 条（连续两次退回、未见提交被退回、丢 `sending` 不重排）的确定测试。随机场景默认级跑一个种子 30 步两台机器，全量级（`AIGIT_TEST_LONG=1`）12 个种子 60 步三台机器；出错时打印种子，`UPSTREAM_SIM_SEED=<种子>` 重放，`UPSTREAM_SIM_TRACE=1` 打印每一步。

量到的数（9，调试版、本机路径的远端）：一次闲着的同步问 3 句，约 0.15–0.25 秒，不随改动数变。有活时跟着改了的改动数走：三台机器各 4 个新改动，两遍同步 54 句、上行约 6.6 KB、下行 70–110 KB、5–7 秒；各 20 个，198 句、上行约 29 KB、下行 0.7–1.5 MB、33–50 秒。当时下行的大头是服务器 `show` 的回答（带着这个改动的全部版本），时间的大头是每个改动在两边各起几次 aigit。

改用 `latest` 之后（一批改动只问一次最新的一版，要送、要拿的版本各一次 `git push`、`git fetch`），2026-12-08 在同一台机器、同样负载下前后各跑两次，各 20 个改动：两遍同步的请求从 198 句降到 82 句，上行约 29 KB 降到 27 KB，下行 0.70 / 1.53 MB（第 0、1 轮）降到 0.57 / 1.31 MB，时间从 35–55 秒降到 23–40 秒（机器上同时有别的编译，时间抖得厉害，请求数和字节数是准的）。闲着的同步不变：3 句、约 0.2 秒。各 4 个改动时，下行里 `events` 约占 52%（服务器的全部事件，带着三段名字），`latest` 约 30%，`publish` 的回答约 17%。剩下的时间主要是每个改动在两边各 `publish` 一次，服务器那边每句转发的请求都起一个 aigit；要再快，得有一次记一批版本的操作，或者服务器那边不再每句起一个 aigit（还没做）。

补上 `gaps.md` 的几条之后（2026-12-08，`hello` 在服务器上多起一次 `aigit plugin ls` 拿 `last_event`，送请求前问 `show` 不再列整个队列），各跑两次：闲着的同步仍是 3 句、0.09–0.17 秒；各 4 个改动，两遍同步 34 句、上行约 6.3 KB、下行 59 / 96 KB（第 0、1 轮）、4.7–6.0 秒。

服务器仓的 `aigit upstream status`（`aigit-web` 有页面连着时每 10 秒轮询一次）：2026-12-08 优化前每次全表扫 `mail.db`（把已完成的信也读出来反序列化）、每次多起 1 次 `aigit request main` 和 3 次多余的 `git config`，调试版 10 次中位耗时在 0 / 1,000 / 5,000 / 20,000 封已完成信（加 3 封未完成信）下为 16.6 / 29.9 / 96.5 / 284.7 毫秒。改为 `mail.db` 部分索引（`mail_undone`、`mail_pending`）只查未完成信、首次查完 `machine` 写入 `state.db` 缓存、只读 `aigit-upstream.remote` 之后，同样条件降到 6.8 / 7.4 / 7.2 / 8.6 毫秒，不再随历史信件数增长（测试在 `tests/mailbox.rs::server_status_caches_machine_id_and_ignores_done_mail_volume`）。

新机首次同步与长连接去自回声（2026-12-08，调试版、经包装脚本计真实线上传输）：
- 新机首次同步面对服务器上 5 / 20 / 50 个历史已关闭改动 + 2 个开放改动：改前从事件 0 拉全量并逐个导入再关闭，耗时 1,278 / 2,501 / 4,496 毫秒，下行 18,897 / 60,979 / 145,242 字节，导入 7 / 22 / 52 个改动；改用 `hello(since: null)` + `changes(all=false)` + 跳过未导入已关闭改动后，降到 684 / 407 / 337 毫秒，下行稳定在 2,854 / 2,856 / 2,858 字节，只导入 2 个开放改动（不再随历史已关闭改动数线性增长，测试在 `tests/state_machine.rs::new_machine_first_sync_skips_historical_closed_changes`）。
- 长连接守护进程（`interval = 0.2s`）：改前对端发 1 个改动触发 2 次同步（导入引发本机自回声）、推 693 字节，本机发 1 个改动触发 2 次同步（服务端回推本机事件）、再推 696 字节，信箱送达耗时 ~1.30 秒；改为轻量提示并过滤两端自回声、推送立即处理后，对端 1 个改动只触发 1 次同步、推 27 字节，本机 1 个改动只触发 1 次同步、服务端 0 次回推，信箱送达耗时降到 ~25 毫秒（测试在 `tests/daemon.rs::long_connection_eliminates_self_echo_and_sends_lightweight_pushes`）。

同步 `events` 接入 `exclude` 排除高频无关事件（2026-12-08，`down::scan` 排除 `opened`/`conflict_*`/队列事件等 13 种，`up::scan` 排除 12 种、保留 `waiting`），同机 `sync_cost_follows_what_changed` 改前改后对比：
- 3 台机器、每台 4 个改动：第 0 轮下行 55,054 → 48,636 字节（-11.7%），第 1 轮下行 95,917 → 54,553 字节（-43.1%）；请求数不变（36 / 34 句），上行因带 `exclude` 列表增约 1 KB（6.3 → 7.4 KB）。
- 3 台机器、每台 20 个改动（`AIGIT_TEST_LONG=1`）：第 0 轮下行 518,172 → 274,073 字节（-47.1%），第 1 轮下行 1,314,805 → 376,066 字节（-71.4%，高并发冲突下 `conflict_found` 不再回传）；请求数不变（84 / 82 句），闲着同步仍是 3 句。

