# `aigit-upstream`：这一版怎么做的

**线上说什么。** 一行一个 JSON：
- 帧与推送：往上是请求 `{"call":<号>,"op":…}`，回答 `{"re":<号>,"ok":…}`；服务器主动推的是轻量提示 `{"push":"events","next":<序号>}` 和 `{"push":"mail","count":<封数>,"max_id":<最大号>}`（不双传完整载荷，服务端按连接游标与机器号过滤掉该机器自己的版本/关闭事件及无关事件，避免自回声）。
- 操作表与把关：服务器支持的全部操作集中在一张表 `src/server/ops.rs::OPS`，每行写清路由（转发给中心或服务器自身处理）和会话类：
  - 不要会话：8 个只读转发请求（`main`、`show`、`latest`、`entry`、`events`、`queue`、`changes`、`status`）加上只读探针 `info`；
  - 开会话：`hello`；
  - 要会话：其余全部，包括 5 个转发写操作、`client_alarms`、`main_in`、`mail`、`mail_take`、`mail_done`。
  - 支持清单（`info.ops`/`hello.ops`）、入口会话检查与每机写锁均由此表算出；不在表里的操作回 `usage`。每个已知操作进门都先经 `ConfigWatch` 过一次角色把关（`Need::ServerRpc`）。
- 会话单一状态与校验（`src/server/session.rs`）：
  - 每条连接只维护一份 `ConnSession`（含 `machine`、`session_id`、`session_lock`、`mail_box`、`since`、`told_mail`），`serve` 推送线程直接共用，不再反解析回答 JSON；只有真开了会话才唤醒 `watch_events`。
  - 每次 `hello` 在 `server.db:sessions` 生成全新随机 128 位 `session_id`（取代顺序计数器，升级时旧连接一律算过期重连）；会话有效当且仅当连接 `session_id` 非空且等于该机当前 `session_id`，`server.db` 丢失重建或 `machine forget` 后旧连接不会撞号，一律回 `stale_session`（详见 `gaps.md` 第 2 条）。
  - 所有要会话的操作一律按 `conn.machine` 执行；若请求带了 `machine` 且与会话不同，拒绝并回 `machine_mismatch`。
  - 并发双会话锁（`upstream/sessions/<machine>.lock`）仅在两边 `instance_id` 均非空且相等时视为同一主人（旧客户端不带 `instance` 且库中尚无行的兼容分支在 `src/compat/wire.rs`），等锁走 `kit::fsutil::wait_backoff`。
  - 要会话的操作（从会话检查到执行完）与 `hello` 换会话共持每机阻塞写锁 `upstream/sessions/<machine>.write.lock`，同机串行不交错（不要会话的操作不拿，别的机器不互相等）。
- 转发与本机流重发规则（统一在 `aigit-plugin-kit::center::Stream::ask_with_reopen` / `ask_reopen`）：
  - 服务器转发的 13 个操作、`main_in` 的中心调用、客户端每轮同步的 `Machine::local_raw` 以及 `status/mod.rs`（复用同一条流查 `op:"main"` 与 `op:"queue"`，直接取 `op:"main"` 的主干而不再起 `git rev-parse`）全部共用这一处断流重开逻辑。
  - 发出前断流（`BeforeSend`）重开并重发一次；发出后断流（`AfterSend`）仅对只读内核操作（`kit::center::READ_ONLY_KERNEL_OPS`：`main`、`status`、`changes`、`show`、`latest`、`events`、`queue`、`entry`、`merge`）或带幂等键的请求（非空 `request_id`、`cancel` 的非空 `if_request`、`close` 的 `unless_queued: true`）重开重发一次；非幂等写发出后断流直接报错不盲重试。
  - 重开前调用方提供 `before_reopen` 回调（服务器侧在 `request_checked(..., Some(conn))` 中复核会话，已过期则直接拒为 `stale_session` 不重开）；退出前显式 `close_stream()`。
- 管道与 stderr 缓冲（`src/pipe.rs`）：
  - 子进程 4 KiB 环形 stderr 尾缓冲统一为 `kit::center::StderrTail`，供 `Stream` 与 `PipeLink` 共用；
  - 读到非 JSON 行或 `re` 不匹配的帧（含 `re: null`）立刻以 `protocol` 错失败并附 stderr，不再干等；
  - `PipeLink::timeout` 同时覆盖 `call` 的连接/写/读与 `push`/`fetch` 的 git 子进程（经 `ProcessGroupChild` 启动，超时杀整棵进程树并回 `LinkError::Timeout`）；`Drop` 时关 stdin/stdout 并经 `kit::util::reap_child` 回收子进程。

另有服务器自己的七个操作：

