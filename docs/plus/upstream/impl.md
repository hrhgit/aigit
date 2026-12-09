# `aigit-upstream`：这一版怎么做的

**线上说什么。** 一行一个 JSON。往上是请求 `{"call":<号>,"op":…}`，回答 `{"re":<号>,"ok":…}`；服务器主动推的是轻量提示 `{"push":"events","next":<序号>}` 和 `{"push":"mail","count":<封数>}`（不双传完整载荷，服务端按连接游标与机器号过滤掉该机器自己的版本/关闭事件及冲突事件，避免自回声）。`op` 是 `publish`、`close`、`enqueue`、`revert`、`cancel`、`entry`、`show`、`latest`、`events`、`main`、`queue`、`changes`、`status` 时，去掉 `call`/`session`/`session_machine` 原样经 `serve` 持有的单条 `aigit request --stream` 长连接转给服务器上的中心（经 `aigit-plugin-kit::center::Stream::raw_ask` 原样透传 JSON 回答与 `data`/原始错误码；流断开时自动重开，发送前断开或只读/带精确 `request_id` 的幂等写重试一次，非幂等写发送后断开直接返回错误不盲重试，排队请求号由内核 `queue.request_id` 持久保存并返回）；写操作（`main_in`、`mail_take`、`mail_done`、`publish`、`close`、`enqueue`、`revert`、`cancel`）携带 `hello` 返回的单调会话代数 `session`（`serve` 也按本连接代数盖章），旧连接晚到的写一律拒收（`stale_session`）。另有这里自己的五个操作：

| `op` | 做什么 |
|---|---|
| `hello` | 连上。带 `machine`（本机中心的机器号）、`since`（读到服务器的第几个事件；新机首次同步传 `null`）、`site`（`<主机名>:<仓库路径>`，用于发现拷贝 `.git/aigit/state.db` 的两机同号），以及可选的 `local_main` 与 `client_alarms`（同步客户端 `apart`/`rewound`/`main_conflict` 到服务器警报）。若与服务器同号或同一 `machine` 已被另一 `site` 占用，拒绝、报 `duplicate_machine` 并在服务器 `server.db` 记 `duplicate_machine:<machine>` 警报。回答 `protocol`（现在是 1）、服务器当前主干 `main`、合并规则指纹 `merge_rules`、`last_event`、服务器机器号 `server_machine`、信箱标识 `mail_box` 和该机器递增后的单调会话代数 `session` |
| `main_in` | 本机主干有服务器没有的提交（先推到服务器的 `refs/aigit/upstream/in/<机器号>`）：先核对并记住服务器被 git 退回掉的旧主干 tip（存在 `upstream/server.db`），若新来的提交带着被退掉的提交（用 `git merge-base --all` 核对全部极大公共祖先）一律不动、回答 `rewound`。然后交给服务器中心的 `advance`（`merge: true`，`base` 是本机见过的服务器主干，作者记成送来的那台机器）：服务器主干在它的第一父提交线上就直接前进，不然做第一父提交是服务器主干的合并提交；冲突时不动，回答 `conflict` 和冲突的文件；带落地说明行的回答 `landing_outside` 和这些提交；`base` 之后服务器主干被退回过回答 `rewound`；主干一直在动回答 `busy`（`gaps.md` 第 7、8、9 条）。本机 `follow_main` 也走本机中心的 `advance`（`landings: true`，`base` 是本机主干） |
| `mail` | 给 `machine` 的、还没回报的信（`new` 与 `taken`），附带 `mail_box` 标识 |
| `mail_take` | 执行信前先向服务器原子把 `new` 标为 `taken` 并记随机 `claim` 口令（校验 `mail_box`）：同口令重试放行、不同口令返回 `taken: false`（扛住客户端 `state.db` 丢失不重跑） |
| `mail_done` | 回报一封信（校验 `mail_box`）：`state` 是 `done`、`failed`、`aborted` 或 `dir_gone`，`result` 是输出 |

推下来的提示只当成“该去看看了”：本机照样按自己记的序号去读事件，所以推的丢了、重了、乱了都不要紧。服务端在 `Server::open` 时通过 `{"op":"main"}` 校验仓库是否已 `aigit init`，不探测内核私有文件名。

