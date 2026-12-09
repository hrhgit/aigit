# `aigit-upstream`：这一版怎么做的

**线上说什么。** 一行一个 JSON。往上是请求 `{"call":<号>,"op":…}`，回答 `{"re":<号>,"ok":…}`；服务器主动推的是轻量提示 `{"push":"events","next":<序号>}` 和 `{"push":"mail","count":<封数>,"max_id":<最大号>}`（不双传完整载荷，服务端按连接游标与机器号过滤掉该机器自己的版本/关闭事件及无关事件，避免自回声）。`op` 是 `publish`、`close`、`enqueue`、`revert`、`cancel`、`entry`、`show`、`latest`、`events`、`main`、`queue`、`changes`、`status` 时，去掉 `call` 原样经 `serve` 持有的单条 `aigit request --stream` 长连接转给服务器上的中心（复用 `aigit-plugin-kit::center::Stream::raw_ask` 整行缓冲写与安全 `Drop`，并附环形 stderr 诊断；流断开时自动重开，写操作重试前复核会话，发送前断开或只读/带精确 `request_id` 的幂等写重试一次，非幂等写发送后断开直接返回错误不盲重试，退出前显式 `close_stream()`；排队请求号由内核 `queue.request_id` 持久保存并返回）。会话把关只在服务器入口（`Server::handle_in_session`）做一处，客户端不盖章：除明确列为只读的操作（`READ_ONLY_OPS`）外其余全视为写操作（含 `client_alarms` 及未来新操作），缺少会话或会话代数过期一律拒收（`stale_session`）；`main_in` 与转发写共用 `request_checked(..., Some(conn))`，断流重开后同样复核会话。管道（`src/pipe.rs`）抓取子进程 stderr 尾部（4 KiB），读到非 JSON 行或 `re` 不匹配的帧（含 `re: null`）立刻以 `protocol` 错失败并附 stderr，不再干等；单次调用共用一个总超时（覆盖连接、写与读），`Drop` 时关 stdin/stdout 并经 `kit::util::reap_child` 回收子进程。另有这里自己的六个操作：

| `op` | 做什么 |
|---|---|
| `hello` | 连上。带 `machine`（本机中心的机器号）、`since`（读到服务器的第几个事件；新机首次同步传 `null`）、`site`（`<主机名>:<仓库路径>`，用于发现拷贝 `.git/aigit/state.db` 的两机同号），以及可选的 `local_main` 与 `client_alarms`（客户端分叉警报写入服务器独立的 `client_apart:<machine>` 键，不覆盖服务器自己查出的 `apart:<machine>`；为空时一并清两键，不再在服务器上用客户端 `local_main` 判祖先）。若与服务器同号或同一 `machine` 已被另一 `site` 占用，拒绝、报 `duplicate_machine` 并在服务器 `server.db` 记 `duplicate_machine:<machine>` 警报。回答 `protocol`（现在是 1）、服务器支持的操作清单 `ops`（客户端据此判断是否支持 `mail_take`，不再猜 `usage` 错码）、服务器当前主干 `main`、合并规则指纹 `merge_rules`、`last_event`、服务器机器号 `server_machine`、信箱标识 `mail_box`（严格只读打开 `mail.db`，不建库）和该机器递增后的单调会话代数 `session` |
| `client_alarms` | 写操作（需有效会话）。一轮同步内客户端分叉警报（`rewound`/`main_conflict`）相对 `hello` 有变化时补报，更新服务器 `client_apart:<machine>`（清空时同时清 `apart:<machine>`），不重发 `hello` |
| `main_in` | 本机主干有服务器没有的提交（先推到服务器的 `refs/aigit/upstream/in/<机器号>`）：送之前若本机 `main` 分支头（`{"op":"main"}` 的 `mirror.at`）在本机主干之后且带着服务器主干的新提交（如本地 `git merge refs/aigit/upstream/main` 解冲突），`up::main` 先用 `advance` 带 `landings_from: "refs/aigit/upstream/main"` 担保服务器落地让本机主干前进（被拒则把内核错误原样记入 `main_conflict`、不重试）。服务器端只读一次 `op:"main"`，核对并记住被 git 退回掉的旧主干 tip（`sync_rewound` 用正向 `kinds: ["main_advanced"]`），若新来的提交带着被退掉的提交（`git merge-base --all`）一律拒收、回答 `rewound` 并记服务器 `apart:<machine>`。然后经 `request_checked(..., Some(conn))` 交给服务器中心的 `advance`（`merge: true`，`base` 是本机见过的服务器主干，作者记成送来的那台机器）：冲突回答 `conflict` 和冲突文件；带落地说明行回答 `landing_outside`；`base` 之后被退回回答 `rewound`；主干一直在动回答 `busy`（`gaps.md` 第 7、8、9 条）。本机 `follow_main` 也走本机中心的 `advance`（`landings: true`，`base` 是本机主干） |
| `mail` | 严格只读打开 `mail.db`（库不在直接返回空），返回给 `machine` 的、还没回报的信（`new` 与 `taken`）及 `mail_box`；客户端带旧 `mail_box` 时统一回 `ok: false, error: "stale_mailbox"` |
| `mail_take` | 执行信前先向服务器原子把 `new` 标为 `taken` 并记随机 `claim` 口令（校验 `mail_box`，不符回 `ok: false, error: "stale_mailbox"`）：同口令重试放行、不同口令返回 `taken: false`（扛住客户端 `state.db` 丢失不重跑） |
| `mail_done` | 回报一封信（校验 `mail_box`，不符回 `ok: false, error: "stale_mailbox"`）：严格校验 `state` 必属 `done`/`failed`/`aborted`/`dir_gone`（非法值报 `usage`），`result` 是输出 |