| `op` | 做什么 |
|---|---|
| `info` | 不要会话的只读探针（不建库、不登记、不开会话、不启事件监听）：只读一次 `op:"main"`（非 `ok` 直接回 `aigit`，不退回 `git rev-parse`），回答服务器事实：`protocol`（1）、`ops`、`main`、`merge_rules`、`last_event`、`server_machine`、`lands` 与只读 `mail_box`。供 `install` 探针使用（旧服务器无 `info` 时探针经 `src/compat/wire.rs` 退回空机器 `hello`） |
| `hello` | 开会话（必须带非空 `machine`；旧客户端空机器 `hello` 在 `src/compat/wire.rs` 按 `info` 回答）。带 `machine`、`since`、`site`、`daemon`、`instance` 与可选 `client_alarms`（客户端分叉警报写服务器 `client_apart:<machine>`，为空时一并清 `apart:<machine>`；`local_main` 仅在兼容旧服时由 `compat/wire.rs` 附带）。客户端同步与取消共用唯一 `Machine::handshake`（按参数区分换服是否拒）。搬家（`site` 只换一次）自动更新；与服务器同号、`site` 来回切换（A→B→A）或同 `machine` 开两个不同/空 `instance` 活跃会话一律拒报 `duplicate_machine` 并记警报。回答等于 `info` 的全部事实加上随机会话号 `session` |
| `client_alarms` | 要会话的写操作（一律按 `conn.machine` 执行）。一轮同步内客户端分叉警报（`rewound`/`main_conflict`）相对 `hello` 有变化时补报，更新服务器 `client_apart:<machine>`（清空时同时清 `apart:<machine>`），不重发 `hello`；新服不再发 `local_main`（旧服兼容在 `compat/wire.rs`），回答不再丢弃、出错按 `src/reaction.rs` 处理 |
| `main_in` | 本机主干有服务器没有的提交（先推到服务器的 `refs/aigit/upstream/in/<机器号>`）：送之前若本机 `main` 分支头（`{"op":"main"}` 的 `mirror.at`）在本机主干之后且带着服务器主干的新提交（如本地 `git merge refs/aigit/upstream/main` 解冲突），`up::main` 先核对本机已配 `aigit.landingsFrom = refs/aigit/upstream/main`（未配好报 `config`），再调本机 `advance` 凭该配置担保服务器落地让本机主干前进；本机 `advance` 出错（`take_resolved_merge` 与 `follow_main` 共用 `mainline::handle_local_advance_error`）一律按 `reaction::classify` 走（掉线中止、瞬时错下轮重试、分叉按种类记 `rewound`/`main_conflict`、其余记同名或 `sync` 警报）。服务器端只读一次 `op:"main"`（非 `ok` 回 `aigit`，不退回去用 `git rev-parse`），核对并记住被 git 退回掉的旧主干 tip（`sync_rewound` 用正向 `kinds: ["main_advanced"]`，`last_event < rewound_seq` 时游标归零重扫，`events` 失败回 `aigit`，到页数上限未追平则记进度回 `busy`；`LAST_MAIN` 仅在 `main_in` 成功时写、只作 `sync_rewound` 额外兜底），用单次 `git cat-file --batch-check`（`Runner::existing_commits`）批量检查全表存在性，若新来的提交带着被退掉的提交（`git merge-base --all`；对象被 `git gc` 回收时跳过且不删记录，推回对象后再拦）一律拒收、回答 `rewound` 并记服务器 `apart:<machine>`。然后经 `request_checked(..., Some(conn))` 交给服务器中心的 `advance`（`merge: true`，`base` 是本机见过的服务器主干，作者记成送来的那台机器）：分叉错码（`rewound`/`landing_outside`/`conflict`/`unrelated`，与客户端共用 `reaction::classify` 清单）统一记服务器 `apart:<machine>`；冲突回答 `conflict` 和冲突文件；带落地说明行回答 `landing_outside`（与其它 4 处共用 `mainline::reset_hint()` 提示 `aigit upstream reset`）；无共同祖先回答 `unrelated`；`base` 之后被退回回答 `rewound`；主干一直在动回答 `busy`（`gaps.md` 第 7、8、9 条）。本机 `follow_main` 也走本机中心的 `advance`（`landings: true`，`base` 是本机主干） |
| `mail` | 入口 `OpSession::Required` 统一校验会话与 `machine`（不符报 `machine_mismatch`，未 `hello` 报 `stale_session`）；严格只读打开 `mail.db`（库不在且未带非空 `mail_box` 直接返回空），返回该机还没回报的信（`new` 与 `taken`）及 `mail_box`；客户端带 `hello` 记下的 `mail_box` 对不上（含已有信箱却带 `mail_box: null`/空串）时统一经 `check_mail_box` 回 `ok: false, error: "stale_mailbox"` |
| `mail_take` | 入口统一校验会话与 `machine`，经 `MailBox::take_for` 校验归属（别机或缺失按 `not_found` 回），信件号收 `id`（同时兼容旧字段 `mail`）；执行信前先向服务器原子把 `new` 标为 `taken` 并记随机 `claim` 口令（信箱缺失或 `check_mail_box` 不符含 `null`/空串统一回 `stale_mailbox`，绝不建库）：同口令重试放行、不同口令返回 `taken: false`（扛住客户端 `state.db` 丢失不重跑） |
| `mail_done` | 入口统一校验会话与 `machine`，经 `MailBox::done_for` 在写事务内校验归属（别机或缺失按 `not_found` 回），信件号收 `id`（同时兼容旧字段 `mail`）；回报一封信（信箱缺失或 `check_mail_box` 不符含 `null`/空串统一回 `stale_mailbox`，绝不建库）：严格校验 `state` 必属 `done`/`failed`/`aborted`/`dir_gone`（非法值报 `usage`），`result` 是输出 |