**git 对象。** 版本推到服务器的 `refs/aigit/v/<改动>/<提交>`；主干拉到本机的 `refs/aigit/upstream/main`；别的机器的版本先拉到 `refs/aigit/upstream/v/<改动>`，在本机 `publish` 之后删掉。用的是 `aigit-upstream.remote` 那个远端；设了 `aigit-upstream.ssh` 时 git 也用它（`GIT_SSH_COMMAND`）。

**远端地址。** 照 git 认：`ssh://…`、`主机:路径` 经 ssh，叫起服务器上的 `aigit-upstream serve '<路径>'`（命令照 `GIT_SSH_COMMAND` 的写法用 sh 运行）；本机路径（和 `file://`）不经 ssh，直接起 `aigit-upstream serve <路径>`，测试就用这个。HTTP 等别的地址报错。

**一次同步做什么**（`aigit upstream` 和本机服务每次被叫醒都一样）：先查 `aigit.landHere false` 与 `aigit.preLand` 登记（断网也查，旧客户端自动补设 `landHere false`）→ 发 `hello` 前先核对本机中心最新 `machine_id`（与缓存不等时更新、作废旧缓存、记 `machine_changed` 并通知常驻服务重连长连接）→ `hello`（核对协议与同号冲突、同步主干分叉警报、推进会话代数 `session`、核对 `server_machine` 与 `mail_box`：服务器标识变化时作废按旧服务器记的全部缓存并记 `server_changed`，仅信箱标识变化时清旧信箱缓存并记 `mailbox_reset`；比对 `merge_rules` 指纹；新机首次同步或换服后用 `bootstrap_open` 拿仍开着的改动并补关本机中心里服务器已不开放的远端改动，把 `SERVER_SEQ` 置到 `last_event`）→ 空库/启动时核对本机活跃队列，补回 `waiting` 项（记成 `sending`）→ 本机主干送上去（`fetch_main` 覆盖 `UPSTREAM_MAIN` 前用 `{SEEN_MAIN, 旧 UPSTREAM_MAIN}` 共同核对 `git merge-base --all`；`main_in` 成功后立刻落盘 `UPSTREAM_MAIN` 与 `SEEN_MAIN`）→ 读本机事件（经 `exclude` 排除无关高频事件）→ 送本机改动与排队请求（同时推进未完的 `cancel_pending`；同一改动多条待发只发最新一版；发现已落地/已撤回立刻清 `server_main` 让本轮跟上）→ 拉服务器主干、本机主干只快进过去 → 查服务器上排着的请求有没有结果（`settling` 跟上主干后核对本机条，落地后被撤回/退回的不卡死）→ 自动清掉主干上已 `revert` 的 `cancel_late:<改动>@<版本>` → 读服务器事件 → 拿进远端改动（本机处于 `apart`/`rewound`、本机说已关闭而服务器仍开着时不记已导入，留待下次补导）→ 取信、核对目录（仅 `not_found` 或目录不在报 `dir_gone`，瞬时错误重试）、`mail_take`、跑（透传 `stdin`）、回报。

**记在哪里。** 本机这一边的事都在数据目录的 `upstream/state.db`，服务器上的信箱在 `upstream/mail.db`（含可选 `stdin` 列，旧库在线迁移集中在 `src/mail.rs::migrate`，2026-12-09 之前的旧库不再兼容后可删加列分支），服务器辅助状态在 `upstream/server.db`（`rewound_tips`、`machines` 位置指纹与最近同步时间表、`sessions` 单调会话代数表、`server_alarms` 服务器多机警报表；排队请求号已由内核 `queue.request_id` 持久保存，不在 `server.db` 重复记录）。三者共用 `open_db`，显式设 `PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;`（照 AGENTS.md“交到外面的东西交出去之前先落盘”保证取信、`mail_take`、`cancel_pending` 与 `sending` 断电不丢，`Cfg.dbLoss` 只对应手工删库），写事务统一用 `BEGIN IMMEDIATE`。`state.db` 的 `superseded` 记着 `local_entry` 和创建时间 `created`，未命中且可能仍在途的在 600 秒宽限期内不贸然清除；`mail` 表以 `(box_id, id)` 为复合主键（旧库在线迁移集中在 `src/local/migrate.rs` 与 `src/mail.rs::migrate`），已回报超过 30 天自动清理；`mail.db` 持久保存随机 `box_id`（重建即换），正常 `done` 超过 30 天清理、未完成与异常信永久保留，`dismiss` 记 `dismissed` 保留审计记录。**不要跨机拷贝 `.git/aigit/`**，各自 `git clone` 后 `aigit init` 建独立中心。