推下来的提示只当成“该去看看了”：本机照样按自己记的序号去读事件，所以推的丢了、重了、乱了都不要紧。服务端在 `Server::open` 时通过 `{"op":"main"}` 校验仓库是否已 `aigit init`，不探测内核私有文件名。

**git 对象。** 版本推到服务器的 `refs/aigit/v/<改动>/<提交>`；本机 `main` 分支提交推到服务器的 `refs/aigit/upstream/in/<机器号>`；主干只记一个客户端引用 `refs/aigit/upstream/main`（旧版遗留的 `refs/aigit/upstream/seen` 升级时在 `compat` 中清掉）；别的机器的版本先拉到 `refs/aigit/upstream/v/<改动>`，在本机 `publish` 之后删掉。用的是 `aigit-upstream.remote` 那个远端；设了 `aigit-upstream.ssh` 时 git 也用它（`GIT_SSH_COMMAND`）。

**远端地址。** 照 git 认：`ssh://…`、`主机:路径` 经 ssh，叫起服务器上的 `aigit-upstream serve '<路径>'`（命令照 `GIT_SSH_COMMAND` 的写法用 sh 运行）；本机路径（和 `file://`）不经 ssh，直接起 `aigit-upstream serve <路径>`，测试就用这个。HTTP 等别的地址报错。

**角色与只读契约。** 仓库角色统一由 `src/role.rs::inspect` 读取 `aigit-upstream.role`（`client` / `server`，默认不写按 `remote`、客户端钩子和服务器库推导，配置矛盾显式报 `role_conflict`/`lands_here_disabled` 警报而不静默乱猜）。`install` 要求先配 `remote` 并写 `role = client`，`install --server` 拒绝已配 `remote` 或 `landHere false`/客户端钩子的仓并写 `role = server`；`Server::open` 经 `op:"main"` 校验中心已初始化，`hello`/`main_in` 校验服务器 `lands == true`。所有读路径（`status`、`mail show`/`mail ls`、`machine ls`、以及服务端 `hello`/`mail`/`watch_mail` 读 `mail.db`）一律走唯一只读入口 `src/db.rs::open_db_readonly`（`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`，文件不存在或建表半途返回 `None`，绝不建库/切 WAL/跑 DDL，打不开时说明路径和原因）；写路径经 `open_db` 在 `BEGIN IMMEDIATE … COMMIT` 事务内建表、建索引与迁移。