推下来的提示只当成“该去看看了”：本机照样按自己记的序号去读事件，所以推的丢了、重了、乱了都不要紧。服务端在 `Server::open` 时通过 `{"op":"main"}` 校验仓库是否已 `aigit init`，不探测内核私有文件名。

**git 对象与 ssh 命令。** 版本推到服务器的 `refs/aigit/v/<改动>/<提交>`；本机 `main` 分支提交推到服务器的 `refs/aigit/upstream/in/<机器号>`；主干只记一个客户端引用 `refs/aigit/upstream/main`（旧版遗留的 `refs/aigit/upstream/seen` 升级时在 `compat` 中清掉）；别的机器的版本先拉到 `refs/aigit/upstream/v/<改动>`，在本机 `publish` 之后删掉。用的是 `aigit-upstream.remote` 那个远端。

**远端地址与 ssh 取法。** 照 git 认：`ssh://…`、`主机:路径` 经 ssh，叫起服务器上的 `aigit-upstream serve '<路径>'`；本机路径（和 `file://`）不经 ssh，直接起 `aigit-upstream serve <路径>`，测试就用这个；HTTP 等别的地址报错。ssh 命令在控制通道（`pipe.rs`）、git 推拉（`pipe.rs`）与 `install` 初始分叉拉取（`install.rs`）三处共用唯一函数 `config::resolve_ssh_command` / `Config::ssh_command`：
- 配了 `aigit-upstream.ssh`（`Config.ssh` 为 `Option<String>`，区分未配与显式配成 `"ssh"`）：用配置值；
- 没配但环境里有非空 `GIT_SSH_COMMAND`：用环境变量；
- 都没有：用 `"ssh"`。
- 控制通道拿到命令串后经 `platform::shell_command`（`sh -c '<命令> "$@"'`）运行，带参数（如 `-i <钥匙>`）与推拉一致。

**配置、角色与只读契约。**
- 单次读取与变更监视：每次 `Config::load` 只起一次 `git config --null --get-regexp`，`aigit.landHere` 直接从原文走 `kit::git::parse_bool` 按 git 布尔规则解析；服务器每条请求与常驻守护每轮经 `kit::git::ConfigWatch` 核对仓库 `config`、`~/.gitconfig` 与 XDG `git/config` 的文件戳（经 `kit::platform::file_stamp`），戳变了才重读，未变直接复用上次 `Config`（不起子进程）。`alarmAfter`/`interval` 只在 `config.rs` 解析一次（负数、非数字、`inf`/`NaN` 均报 `config` 错，全程保持 `Duration` 不截成整数）；内核读 `aigit.landHere` 走 `Git::config_bool_strict`，非法值报 `config` 拒绝落地。
- 角色把关：角色只看 `aigit-upstream.role` 和 `remote`/钩子（仅未写配置且留着旧库时在 `compat.rs` 兼容并报警告，文件与配置矛盾只报警告不翻角色），`Config::with_remote` 换了远端会重算角色；全部入口（含服务器全部操作、`pre-land` 落地与取消、`daemon`/`watch` 重读配置、`reset`/`at`/`status`/`dismiss`）统一调 `role::check(&Config, Need)`，`Need::ServerOnly` 与 `Need::ServerRpc` 用同一判法检查全部致命冲突，角色配错一律报 `role_conflict`，`at` 对远端改动用 `Need::ServerOnly` 不在非服务器仓建 `mail.db`，长连接角色被改后重读即退出。
- 只读契约与共用 kit：所有读路径（`status`、`mail show`/`ls`、`machine ls`、服务端只读 `mail.db`）走唯一只读入口 `db::open_db_readonly`，写路径走 `open_db` + `db::write_tx`（`BEGIN IMMEDIATE`）。错误码原样透传，调 git/aigit、进程锁、主机名、shell、回收子进程与 `--json` 参数解析全部走 `aigit-plugin-kit`。