**机器号。** 每次 `pass` 发 `hello` 前、`daemon::watch_local` 每轮都直接向本机中心 `{"op":"main"}` 核对当前 `machine`（变化时立刻更新缓存、作废旧缓存并重连长连接）；只读 `status` 优先读缓存，无缓存时再查中心。换了机器号后，此前发往旧机器号的信不会自动送达，滞留超过 `alarmAfter` 会在服务器报 `mail:stale:<号>`。

**落地与撤回。** `aigit upstream install` 先设 `aigit.landHere false`，再登记 `aigit.preLand`、`aigit.onEvent`、`aigit.status`；`uninstall` 反序先撤登记停服务、最后拿掉 `aigit.landHere`。`pre-land` 的 `stage: "land"` 不连网，把请求记下并回答“还要等”带 `ask_cancel: true`（原因“在服务器上排队（aigit-upstream）”），顺手看一眼本机服务在不在；`stage: "cancel"` 对未送出的 `new` 原子改 `canceled` 放行，对已送出的先落盘 `cancel_pending` 再连服务器按精确 `request_id` 确认（服务器取消成放行，已在落/已落拒绝并提示服务器上 `aigit revert`，断网或超时答 `cancel_pending` 交由下次同步 `process_cancel_pending` 收尾，见 `gaps.md` 第 4 条）。单次撤回（`reverts`）和退回主干（`revert --to`）走同一条路，带着本机 `pre-land` 收到的发起人 `who` 转发给服务器；`revert --to` 不论送过没有都带上本机记的 `upto`，服务器主干不是它就报 `main_moved` 拒收。本机同一改动有多条待发落地请求时只发最新一版；发往服务器前先把 `new` 切到 `sending`（`move_request` 没改到行立刻停下不发）并核对本机排队记录仍是 `waiting` 且目标一致。认服务器上的请求和取消旧请求一律只认内核排队记录的精确 `request_id == up/<机器>/<号>/<目标>`（`gaps.md` 第 2 条）；服务器落地、撤回、`noop`、`canceled`、`rejected` 均按 `state.db` 驱动收尾（`gaps.md` 第 5 条）。没配 `aigit-upstream.remote` 时一律放行。配了上游但未设 `aigit.landHere false` 或不在 `aigit.preLand` 时记 `not_installed`（第 7 条）。

**信箱与给 `kitwide` 用的命令契约。** `aigit upstream at <改动> [--stdin] [--json] -- <参数…>`：带 `--stdin` 时读取最多 4 MiB UTF-8 标准输入原样透传（本机直接喂给子进程，远端存入 `mail.stdin` 由目标机执行时喂给 `aigit`）；目标就在本机且子命令失败时退出码非 0（透传子进程非 0 码或 1），`--json` 按插件出错规范返回 `{"ok":false,"error":<子错误码|"command_failed">,"message":…,"data":{"ran":true,"machine":…,"dir":…,"code":…,"output":…},"ran":true,"machine":…,"dir":…,"code":…,"output":…}`。放信后可用 `aigit upstream mail show <号> --json` 查单封精确回执（返回 `ok`、`id`、`machine`、`change`、`dir`、`args`、`stdin`、`state`、`result`、`created`、`updated`、`dismissed`（Unix 秒或 `null`）、`mail_box`，找不到报 `not_found`），用 `aigit upstream mail ls [--all] [--state <状态>] [--machine <前缀>] [--change <前缀>] [--limit <数>] --json` 列信箱（默认只列未完成且未 `dismiss` 的）。不另加 `mail retry`/`mail ack`（已有 `dismiss` 标已清，重发应由调用方发新信）。执行端核对目录、`mail_take`、`(box_id, id)` 最多一次与 `aborted`/`mail:stale` 规则见 `gaps.md` 第 1 条。