**一次同步做什么**（`aigit upstream` 和本机服务每次被叫醒都一样，整轮共用单条本机 `aigit request --stream` 长连接，结束时关闭）：先校验客户端角色（非客户端直接拒、不建 `state.db` 不写警报）→ 查 `aigit.landHere false` 与 `aigit.preLand`/`onEvent`/`status` 登记（断网也查）→ 发 `hello` 前先核对本机中心最新 `machine_id`（变化时更新、清旧交接表、记 `machine_changed` 并通知重连）→ `hello`（核对协议、服务器 `ops`/`lands` 与同号冲突、同步客户端分叉警报到 `client_apart:<机器>`、推进会话代数 `session`、核对 `server_machine` 与 `mail_box`、比对 `merge_rules` 指纹）→ 本机主干送上去（`fetch_main` 先拉对象不覆盖 `UPSTREAM_MAIN`，检查 `carries_from` 并在推进 `UPSTREAM_MAIN` 前落盘 `rewound` 警报；`main_in` 只对真分叉 `rewound`/`landing_outside`/`conflict` 记警报，瞬时错 `busy`/`main_moved`/`stale_session`/`aigit`/`offline` 留待下轮重试）→ 双方以单次 `latest(open=true)` 无状态比对开放改动并按提交号同步新版本与远端改动 → 读本机活跃队列（`queue(all=false)`）对比服务器本机前缀活跃请求（`queue(request_prefix="up/<机器>/")`）无状态对账（撤回多余或带 `want_cancel` 的旧请求、补发缺失请求、拉主干并按 `outcome.rs` 统一收尾）→ 双向带 `unless_queued: true` 同步关闭 → 若本轮分叉警报相对 `hello` 有变化则发 `client_alarms` → 自动清掉主干上已 `revert` 的 `cancel_late:*` → 取信、核对目录、`mail_take`、跑（透传 `stdin`，按 JSON `ok` 或退出码判成败）、回报并确认即删本机待报记录（遇 `stale_mailbox` 丢弃旧信箱待报记录并写日志）。

**记在哪里。** 本机这一边的事都在数据目录的 `upstream/state.db`（读写接口在 `local/mod.rs`、`local/mail.rs`；只留 `meta`/`alarms`/`mail` 与极小的交接表 `want_cancel`/`denials`，旧库遗留的 `sent`/`imported`/`up_dirty`/`down_dirty`/`requests`/`superseded` 表升级时在 `compat.rs` 集中删掉，2027-03-01 后可删），服务器上的信箱在 `upstream/mail.db`（拆在 `mail/mod.rs` 与 `mail/tests.rs`，含 `stdin`/`meta` 列，建表建索引迁移只在写路径事务内做），服务器辅助状态在 `upstream/server.db`（`rewound_tips`、`machines`、`sessions`、`server_alarms`；排队请求号由内核 `asked`/`queue` 表持久保存）。三者共用 `src/db.rs::open_db`，显式设 `PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;`，写事务统一用 `BEGIN IMMEDIATE`。信箱状态名全仓统一在 `kit::tell::MailState`（`new`/`taken`/`done`/`failed`/`aborted`/`dir_gone`）与 `MAIL_KEEP_SECS`（30 天）；客户端 `state.db:mail` 只存自己领了在跑（带口令的 `taken`）或尚未回报的结果，服务器确认 `mail_done` 即删；两端按同一规则在 30 天后清理已结束的信（4 种终态），`mail.db` 的 `dismiss` 记 `dismissed` 保留审计记录。**不要跨机拷贝 `.git/aigit/`**，各自 `git clone` 后 `aigit init` 建独立中心。

**机器号。** 每次 `pass` 发 `hello` 前、`daemon::watch_local` 每轮都直接向本机中心 `{"op":"main"}` 核对当前 `machine`（变化时立刻更新缓存、清旧交接表并重连长连接）；只读 `status` 优先读缓存（服务器优先读 `server.db`），无缓存时再查中心、不写库。换了机器号后，此前发往旧机器号的信不会自动送达，滞留超过 `alarmAfter` 会在服务器报 `mail:stale:<号>`；退役或重建的旧机器可在服务器运行 `aigit upstream machine forget <前缀>` 注销。