**一次同步做什么**（`aigit upstream` 和本机服务每次被叫醒都一样，整轮共用单条本机 `aigit request --stream` 长连接，结束时关闭）：
- 先校验客户端角色（非客户端直接拒、不建 `state.db` 不写警报）→ 查 `aigit.landHere false` 与 `aigit.preLand`/`onEvent`/`status` 登记（断网也查）→ 发 `hello` 前先核对本机中心最新 `machine_id`（变化时更新、清旧交接表、记 `machine_changed` 并通知重连）→ `hello`（核对协议、服务器 `ops`/`lands` 与同号冲突、同步客户端分叉警报到 `client_apart:<机器>`、推进会话代数 `session`、核对 `server_machine` 与 `mail_box`、比对 `merge_rules` 指纹）。
- 本机主干送上去：`fetch_main` 先拉对象不覆盖 `UPSTREAM_MAIN`，检查 `carries_from` 并在推进 `UPSTREAM_MAIN` 前落盘 `rewound` 警报；连服失败（`PipeLink::connect`）前台与常驻共用 `daemon::handle_connect_error`（`config`/`no_remote` 记 `config` 警报、不算掉线，其余算掉线）；客户端拿到服务器或本机内核错误码怎么反应只查 `aigit-plus/aigit-upstream/src/reaction.rs` 一张表（常驻同步与前台单次同步记警报方式一致：`offline`/`timeout` 停本轮算掉线，`busy`/`main_moved`/`stale_session`/`aigit` 一时的不记警报，`rewound` 记 `rewound`，`landing_outside`/`conflict`/`unrelated` 记 `main_conflict`，`duplicate_machine`/`protocol` 记同名警报，其余含 `upto_stale` 与服务器回的 `lands_here_disabled`/`role_conflict` 记 `sync` 并带上码和原话）。
- 双方以单次 `latest(open=true)` 无状态比对开放改动并按提交号同步新版本与远端改动（`sync_versions` 与请求补发 `push_change_for_request` 共用 `plan_change_versions` + `publish_plans`：遇 `Transient` 不写 `send:<改动>` 留待下轮、遇非瞬时错写 `send:<改动>`、遇服务器已关写 `server_closed:<改动>` 并更新 `report.sent_versions`）→ 读本机活跃队列（`queue(all=false)`）对比服务器单次 `queue(request_prefix="up/")` 按本机过滤后的活跃请求无状态对账（所有本地作废统一经 `retire_request` 先在服务器了结、补发缺失请求、拉主干并按 `outcome.rs` 统一收尾）→ 双向带 `unless_queued: true` 同步关闭。
- 若本轮分叉警报相对 `hello` 有变化则发 `client_alarms` → 自动清掉已了结的三种 `cancel_late:*`（落地、撤回、退回主干）→ 带 `hello` 记下的 `mail_box` 取信（不采信回答里的 `mail_box`）、核对目录、落盘 `new` 口令并 `mail_take`、跑（与 `at` 共用一处执行，透传 `stdin`，JSON `ok:false` 退出码 0 算 1，失败结果写信箱前按 64 KiB 截断）、回报并确认即删本机待报记录（三处遇 `stale_mailbox` 走同一处理函数丢弃旧信箱待报记录并写日志）。