**服务器状态接入 `aigit status`。** 服务器运行 `aigit upstream install --server` 只登记到 `aigit.status`（已配 `aigit-upstream.remote` 时拒绝），不设 `aigit.landHere false`、不影响服务器正常落地。`aigit upstream status --json` 在服务器端只读打开已存在的 `mail.db` 与 `server.db`（不建库、不连网），顶层补充 `installed` 与 `machines` 数组，并把服务器异常/滞留信（`mail:<failed|aborted|dir_gone>:<号>`、`mail:stale:<号>`）、掉线机器（`machine_offline:<machine>`，超过 `alarmAfter` 未同步自动触发、重连自动清除）、同号冲突（`duplicate_machine:<machine>`，可 `dismiss`）和客户端主干分叉（`apart:<machine>`，对齐同步后自动清除）全部放进 `alarms`，随 `aigit status` 一并展示。

**本机服务。** 进程号直接写在已锁的 `upstream/daemon.lock`（不再单独写 `daemon.pid`，停服或锁空时清空，只读 `status` 不建锁文件；Windows 强制锁无法跨进程读时回退读 `state.db`），日志在 `upstream/daemon.log`。它连着服务器时，一边等服务器推下来的轻量提示（收到立刻处理），一边用 `aigit events --wait` 看本机事件（过滤掉 `down::import`、`down::follow_main` 和本插件的 `queue retry`，只在真有本机变动时攒 `interval` 秒再送）；都没事时半分钟同步一次。连着时每秒热检完整配置快照（`aigit-upstream.*` 和 `remote.<name>.url`）：改远端/地址/ssh 立刻重连，改 `interval`/`alarmAfter` 原位生效；临时配置出错记 `config` 警报并退避重试，不退出服务。断了按 1、2、4…秒重连，最长 1 分钟，同步成功一次就从头算。仓库没了、上游配置拿掉了，它自己退出。同一时间只做一个同步（`upstream/pass.lock`）。测试时设环境变量 `AIGIT_UPSTREAM_NO_DAEMON=1` 不自动拉起。

**命令。**

| 命令 | 做什么 |
|---|---|
| `aigit upstream` | 前台同步一次就退出；连不上报 `offline` |
| `aigit upstream start`、`stop` | 起、停本机服务 |
| `aigit upstream status` | 登记状态（`installed`）、本机服务在不在、两边主干、合并规则指纹（`merge_rules`、`upstream_merge_rules`）、警报（客户端含 `offline`、`protocol`、`config`、`sync`、`duplicate_machine`、`server_changed`、`mailbox_reset`、`machine_changed`、`merge_rules_mismatch`、`apart`、`main_conflict`、`rewound`、`not_installed`、`cancel_late:…`、`send:<改动>`、`server_closed:<改动>`、`local_mail:<running\|aborted>:<号>`；服务器端含 `mail:<状态>:<号>`、`mail:stale:<号>`、`machine_offline:<机器>`、`duplicate_machine:<机器>`、`apart:<机器>`）、在等请求（`requests`，含 `cancel_pending`）、未清未完信（`mail`）与服务器已接入机器（`machines`） |
| `aigit upstream reset` | 一次把本机 `main` 分支、本机主干（`refs/aigit/main`）与 `refs/aigit/upstream/seen` 对齐到上次拉回的服务器主干并清 `rewound`/`apart`/`main_conflict` 警报 |
| `aigit upstream dismiss <kind>\|--all` | 清除一次性警报：`cancel_late:*`、`server_changed`、`mailbox_reset`、`machine_changed`、服务器 `duplicate_machine:<机器>` 和服务器异常信 `mail:<failed\|aborted\|dir_gone>:<号>`（记 `dismissed` 保留审计、`status` 跳过）；状态型警报（含本机 `duplicate_machine`、服务器 `apart:<机器>`/`machine_offline:<机器>`、`local_mail:*`、`mail:stale:*`）与 `new`/`taken` 的信显式拒绝并说明原因 |
| `aigit upstream at <改动> [--stdin] -- <参数…>` | 在服务器上给改动所在的目录放一条 aigit 命令（`--stdin` 透传标准输入；本机失败退出非 0 且按规范给 `error`/`message`） |
| `aigit upstream mail show <号> \| ls` | 在服务器上只读查单封信终态（含 `state`/`dismissed`/`result`）或按条件列出信箱 |
| `aigit upstream install [--server]`、`uninstall` | 客户端设 `aigit.landHere false` 并登记 `pre-land`/`on-event`/`status`；加 `--server` 只登记 `status`；`uninstall` 撤登记、停服务并拿掉 `aigit.landHere` |
| `aigit-upstream serve <仓库>` | 服务器那一端，由 ssh 叫起 |