**落地、取消与锁序。** `aigit upstream install` 校验 `remote`、先写 `aigit.landHere false`（`--replace-all` 并复核生效配置）与 `aigit-upstream.role = client`，再经 `aigit_plugin_kit::aigit::set_points` 登记 `pre-land`/`on-event`/`status`；`uninstall` 停服务（不吞错）、撤登记（透传 `still`/`installed`）、清 `role` 并拿掉 `aigit.landHere`。`pre-land` 的 `stage: "land"` 全程只读不写库、不连网：查 `denials` 有内容拒绝原因就答拒绝，否则回答“还要等”带 `auto: true` 与 `ask_cancel: true`（`remote` 缺失仍设 `landHere false` 时不带 `auto`）。排队请求与对账拆在 `up/requests/{id,outcome,reconcile}.rs`：请求号统一为 `up/<机器>/<本机号>/<种类>/<目标>`（字段名统一用内核 `reverts`/`to`，兼容旧格式集中在 `compat.rs`，2027-03-01 后可删），取消一律发带 `if_request` 的条件 `op:"cancel"`（不再生成随机取消号；合单条目按请求方单方撤回，全撤才取消条目），全部同步/异步取消和收尾映射集中在 `outcome.rs` 一处；收尾直接读服务器 `op:"entry"` 的 `live` 并经 `op:"cancel"`/`op:"retry"` 驱动本机队列，遇服务器 `detail.infra`/`busy`/`stale_session`/断流留待下轮重试。锁顺序固定为 `pass.lock -> upstream/state.db -> 本机中心 / 远端 RPC`：`pre_land_cancel` 用非阻塞 `try_acquire_pass_lock`，抢不到则写 `want_cancel` 立刻答 `Pending` 打破与 `aigit-work.lock` 的死锁；抢到后复核本机条目版本并携 15 秒总 `deadline` 连服务器条件取消，仅断网/超时（`offline`）答 `Pending` 记 `want_cancel`，换服务器（`server_changed`）/同号冲突/协议错/本机中心错一律答 `deny` 带 `infra: true`。单次撤回、退回主干与原位换版规则见 `gaps.md` 第 2–5 条。

**信箱与给 `kitwide` 用的命令契约。** `aigit upstream at <改动> [--stdin] [--input-json] [--json] -- <参数…>`：`kit::tell` 走 `--input-json --json` 结构化往来，本机与远端调 `agent tell` 都带 `--json`，不再按中文 stderr 判“没装 aigit-agent”或反推命令行参数；`at.rs` 用 `kit::aigit::parse_change_side` 解析目录；带 `--stdin` 时读取最多 4 MiB UTF-8 标准输入原样透传；放信成功返回 `id` 与 `mail_box`；失败时退出码非 0，`--json` 按规范把结构化码与明细（`ran`/`machine`/`dir`/`code`/`output`）放在 `data.*`（`main.rs` 与 `kit::tell` 均改读 `data.*`，顶层过渡字段集中在 `compat` 中留到 2027-03-01 后删）。`Mail::to_full_json()` 只喂给 `op: "mail"` 与 `aigit upstream mail show <号> --json`；`Mail::to_summary_json()` 喂给 `aigit upstream mail ls` 与 `status`（缺 `meta` 或无 `mail.db` 时 `mail show` 与 `mail ls` 均输出 `"mail_box": null`）。CLI 解析改用 `Cli::try_parse()`，带 `--json` 时参数错也输出规范 `usage` JSON。

**服务器状态接入 `aigit status`。** 服务器运行 `aigit upstream install --server` 设 `aigit-upstream.role = server` 并只登记 `aigit.status`（已配 `remote` 或 `landHere false`/客户端钩子时拒绝）。`aigit upstream status --json` 严格只读打开已有库，顶层输出 `role`、`installed`、`machines` 与摘要 `mail`，服务器侧 `alarms` 包含异常/滞留信、掉线机器、`duplicate_machine`、`apart`、`lands_here_disabled` 与 `role_conflict`；文本输出在服务器角色下省略客户端专属行；`aigit-web` 对 `alarms`/`mail`/`machines` 非空的插件不会因 `installed: false` 按 `Missing` 丢弃。

**本机服务与事件订阅。** 进程号直接写在已锁的 `upstream/daemon.lock`（只读 `status` 不建锁文件；Windows 无法跨进程读时回退读 `state.db`），日志在 `upstream/daemon.log`。全部事件正向白名单与唤醒判断集中在一处 `src/events.rs`（`SERVER_REWOUND_KINDS`、`SERVER_WATCH_KINDS`、`LOCAL_WATCH_KINDS`、`MAIN_MOVING_KINDS`，不认识的种类一律返回 `false`，删掉 `opened` 死分支，本机 `rejected` 与任意来源 `reverted` 均唤醒）：`install` 登记 `--on-event` 时按 `LOCAL_WATCH_KINDS` 写 `aigit.upstream.events` 订阅；`serve` 收到首次 `hello` 前经通道阻塞（不 50ms 轮询），`aigit events --wait 30` 带 `--kind`，`watch_mail` 先核对 `mail.db`/`mail.db-wal` 大小与修改时间变了才只读查库，退出时杀并回收 `aigit events` 子进程且 `join` 全部后台线程不留孤儿；客户端 `daemon/watch` 调 `aigit events --wait 30` 带 `--kind`，仅在超时、收到会动主干的事件（`main_advanced`/`reverted`）或陌生机器号时才读 `op:"main"`。连着时每秒热检配置快照，断了退避重连最长 1 分钟；同一时间只做一个同步（`upstream/pass.lock`）。测试时设 `AIGIT_UPSTREAM_NO_DAEMON=1` 不自动拉起。

