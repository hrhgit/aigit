# `aigit-upstream`：这一版怎么做的

**线上说什么。** 一行一个 JSON。往上是请求 `{"call":<号>,"op":…}`，回答 `{"re":<号>,"ok":…}`；服务器主动推的是 `{"push":"events","events":[…],"next":<序号>}` 和 `{"push":"mail","mail":[…]}`。`op` 是 `publish`、`close`、`enqueue`、`entry`、`show`、`latest`、`events`、`main`、`queue`、`changes`、`status` 时，去掉 `call` 原样交给服务器上的 `aigit request`；另有这里自己的四个：

| `op` | 做什么 |
|---|---|
| `hello` | 连上。带 `machine`（本机中心的机器号）和 `since`（读到服务器的第几个事件）。回答 `protocol`（现在是 1，对不上本机不连）、服务器现在的主干 `main` 和最后一个事件的序号 `last_event`（本机读到的位置比它还大，就从头读，`gaps.md` 第 6 条） |
| `main_in` | 本机主干有服务器没有的提交（先推到服务器的 `refs/aigit/upstream/in/<机器号>`）：服务器主干在它的第一父提交线上就直接前进；不然做一个合并提交，第一个父提交是服务器主干（第一父提交线上的落地记录不变），带着读到的旧位置移动主干，再让中心认下、`main` 分支跟上。冲突时不动，回答 `conflict` 和冲突的文件。新来的提交里有带落地说明行（`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`）的，不动，回答 `landing_outside` 和这些提交（`gaps.md` 第 7、8 条） |
| `mail` | 给 `machine` 的、还没回报的信 |
| `mail_done` | 回报一封信：`state` 是 `done`、`failed`、`aborted` 或 `dir_gone`，`result` 是输出 |

推下来的东西只当成“该去看看了”：本机照样按自己记的序号去读事件，所以推的丢了、重了、乱了都不要紧。

**git 对象。** 版本推到服务器的 `refs/aigit/v/<改动>/<提交>`；主干拉到本机的 `refs/aigit/upstream/main`；别的机器的版本先拉到 `refs/aigit/upstream/v/<改动>`，在本机 `publish` 之后删掉。用的是 `aigit-upstream.remote` 那个远端；设了 `aigit-upstream.ssh` 时 git 也用它（`GIT_SSH_COMMAND`）。

**远端地址。** 照 git 认：`ssh://…`、`主机:路径` 经 ssh，叫起服务器上的 `aigit-upstream serve '<路径>'`（命令照 `GIT_SSH_COMMAND` 的写法用 sh 运行）；本机路径（和 `file://`）不经 ssh，直接起 `aigit-upstream serve <路径>`，测试就用这个。HTTP 等别的地址报错。

**一次同步做什么**（`aigit upstream` 和本机服务每次被叫醒都一样）：`hello` → 本机主干送上去（`main_in`） → 读本机的事件，记下有新版本、关掉了的本机改动 → 送这些改动最新的一版（本机 `latest` 一次问出一批改动各自最新的一版，要送的版本一次 `git push` 上去，再一个一个 `publish`，`previous` 是上次送到的那一版，请求号 `up/pub/<提交>/<上一版>`），关了的也 `close` → 送还没送的落地请求（`enqueue`，说明和 `files` 照本机那条请求，请求号 `up/<机器号>/<本机队列的号>/<版本>`） → 拉服务器主干（记下见过的服务器主干 `refs/aigit/upstream/seen`，只往前移）、本机主干只快进过去（`git update-ref` 带着旧位置，再让本机中心 `main` 认下） → 读服务器的事件，记下别的机器有新版本、关掉了的改动 → 拿进来（服务器 `latest` 一次问出一批，要拿的版本一次 `git fetch` 下来，在本机一个一个 `publish`，`dir` 照服务器记的；服务器上的 aigit 还不认 `latest` 时一个一个 `show`，这段兼容代码在 `src/batch.rs`，服务器都换新以后删掉） → 查服务器上排着的请求有没有结果 → 取信、跑、回报。

**记在哪里。** 本机这一边的事都在数据目录的 `upstream/state.db`（SQLite）：读到本机、服务器的第几个事件，要送、要拿的改动，每个本机改动送到了哪一版，每个落地请求的情况，取到过的信，警报。每一步先记“要做什么”，再把读事件的位置往前移，做完再记“做完了”。进程在哪一步被杀，下一次从库里接着做；做过的再做一遍也一样，因为请求都带请求号。服务器上的信箱在服务器数据目录的 `upstream/mail.db`。这些都能从本机中心和服务器现在的状态重新算出来：库丢了，从头读两边的事件、再按服务器的队列和主干认下请求，只是慢一些（`gaps.md` 第 5、6 条）。