**配置。**

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-upstream.remote` | 不写 | git 远端的名字。不写就不同步，落地前一律放行 |
| `aigit-upstream.interval` | 1 | 本机有事后攒几秒一起送 |
| `aigit-upstream.ssh` | `ssh` | 连服务器的命令，照 `GIT_SSH_COMMAND` |
| `aigit-upstream.alarmAfter` | 300 | 连不上超过这么多秒记一条警报 |

**测试。** `aigit-plus/aigit-upstream/tests/`，都是默认级：`flow.rs`、`offline_main.rs`、`mailbox.rs`、`daemon.rs`、`ssh.rs`、`pipe.rs`、`revert_and_rules.rs`、`state_machine.rs`、`close_and_dismiss.rs`、`land_here.rs`、`cancel_confirm.rs`、`stream_serve.rs`、`server_status.rs`。`sim/` 是模拟：服务器那一端（`Server::handle`）和几台机器的本机这一边（`Machine::pass`）在一个进程里，之间是假网络 `sim/net.rs`（含 `down/mail.rs` 的 `mail_before_exec`/`mail_after_exec` 崩溃故障点）。`sim/invariants.rs` 查 Lean 模型 5 组性质中的 (a)–(d)（已落地只由服务器产生、本机主干只快进、没中断的信跑一次且 `aborted` 最多一次并出现在服务器警报里、落地请求不丢不重；(e) 主干退回保护由定向测试查）。`sim/gaps.rs` 及 `sim/gaps/{base,identity,round3,round4,round4_extra}.rs` 覆盖 `gaps.md` 与第三、四、五轮审查全部确定测试。随机场景默认级跑一个种子 30 步两台机器，全量级（`AIGIT_TEST_LONG=1`）12 个种子 60 步三台机器；出错时打印种子，`UPSTREAM_SIM_SEED=<种子>` 重放，`UPSTREAM_SIM_TRACE=1` 打印每一步。

量到的数（9，调试版、本机路径的远端）：一次闲着的同步问 3 句，约 0.15–0.25 秒，不随改动数变。有活时跟着改了的改动数走：三台机器各 4 个新改动，两遍同步 54 句、上行约 6.6 KB、下行 70–110 KB、5–7 秒；各 20 个，198 句、上行约 29 KB、下行 0.7–1.5 MB、33–50 秒。当时下行的大头是服务器 `show` 的回答（带着这个改动的全部版本），时间的大头是每个改动在两边各起几次 aigit。

改用 `latest` 之后（一批改动只问一次最新的一版，要送、要拿的版本各一次 `git push`、`git fetch`），2026-12-08 在同一台机器、同样负载下前后各跑两次，各 20 个改动：两遍同步的请求从 198 句降到 82 句，上行约 29 KB 降到 27 KB，下行 0.70 / 1.53 MB（第 0、1 轮）降到 0.57 / 1.31 MB，时间从 35–55 秒降到 23–40 秒（机器上同时有别的编译，时间抖得厉害，请求数和字节数是准的）。闲着的同步不变：3 句、约 0.2 秒。各 4 个改动时，下行里 `events` 约占 52%（服务器的全部事件，带着三段名字），`latest` 约 30%，`publish` 的回答约 17%。剩下的时间主要是每个改动在两边各 `publish` 一次，服务器那边每句转发的请求都起一个 aigit；要再快，得有一次记一批版本的操作，或者服务器那边不再每句起一个 aigit（还没做）。

补上 `gaps.md` 的几条之后（2026-12-08，`hello` 在服务器上多起一次 `aigit plugin ls` 拿 `last_event`，普通落地送请求前只问 `show`、只有撤回/退回主干或极少数 `sending`/`superseded` 回退才按 `request_id` 查 `queue`），各跑两次：闲着的同步仍是 3 句、0.09–0.17 秒；各 4 个改动，两遍同步 34 句、上行约 6.3 KB、下行 59 / 96 KB（第 0、1 轮）、4.7–6.0 秒。

服务器仓的 `aigit upstream status`（`aigit-web` 有页面连着时每 10 秒轮询一次）：2026-12-08 优化前每次全表扫 `mail.db`（把已完成的信也读出来反序列化）、每次多起 1 次 `aigit request main` 和 3 次多余的 `git config`，调试版 10 次中位耗时在 0 / 1,000 / 5,000 / 20,000 封已完成信（加 3 封未完成信）下为 16.6 / 29.9 / 96.5 / 284.7 毫秒。改为 `mail.db` 部分索引（`mail_undone`、`mail_pending`）只查未完成信、首次查完 `machine` 写入 `state.db` 缓存、只读 `aigit-upstream.remote` 之后，同样条件降到 6.8 / 7.4 / 7.2 / 8.6 毫秒，不再随历史信件数增长（测试在 `tests/mailbox.rs::server_status_caches_machine_id_and_ignores_done_mail_volume`）。

新机首次同步与长连接去自回声（2026-12-08，调试版、经包装脚本计真实线上传输）：
- 新机首次同步面对服务器上 5 / 20 / 50 个历史已关闭改动 + 2 个开放改动：改前从事件 0 拉全量并逐个导入再关闭，耗时 1,278 / 2,501 / 4,496 毫秒，下行 18,897 / 60,979 / 145,242 字节，导入 7 / 22 / 52 个改动；改用 `hello(since: null)` + `changes(all=false)` + 跳过未导入已关闭改动后，降到 684 / 407 / 337 毫秒，下行稳定在 2,854 / 2,856 / 2,858 字节，只导入 2 个开放改动（不再随历史已关闭改动数线性增长，测试在 `tests/state_machine.rs::new_machine_first_sync_skips_historical_closed_changes`）。
- 长连接守护进程（`interval = 0.2s`）：改前对端发 1 个改动触发 2 次同步（导入引发本机自回声）、推 693 字节，本机发 1 个改动触发 2 次同步（服务端回推本机事件）、再推 696 字节，信箱送达耗时 ~1.30 秒；改为轻量提示并过滤两端自回声、推送立即处理后，对端 1 个改动只触发 1 次同步、推 27 字节，本机 1 个改动只触发 1 次同步、服务端 0 次回推，信箱送达耗时降到 ~25 毫秒（测试在 `tests/daemon.rs::long_connection_eliminates_self_echo_and_sends_lightweight_pushes`）。

同步 `events` 接入 `exclude` 排除高频无关事件（2026-12-08，`down::scan` 排除 `opened`/`conflict_*`/队列事件等 13 种，`up::scan` 排除 12 种、保留 `waiting`），同机 `sync_cost_follows_what_changed` 改前改后对比：
- 3 台机器、每台 4 个改动：第 0 轮下行 55,054 → 48,636 字节（-11.7%），第 1 轮下行 95,917 → 54,553 字节（-43.1%）；请求数不变（36 / 34 句），上行因带 `exclude` 列表增约 1 KB（6.3 → 7.4 KB）。
- 3 台机器、每台 20 个改动（`AIGIT_TEST_LONG=1`）：第 0 轮下行 518,172 → 274,073 字节（-47.1%），第 1 轮下行 1,314,805 → 376,066 字节（-71.4%，高并发冲突下 `conflict_found` 不再回传）；请求数不变（84 / 82 句），闲着同步仍是 3 句。

`serve` 改用单条 `aigit request --stream`（2026-12-09，调试版、经包装脚本计 `aigit` 派生进程数，每档 3 次取中位数，单次会话含 `open` + `hello` + 连续转发 N 条 `show`/`publish`/`main` 请求）：
- 转发 50 条请求：耗时 1,266.6 ms → 1,111.4 ms（-12.3%，三次 `[1266.6, 1390.2, 1264.9]` → `[1111.4, 1067.3, 1315.8]`）；`aigit request` 进程数 52 → 1（-98.1%，总 `aigit` 进程 59–61 → 6–8，余下为事件监听 `events --wait`）。
- 转发 200 条请求：耗时 3,084.5 ms → 1,824.4 ms（-40.9%，三次 `[3084.5, 3087.5, 2593.8]` → `[1997.3, 1443.1, 1824.4]`）；`aigit request` 进程数 202 → 1（-99.5%，总 `aigit` 进程 208–211 → 7–10）。剩余每句 ~9 ms 的大头在内核 `crates/aigit/src/main.rs` 的 `--stream` 循环里每行都会重新 `Store::discover`、`mirror::align`、`workdir::close_gone`。