**命令。**

| 命令 | 做什么 |
|---|---|
| `aigit upstream` | 前台同步一次就退出；连不上报 `offline` |
| `aigit upstream start`、`stop` | 起、停本机服务 |
| `aigit upstream status` | 登记状态（`installed`）、本机服务在不在、两边主干、合并规则指纹（`merge_rules`、`upstream_merge_rules`）、警报（客户端含 `offline`、`protocol`、`config`、`sync`、`duplicate_machine`、`server_changed`、`mailbox_reset`、`machine_changed`、`merge_rules_mismatch`、`main_conflict`、`rewound`、`not_installed`、`cancel_late:…`、`send:<改动>`、`server_closed:<改动>`、`local_mail:<状态>:<号>`；服务器端含 `mail:<状态>:<号>`、`mail:stale:<号>`、`mail:unknown:<号>`、`machine_offline:<机器>`、`duplicate_machine:<机器>`、`apart:<机器>`、`client_apart:<机器>`）、在等请求（`requests`，含 `cancel_pending`）、未清未完信（`mail`）与服务器已接入机器（`machines`） |
| `aigit upstream reset` | 一次把本机 `main` 分支（去首尾空白，按 `git worktree list --porcelain -z` 跳过 bare/prunable 找工作树）与本机主干（`refs/aigit/main`）对齐到 `refs/aigit/upstream/main`（顺手清遗留 `seen` 引用）并清分叉警报 |
| `aigit upstream dismiss <kind>\|--all` | 清除一次性警报：`cancel_late:*`、`server_changed`、`mailbox_reset`、`machine_changed`、服务器 `duplicate_machine:<机器>` 和服务器异常/未知态信 `mail:<failed\|aborted\|dir_gone\|unknown>:<号>`（记 `dismissed` 保留审计、`status` 跳过）；状态型警报（含本机 `duplicate_machine`、服务器 `apart:<机器>`/`client_apart:<机器>`/`machine_offline:<机器>`、`local_mail:*`、`mail:stale:*`）与 `new`/`taken` 的信显式拒绝并说明原因 |
| `aigit upstream at <改动> [--stdin] -- <参数…>` | 在服务器上给改动所在的目录放一条 aigit 命令（`--stdin` 透传标准输入；本机失败退出非 0 且按规范给 `error`/`message`） |
| `aigit upstream mail show <号> \| ls` | 在服务器上只读查单封信完整载荷/终态（`show`）或按条件列出信箱摘要（`ls`） |
| `aigit upstream machine ls \| forget <前缀>` | 在服务器上只读列出已接入机器，或注销退役/重建的旧机器（清理 `machines`/`sessions`/`apart`/`duplicate_machine` 并提示未达信） |
| `aigit upstream install [--server]`、`uninstall` | 客户端校验 `remote`、设 `aigit.landHere false` 与 `role=client` 并登记 `pre-land`/`on-event`（带 `--events` 正向订阅）/`status`；加 `--server` 校验无冲突、设 `role=server` 并只登记 `status`；`uninstall` 撤登记（同时清 `aigit.upstream.events`）、停服务、拿掉 `aigit.landHere` 并清 `role` |
| `aigit-upstream serve <仓库>` | 服务器那一端，由 ssh 叫起 |