**记在哪里与单一清单。**
- 数据库与锁：本机数据在 `upstream/state.db`（`meta`/`alarms`/`mail` 含发 `mail_take` 前的 `new` 行、运行中的 `taken` 行与未回报终态、`want_cancel`/`denials`），服务器信箱在 `upstream/mail.db`，服务器状态在 `upstream/server.db`（`rewound_tips`、`machines` 含 `has_daemon`、`machine_old_sites`、`sessions` 含随机 `session_id` 与 `instance_id`、`server_alarms`），活跃双会话锁在 `upstream/sessions/<machine>.lock`，每机写与换会话的阻塞写锁在 `upstream/sessions/<machine>.write.lock`。三库共用 `src/db.rs::open_db`（`WAL` + `synchronous=FULL`）与 `write_tx`，并统一提供 `open_existing` 避免无库时凭空建库。
- 警报与反应表：全部警报元数据集中在 `src/alarms.rs::CATALOG`（归属端、自动清/一次性清、存储位置、分叉集合、帮助文，`dismiss`/`status`/`local`/`server_state`/`--help` 共查；信箱可清项按 `MailState` 明确登记 `mail:<failed|aborted|dir_gone|unknown>:`，`dismiss --help` 与格式报错共用 `dismissible_mail_display`；`lands_here_disabled`/`role_conflict` 标为只现算不落库）；客户端分叉警报只有一格、只有 `rewound`/`main_conflict` 两个名字（不再写 `apart`，读写只经 `State` 三函数，本机主干成为服务器主干祖先或 `reset` 时清除）；客户端错误码反应表集中在 `src/reaction.rs`。
- 兼容与安装清单：全部过渡兼容分支集中在 `src/compat.rs`、`src/compat/requests.rs` 与 `src/compat/wire.rs` 并注明删除条件（含旧服无 `info` / 旧客空 `machine` `hello` / 旧服 `local_main` / 旧客空 `instance` 会话锁 / 旧服忽略 `mail_box: null`、旧内核 `pre-land` 缺 `machine` 回退、旧内核条目回答缺 `live` 补查、旧服 `revert --to --upto` 仍回带 `data.upto` 的 `main_moved` 归一成 `upto_stale`、旧服退回提交缺 `Aigit-Rollback-Upto` 时的收尾兜底、旧请求号解析与 `cancel {if_request}` 撤回、旧 `denials` 表缺 `kind` 与未核实 `denials` 一次性升级迁回 `want_cancel`、旧 `server.db:sessions.epoch` 迁成随机 `session_id`、开库清理旧 `lands_here_disabled`/`role_conflict` 行及把旧 `apart` 迁成 `main_conflict`）；全部安装配置键与 hook 点集中在 `src/install.rs` 清单供 `install`/`uninstall`/`--help` 共用。**不要跨机拷贝 `.git/aigit/`**，各自 `git clone` 后 `aigit init` 建独立中心。

**机器号与身份。** `pre-land` 两个阶段直接从内核输入读中心机器号 `machine`（旧内核缺省时在 `compat` 回退读 `op:"main"`，两阶段读失败均答 `InfraDeny`）；其余入口（`status/mod.rs`、`machine.rs` 等）每次从中心 `{"op":"main"}` 现取，不读旧缓存、`status` 无三级回退；`state.db:meta["machine"]` 只留“上次看到的号”用来发现换号（记 `machine_changed` 并清旧交接表）。合并规则比对由 `machine::compare_merge_rules` 统一提供（`status` 严格只读）；机器列表与掉线判断由 `machine_cmd::collect_machines` 统一提供（按需机器 `has_daemon=false` 只显 `last_seen` 不报 `machine_offline`）。`machine forget` 同步把该机未完成的信（`new`/`taken`）标成 `aborted`（不再留 `mail:stale`），并删除 `refs/aigit/upstream/` 下以该机器号为键的全部引用（如 `refs/aigit/upstream/in/<机器号>`，JSON 返回 `deleted_refs`）。

**落地、取消与锁序。** `aigit upstream install` 按 git 规则选远端并经 15 秒只读 `info` 探针确认连得上再写配置（支持 `client`/`server` 互切；`uninstall` 按清单撤回全部配置与自动写入的 `remote`，不自动取消服务器上已在排的请求，见 `gaps.md` 第 4 条）。排队请求与对账拆在 `up/requests/{mod,id,outcome,reconcile,send}.rs`：请求号统一为 `up/<机器>/<本机号>/<种类>/<目标>`，列服务器在排请求只有 `id::list_active_requests` 一处。全部本机作废（取消、拒绝、清 `want_cancel`，含 `pre_land_cancel` 联网路径与旧格式请求号）统一走唯一入口 `up/requests/mod.rs::retire_request` 先向服务器发 `cancel {if_request}` 了结，再在单笔事务（`State::record_settled`）里删 `want_cancel` 并写 `denials`；`denials` 语义（“服务器已经了结，本机照这个收尾”）、`Denial::Canceled` 展示（`pre-land(land)` 理由与 `status` 的 `canceling`）、`server_changed`/升级迁移及锁序（`pass.lock -> state.db -> RPC`，`pre_land_cancel` 仅开一条读写连接）详见 `gaps.md` 第 2–5 条。