**机器号。** 直接向本机中心的 `{"op":"main"}` 查询 `machine` 并缓存在 `upstream/state.db`；即使新机器还没发过任何改动，首次同步时也能拿到准确的机器号（`main_in` 推到 `refs/aigit/upstream/in/<机器号>`，信箱也能立刻收信）。旧版内核未提供 `main.machine` 时退回从 `dir.machine` 学。

**落地。** `aigit-upstream install` 把自己登记在 `aigit.preLand` 的最后（已经登记、但不在最后时挪到最后）和 `aigit.onEvent`。被问时不连网：把请求记下、回答“还要等”（原因“在服务器上排队（aigit-upstream）”），顺手看一眼本机服务在不在。服务器落了，本机拉回主干时本机中心自己认出来，那条请求记成已落地；服务器退回、`noop` 或取消时，本机 `aigit queue retry`，再被问时不放行，原因照抄服务器那条的 `detail.message`（没有时写原因码）。没配 `aigit-upstream.remote` 时一律放行。撤回和退回主干的请求在本机不放行，原因是要在服务器上做。要落地的那一版已经不是送到服务器的最新一版（请求之后又记了新版本）时不放行，请再请求一次。请求号带着版本：本机原位换了新版本（同一个号）时清掉旧的服务器排队号、把服务器上被换掉的旧请求取消，送上去是另一个请求。送请求之前先问服务器这个改动的 `show`：这一版已经落了，或者服务器上这个改动最后一条请求就是这一版、还在排，就认下、不再排。送之前先把请求记成 `sending`；回答丢了的，下次连最后一条已经有了结果（比如被退回）也认下，所以回答丢了、请求号过了服务器保存的 7 天，都不会排两次（`gaps.md` 第 2 条）。服务器的结果记在 `state.db`，落地前程序被问时照它答，不用本机服务在（第 5 条）。本机取消了已经送上去的请求（`aigit queue cancel`），服务器上也取消；服务器已经在落或落了时取消不了，记警报 `cancel_late:<改动>@<版本>`（第 4 条）。配了上游、但 `aigit-upstream` 不是 `aigit.preLand` 的最后一个时，本机中心可能自己落地，记警报 `not_installed`，每次同步开始时看，断网也看（第 7 条）。

**信箱。** 本机取到一封信先记下再跑，所以同一封重复取到只跑一次；跑到一半本机服务被杀，下次不再跑，明确回报成中断：状态 `aborted`，说明“中断：……没有再跑”（宁可少跑，不跑两遍），留在服务器的 `mail` 与顶层 `alarms` 里（`failed`、`dir_gone` 也一样）。所以保证的是最多一次；模型里“稳定后恰好一次”只在跑信的中途没被杀时成立（`gaps.md` 第 1 条）。取到过的号一直记着，不忘。目录是看本机中心 `show` 这个改动的 `dir`：不是信里那个目录、或者 `gone` 是 `true`、或者目录不在了，回报 `dir_gone`。`at` 的改动目录就在服务器这台机器上时直接跑，不进信箱。

**本机服务。** 进程号在 `upstream/daemon.pid`，日志在 `upstream/daemon.log`，锁是 `upstream/daemon.lock`。它连着服务器时，一边等服务器推下来的东西，一边用 `aigit events --wait` 看本机的事件，哪边有事都同步一次（之后先等 `interval` 秒攒一攒）；都没事时半分钟同步一次，顺便看连接还在不在。断了按 1、2、4…秒重连，最长 1 分钟，同步成功一次就从头算。仓库没了、上游配置拿掉了，它自己退出。同一时间只做一个同步（`upstream/pass.lock`），本机服务和前台的 `aigit upstream` 不会一起做。测试时设环境变量 `AIGIT_UPSTREAM_NO_DAEMON=1` 不自动拉起。

**命令。**

| 命令 | 做什么 |
|---|---|
| `aigit upstream` | 前台同步一次就退出；连不上报 `offline` |
| `aigit upstream start`、`stop` | 起、停本机服务 |
| `aigit upstream status` | 本机服务在不在、两边的主干、警报（`alarms`：`offline` 连不上太久，`protocol` 协议版本不匹配，`apart` 两边主干分开了，`main_conflict` 本机主干送不上去（说明里带服务器的错误码，`conflict` 或 `landing_outside`），`rewound` 服务器主干被退回、本机主干还带着退掉的提交，`not_installed` `aigit.preLand` 的最后一个不是它，`cancel_late:<改动>@<版本>` 本机取消时服务器已经在落，`send:<改动>` 改动送不上去、后续成功后清除，`mail:<状态>:<号>` 信箱里 `failed`/`aborted`/`dir_gone` 的信）、还在等的落地请求（`requests`），在服务器上还有信箱里没送到的信（`mail`） |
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