**配置。**

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-upstream.role` | 不写 | 明确角色：`client` 或 `server`；不写时按 `remote`/钩子/服务器库推导，矛盾时报 `role_conflict` |
| `aigit-upstream.remote` | 不写 | git 远端的名字。客户端必需；不写且无客户端配置时不同步 |
| `aigit-upstream.interval` | 1 | 本机有事后攒几秒一起送 |
| `aigit-upstream.ssh` | `ssh` | 连服务器的命令，照 `GIT_SSH_COMMAND` |
| `aigit-upstream.alarmAfter` | 300 | 连不上超过这么多秒记一条警报 |

**测试。** `aigit-plus/aigit-upstream/tests/`，都是默认级：`flow.rs`、`offline_main.rs`、`mailbox.rs`、`mailbox_readonly_and_guards.rs`、`daemon.rs`、`ssh.rs`、`pipe.rs`、`revert_and_rules.rs`、`state_machine.rs`、`close_and_dismiss.rs`、`land_here.rs`、`cancel_confirm.rs`、`cancel_unified.rs`、`stream_serve.rs`、`server_status.rs`、`role_and_server.rs`、`role_config_guards.rs`、`upformal3.rs`、`wire_mailbox.rs`、`wire_session.rs`、`wire_mainline.rs`、`wire_events.rs`、`stateless_sync.rs`、`stateless_requests.rs`。`sim/` 是模拟：服务器那一端（`Server::handle_in_session`）和几台机器的本机这一边（`Machine::pass`）在一个进程里，之间是假网络 `sim/net.rs`（含 `down/mail.rs` 的 `mail_before_exec`/`mail_after_exec` 崩溃故障点）。`sim/invariants.rs` 查 Lean 模型性质 (a)–(d)；`sim/scenario.rs` 随机操作已覆盖编辑、落地、同步、取消（`Cancel`）、关闭（`Close`）、撤回（`Revert`）、发信与断网崩溃。`sim/gaps.rs` 及 `sim/gaps/{base,identity,round3,round4,round4_extra}.rs` 覆盖 `gaps.md` 与历轮审查确定测试。随机场景默认级跑一个种子 30 步两台机器，全量级（`AIGIT_TEST_LONG=1`）12 个种子 60 步三台机器；出错时打印种子，`UPSTREAM_SIM_SEED=<种子>` 重放，`UPSTREAM_SIM_TRACE=1` 打印每一步。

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
- 转发 200 条请求：耗时 3,084.5 ms → 1,824.4 ms（-40.9%，三次 `[3084.5, 3087.5, 2593.8]` → `[1997.3, 1443.1, 1824.4]`）；`aigit request` 进程数 202 → 1（-99.5%，总 `aigit` 进程 208–211 → 7–10）。随着 `kstream2`（`W16`）落地，`aigit request --stream` 改由 `CenterSession` 复用同一个 `Store` 并在每行核对配置、中心与主干邮戳：复用长流即可直接看见外部推到 `refs/heads/main` 的提交，不再需要在 `hello`/`main_in`/`advance` 里多发 `op:"main"` 触发对齐。

客户端同步改用每轮单条本机 `aigit request --stream`（`Machine::local_raw`），配合无状态 `latest(open=true)` 与正向 `--kind` 监听后，同机经包装脚本量一轮同步起的总 `aigit` 进程数（含服务端与客户端）：`idle` 5 → 3、`push-5-changes` 9 → 6、`import-5-changes` 11 → 4、`send-land-request` 8 → 4、`follow-main-and-settle` 11 → 4、`b-follow-main` 8 → 4；所有场景下单次 `aigit request` 进程数均从 3–8 降到 **0**（固定为服务端 1 条 + 本机 1 条 `request --stream`）。

删掉 `sent`/`imported`/`requests`/`superseded` 影子状态表并改用 `latest(open=true)` + `queue(request_prefix)` 无状态对账后（2026-12-09，调试版、经 `strace -f -e trace=execve` 计总派生进程数、5 次取中位数，本机在排等待条目 N = 0 / 10 / 100）：
- 稳态一轮同步（N 条均已排上服务器）：中位耗时 **222.3 → 146.4 ms**（N=0，-34.1%）、**319.2 → 226.8 ms**（N=10，-28.9%）、**2,463.5 → 1,102.3 ms**（N=100，-55.3%）；总派生进程数 **55 / 75 / 255 → 16 / 16 / 16**（恒定 O(1)，其中 `aigit` 进程 6 / 26 / 206 → **4 / 4 / 4**，`git` 进程 47 → **10**）。
- 首次补发一轮同步（N 条待发推送并排队，3 次取中位数）：中位耗时 **173.0 → 121.6 ms**（N=0）、**1,823.4 → 1,096.6 ms**（N=10，-39.9%）、**16,631.9 → 12,608.3 ms**（N=100，-24.2%）；总派生进程数 **55 / 118 / 962 → 16 / 57 / 735**（其中 `aigit` 进程 6 / 57 / 491 → **4 / 13 / 102**）。