**信箱与给 `kitwide` 用的命令契约。**
- `aigit upstream at <改动> [--stdin] [--input-json] [--json] -- <参数…>`：`kit::tell` 走 `--input-json --json` 结构化往来，并把已查到的 `machine`/`dir` 放进输入 JSON（`at` 收到两者时直接入箱，不再二次跑 `op:"show"`；缺省时自己查）；本机与远端调 `agent tell` 都带 `--json`，不再按中文 stderr 判“没装 aigit-agent”或反推命令行参数。
- `at.rs` 用 `kit::aigit::parse_change_side` 解析目录，并与 `down/mail.rs` 共用一处目录命令执行（JSON `ok:false` 但退出码 0 时统一算 1、不截断输出，64 KiB 截断只在写进信箱时做）；带 `--stdin` 时读取最多 4 MiB UTF-8 标准输入原样透传。
- 信件号字段名全仓统一叫 `id`：`at` 放信成功返回 `id` 与 `mail_box`，`mail_take`/`mail_done` 入参与 `status.alarms[]` 也统一用 `id`（旧字段名 `mail` 留在 `compat.rs` 过渡兼容至 2027-03-01）；本机 `at` 失败时退出码非 0，`--json` 按规范把结构化码与明细（`ran`/`machine`/`dir`/`code`/`output`）放在 `data.*`（顶层过渡字段集中在 `compat.rs` 留到 2027-03-01 后删）。
- `Mail::to_full_json()` 只喂给 `op: "mail"` 与 `aigit upstream mail show <号> --json`；`Mail::to_summary_json()` 喂给 `aigit upstream mail ls` 与 `status`（缺 `meta` 或无 `mail.db` 时 `mail show` 与 `mail ls` 均输出 `"mail_box": null`）；信箱状态展示统一走 `kit::tell::MailState::label`，清除信件警报只在 `MailBox::dismiss` 一处判断。CLI 解析改用 `Cli::try_parse()`，带 `--json` 时参数错也输出规范 `usage` JSON。

**服务器状态接入 `aigit status`。** 服务器运行 `aigit upstream install --server` 设 `aigit-upstream.role = server` 并只登记 `aigit.status`（已配 `remote` 或 `landHere false`/客户端钩子时拒绝）。`aigit upstream status --json` 严格只读打开已有库，顶层输出 `role`、`installed`、`machines`、`queue`（经 `id::list_active_requests` 发一次 `op:"queue"` 带 `request_prefix: "up/"`，按请求号解析出的机器分组输出未结束排队请求，含已 `machine forget` 注销的机器：每项带 `machine` 与 `registered` 布尔值，目标提取复用 `LocalAsk::target_of`）、摘要 `mail` 与 `mail_counts`（各状态封数，经 `mail_state` 覆盖索引只读汇总）；服务器侧三种信件警报（`mail:<failed|aborted|dir_gone>:<号>`、`mail:stale:<号>`、`mail:unknown:<号>`）不再填 `dir`，改给 `machine` + `path` 并在正文写“机器 `<短号>` 的目录 `<path>`”，连同掉线机器、`duplicate_machine`、`apart`、`lands_here_disabled` 与 `role_conflict` 一并进入 `alarms`。服务器角色下的文本输出省略客户端专属行，展示每台机器一行（短号、site、多久前同步、常驻/按需、在线/掉线）、队列里各机未结束请求（已注销机器标 `（已注销）`，每项含条目号、落地/撤回/退回、版本短号、状态、排了多久）和信箱各状态封数；`aigit status` 仍只汇总各插件 `alarms`/`held`，细节看 `aigit upstream status`；`aigit-web` 对 `alarms`/`mail`/`machines` 非空的插件不会因 `installed: false` 按 `Missing` 丢弃。

**本机服务与事件订阅。** 进程号直接写在已锁的 `upstream/daemon.lock`（只读 `status` 不建锁文件；Windows 无法跨进程读时回退读 `state.db`），日志在 `upstream/daemon.log`。全部事件正向白名单与唤醒判断集中在一处 `src/events.rs`（`SERVER_REWOUND_KINDS`、`SERVER_WATCH_KINDS`、`LOCAL_WATCH_KINDS`、`MAIN_MOVING_KINDS`，不认识的种类一律返回 `false`，删掉 `opened` 死分支，本机 `rejected` 与任意来源 `reverted` 均唤醒）：`install` 登记 `--on-event` 时按 `LOCAL_WATCH_KINDS` 写 `aigit.upstream.events` 订阅；`serve` 收到首次真实会话 `hello` 前经通道阻塞（不 50ms 轮询），`aigit events --wait 30` 带 `--kind`，`watch_mail` 先核对 `mail.db`/`mail.db-wal` 大小与修改时间变了才只读查库，退出时杀并回收 `aigit events` 子进程且 `join` 全部后台线程不留孤儿；客户端 `daemon/watch` 调 `aigit events --wait 30` 带 `--kind`，仅在超时、收到会动主干的事件（`main_advanced`/`reverted`）或陌生机器号时才读 `op:"main"`。连着时经 `ConfigWatch` 每秒核对配置文件戳，戳变才重读配置（空闲零 `git config` 子进程），断了退避重连最长 1 分钟；同一时间只做一个同步（`upstream/pass.lock`）。测试时设 `AIGIT_UPSTREAM_NO_DAEMON=1` 不自动拉起。