**测试。** `aigit-plus/aigit-upstream/tests/`，都是默认级：`flow.rs`（1、2、3、8）、`offline_main.rs`（5、6）、`mailbox.rs`（7 和 `dir_gone`、`dir_unknown`）、`daemon.rs`（11 的“一两秒内到”，重连和警报，被告诉事件时自己起来）、`ssh.rs`（`主机:路径` 的远端经 `aigit-upstream.ssh`，连服务器和 git 推拉都经过它）。`sim/` 是模拟：服务器那一端（`Server::handle`）和几台机器的本机这一边（`Machine::pass`）在一个进程里，之间是假网络 `sim/net.rs`，按种子丢请求、丢回答、重复、延迟后打乱次序送到、git 推拉失败、断网、同步做到第几步时杀掉。`sim/invariants.rs` 查 Lean 模型（`formal/`）的四条：已落地只由服务器产生（本机主干都在服务器主干的历史里）、本机主干只快进、信每条最多跑一次且稳定后恰好一次、落地请求不丢不重（服务器为一个本机请求最多排一次，稳定后本机请求都有结果、和服务器对得上）。确定的 4、9、10 也在这里；`sim/gaps.rs` 是 `gaps.md` 定下的第 2、4、6、7、8、9 条，每条一个确定的测试。随机场景默认级跑一个种子 30 步两台机器，全量级（`AIGIT_TEST_LONG=1`）12 个种子 60 步三台机器；出错时打印种子，`UPSTREAM_SIM_SEED=<种子>` 重放，`UPSTREAM_SIM_TRACE=1` 打印每一步。

量到的数（9，调试版、本机路径的远端）：一次闲着的同步问 3 句，约 0.15–0.25 秒，不随改动数变。有活时跟着改了的改动数走：三台机器各 4 个新改动，两遍同步 54 句、上行约 6.6 KB、下行 70–110 KB、5–7 秒；各 20 个，198 句、上行约 29 KB、下行 0.7–1.5 MB、33–50 秒。当时下行的大头是服务器 `show` 的回答（带着这个改动的全部版本），时间的大头是每个改动在两边各起几次 aigit。

改用 `latest` 之后（一批改动只问一次最新的一版，要送、要拿的版本各一次 `git push`、`git fetch`），2026-12-08 在同一台机器、同样负载下前后各跑两次，各 20 个改动：两遍同步的请求从 198 句降到 82 句，上行约 29 KB 降到 27 KB，下行 0.70 / 1.53 MB（第 0、1 轮）降到 0.57 / 1.31 MB，时间从 35–55 秒降到 23–40 秒（机器上同时有别的编译，时间抖得厉害，请求数和字节数是准的）。闲着的同步不变：3 句、约 0.2 秒。各 4 个改动时，下行里 `events` 约占 52%（服务器的全部事件，带着三段名字），`latest` 约 30%，`publish` 的回答约 17%。剩下的时间主要是每个改动在两边各 `publish` 一次，服务器那边每句转发的请求都起一个 aigit；要再快，得有一次记一批版本的操作，或者服务器那边不再每句起一个 aigit（还没做）。

补上 `gaps.md` 的几条之后（2026-12-08，`hello` 在服务器上多起一次 `aigit plugin ls` 拿 `last_event`，送请求前问 `show` 不再列整个队列），各跑两次：闲着的同步仍是 3 句、0.09–0.17 秒；各 4 个改动，两遍同步 34 句、上行约 6.3 KB、下行 59 / 96 KB（第 0、1 轮）、4.7–6.0 秒。

服务器仓的 `aigit upstream status`（`aigit-web` 有页面连着时每 10 秒轮询一次）：2026-12-08 优化前每次全表扫 `mail.db`（把已完成的信也读出来反序列化）、每次多起 1 次 `aigit request main` 和 3 次多余的 `git config`，调试版 10 次中位耗时在 0 / 1,000 / 5,000 / 20,000 封已完成信（加 3 封未完成信）下为 16.6 / 29.9 / 96.5 / 284.7 毫秒。改为 `mail.db` 部分索引（`mail_undone`、`mail_pending`）只查未完成信、首次查完 `machine` 写入 `state.db` 缓存、只读 `aigit-upstream.remote` 之后，同样条件降到 6.8 / 7.4 / 7.2 / 8.6 毫秒，不再随历史信件数增长（测试在 `tests/mailbox.rs::server_status_caches_machine_id_and_ignores_done_mail_volume`）。