**命令。**

| 命令 | 做什么 |
|---|---|
| `aigit upstream` | 前台同步一次就退出；连不上报 `offline` |
| `aigit upstream start`、`stop` | 起、停本机服务 |
| `aigit upstream status` | 登记状态（`installed`）、本机服务在不在、两边主干、合并规则指纹（`merge_rules`、`upstream_merge_rules`）、警报（客户端含 `offline`、`protocol`、`config`、`sync`、`duplicate_machine`、`server_changed`、`mailbox_reset`、`machine_changed`、`merge_rules_mismatch`、`main_conflict`、`rewound`、`not_installed`、`cancel_late:…`、`send:<改动>`、`server_closed:<改动>`、`local_mail:<状态>:<号>`；服务器端含 `mail:<状态>:<号>`、`mail:stale:<号>`、`mail:unknown:<号>`、`machine_offline:<机器>`、`duplicate_machine:<机器>`、`apart:<机器>`、`client_apart:<机器>`）、在等请求（`requests`，含 `cancel_pending`/`canceling`/`denied`）、服务器各机未结束队列（`queue`）、未清未完信（`mail`）、信箱各状态封数（`mail_counts`）与服务器已接入机器（`machines`） |
| `aigit upstream reset` | 一次把本机 `main` 分支（去首尾空白，按 `git worktree list --porcelain -z` 跳过 bare/prunable 找工作树）与本机主干（`refs/aigit/main`）对齐到 `refs/aigit/upstream/main`（顺手清遗留 `seen` 引用）并清分叉警报 |
| `aigit upstream dismiss <kind>\|--all` | 清除一次性警报：`cancel_late:*`、`server_changed`、`mailbox_reset`、`machine_changed`、服务器 `duplicate_machine:<机器>` 和服务器异常/未知态信 `mail:<failed\|aborted\|dir_gone\|unknown>:<号>`（记 `dismissed` 保留审计、`status` 跳过）；状态型警报（含本机 `duplicate_machine`、服务器 `apart:<机器>`/`client_apart:<机器>`/`machine_offline:<机器>`、`local_mail:*`、`mail:stale:*`）与 `new`/`taken` 的信显式拒绝并说明原因 |
| `aigit upstream at <改动> [--stdin] -- <参数…>` | 在服务器上给改动所在的目录放一条 aigit 命令（`--stdin` 透传标准输入；本机失败退出非 0 且按规范给 `error`/`message`） |
| `aigit upstream mail show <号> \| ls` | 在服务器上只读查单封信完整载荷/终态（`show`）或按条件列出信箱摘要（`ls`） |
| `aigit upstream machine ls \| forget <前缀>` | 在服务器上只读列出已接入机器（按需模式标 `[按需]` 不报掉线），或注销退役/重建的旧机器（清理 `machines`/`machine_old_sites`/`sessions`/`apart`/`duplicate_machine`，把未完信标成 `aborted`，并删除 `refs/aigit/upstream/` 下以该机器号为键的全部引用） |
| `aigit upstream install [--server]`、`uninstall` | 按单一清单装卸：客户端自动选 `origin`/唯一远端并做只读 `info` 探针连通预检（旧服退回空机器 `hello`）、写配置并登记 `pre-land`/`on-event`（带 `--events`）/`status`、检出已分叉（落地说明行统一走 `kit::git::trailers`，与内核末段/区分大小写/`"键: "` 规则一致，`git log` 失败报错）记 `main_conflict`；支持 `client`/`server` 直接换角色；`uninstall` 撤回全部配置与自动写入的 `remote` |
| `aigit-upstream serve <仓库>` | 服务器那一端，由 ssh 叫起 |

**配置。**

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-upstream.role` | 不写 | 明确角色：`client` 或 `server`；只看配置推导，矛盾在各入口统一报 `role_conflict` |
| `aigit-upstream.remote` | 不写 | git 远端的名字；`install` 没配时自动选 `origin` 或唯一远端并记 `aigit-upstream.remoteAuto` |
| `aigit-upstream.interval` | 1 | 本机有事后攒几秒一起送（非法值报 `config` 错） |
| `aigit-upstream.ssh` | 不写（回退 `GIT_SSH_COMMAND` 再回退 `ssh`） | 连服务器的命令，与 git 推拉、`install` 探测共用同一取法（配了就覆盖 `GIT_SSH_COMMAND`，显式配 `"ssh"` 亦然） |
| `aigit-upstream.alarmAfter` | 300 | 连不上/掉线/信箱滞留超过这么多秒记警报（仅接受有限非负数，保持 `Duration` 不截断，非法值报 `config` 错） |

**测试。** `aigit-plus/aigit-upstream/tests/`，都是默认级：`flow.rs`、`offline_main.rs`、`mailbox.rs`、`mailbox_readonly_and_guards.rs`、`mailbox_session.rs`、`mailbox_exec.rs`、`daemon.rs`、`ssh.rs`、`pipe.rs`、`revert_and_rules.rs`、`state_machine.rs`、`close_and_dismiss.rs`、`land_here.rs`、`cancel_confirm.rs`、`cancel_unified.rs`、`stream_serve.rs`、`server_status.rs`、`role_and_server.rs`、`role_config_guards.rs`、`identity_and_sessions.rs`、`install_and_switch.rs`、`interface_align.rs`、`upformal3.rs`、`upformal4_fence.rs`、`upformal4_denial.rs`、`upformal5_retire.rs`、`retire_rules.rs`、`retire_edges.rs`、`wire_mailbox.rs`、`wire_session.rs`、`wire_handshake.rs`、`wire_mainline.rs`、`wire_events.rs`、`stateless_sync.rs`、`stateless_requests.rs`、`mainline_sync.rs`、`mainline_server.rs`。`sim/` 是模拟：服务器那一端（`Server::handle_in_session`）和几台机器的本机这一边（`Machine::pass`）在一个进程里，之间是假网络 `sim/net.rs`（含 `down/mail.rs` 的 `mail_before_exec`/`mail_after_exec` 崩溃故障点）。`sim/invariants.rs` 查 Lean 模型性质 (a)–(d)；`sim/scenario.rs` 随机操作已覆盖编辑、落地、同步、取消（`Cancel`）、关闭（`Close`）、撤回（`Revert`）、发信与断网崩溃。`sim/gaps.rs` 及 `sim/gaps/{base,identity,round3,round4,round4_extra}.rs` 覆盖 `gaps.md` 与历轮审查确定测试。随机场景默认级跑一个种子 30 步两台机器，全量级（`AIGIT_TEST_LONG=1`）12 个种子 60 步三台机器；出错时打印种子，`UPSTREAM_SIM_SEED=<种子>` 重放，`UPSTREAM_SIM_TRACE=1` 打印每一步。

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

单次 `Config::load` 读完配置并往下传后（2026-12-09，基线 `7574f3f6` 对比，空闲一轮 `aigit -C client upstream --json` 经 `git` 包装脚本计数）：总 `git` 进程 **50 → 12**（-76%）；`git config` 进程总数 **39 → 6**（客户端 `pass()` 自身由 **~30 → 2**，服务端 `serve` 由 6 → 2，其余 2 为 `aigit` 内核）。

`pre-land` 输入带上中心 `machine` 且本机取消改经 `denials`（`Denial::Canceled`）+ 本机长连接后（2026-12-09，调试版、经 `strace -f -e trace=execve` 计成功执行的 `aigit` 进程）：
- 一次本机取消（服务器已取消后客户端同步收尾 `aigit-upstream --json`）：一次取消额外派生的短命 `aigit request` 进程 **3 → 1**（仅剩 `pre-land(cancel)` 核对当前条目的 `op:"entry"`，省去 `cancel_local_entry` 另起进程与 `pre-land(cancel)` 的 `op:"main"`），整轮同步总 `aigit` 进程 **7 → 5**（余下为服务端/本机各 1 条 `request --stream` 与 2 条 `events`）。
- 一次 `pre-land(stage="land")`（`aigit queue run --json` 调钩子）：钩子内派生 `aigit request` 进程 **1 → 0**。

接入 `ConfigWatch` 按配置文件戳重读配置后（2026-12-09，调试版、经 `strace -f -tt -e trace=execve` 量空闲守护进程 60 秒稳态窗口 `[3s..63s]`）：总派生进程数（含启停）**148 → 31**（-79.1%），60 秒稳态窗口派生进程数 **127 → 17**（-86.6%），其中 `git config` 由 **114 → 0**（-100%），剩余仅为 30 秒周期的 `aigit events --wait 30`（4 次）与心跳核对。

`carries_rewound` 改用单次 `git cat-file --batch-check`（`Runner::existing_commits`）替代逐行 `git rev-parse` 后（2026-12-10，调试版，表内 1,000 行含 999 个已 GC 缺失提交 + 1 个真实退回提交，`tests/mainline_server.rs::rewound_tips_batch_check_handles_1000_rows_fast_and_keeps_gced_rows`）：单次批量查询 1,000 行耗时约 **38–43 ms**，整次干净 `main_in` 约 **114–144 ms**，拦下退回提交的 `main_in` 约 **77–112 ms**。

