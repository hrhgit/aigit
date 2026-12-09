# `aigit-upstream`：模型找出的缺口怎么定的

Lean 模型（`../../../formal/README.md` 的“设计要补的”第 1–9 条）找出多机同步设计没说清的九处。这一篇一条一条写：定了什么、为什么、还有什么风险。第 1–9 条均已同步进 `formal/AigitFormal/Upstream/`（5 组定理 (a)–(e) 及活性），模型又反过来找出第 14–16、18–20 条，也已按实现补齐（仅第 17 条等内核 `wdfixk` 落地）。

定的时候守几条：往下送的东西都能从服务器现在的状态重新拿到，事件只是提醒；本机少记状态，恢复只走“核对主干”这一条路；规则覆盖不到的显式拒绝、说明原因；能照 git 做就照 git 做。

测试在 `aigit-plus/aigit-upstream/tests/sim/gaps.rs`，用 `sim/` 的假网络，每条一个。

## 1. 信箱只跑一次

**定了：** 最多一次。状态名两端与 `kit::tell` 统一用服务器那一套（`new`/`taken`/`done`/`failed`/`aborted`/`dir_gone`），以服务器 `mail.db` 为准；本机 `state.db:mail` 只记自己领了在跑（带口令的 `taken`）或尚未回报的结果，服务器确认 `mail_done` 即删。本机核对目录存在后，先在 `state.db:mail` 落盘随机 `claim` 口令（`synchronous=FULL`）并调服务器 `mail_take` 原子记为 `taken`（扛住 `state.db` 丢失），再执行命令（输出 JSON 对象带布尔 `ok` 时按 `ok` 判成败，否则按退出码）；跑到一半本机服务被杀（或 `state.db` 丢失），下次不再跑，回报成中断：状态 `aborted`，说明“中断：……没有再跑”。若 `mail_done` 回包丢失，下次同步扫描本机残留记录补发幂等 `mail_done` 自愈；服务器 `mail_done` 严格校验状态必属终态（`done`/`failed`/`aborted`/`dir_gone`），信箱不符统一回 `ok: false, error: "stale_mailbox"`（客户端丢弃旧信箱待报记录并写日志）。两端按同一规则在 30 天后清理已结束的信。`aborted` 是上一版加的状态值，意思就是中断，不再改名（JSON 只加不改）。

**为什么：** aigit 的命令没法和“记下跑过了”做成一步。先跑后记，被杀在中间就跑两遍；信里是 `agent tell` 这类话，说两遍比少说一遍更打扰 agent。服务器 `mail.db` 同时带持久随机 `box_id`，客户端按 `(box_id, id)` 追踪待报结果，服务器重建信箱或换服务器不会吞新信。

**中断与滞留的信谁来管：** 本机还没回报给服务器的记录会直接出现在本机 `aigit upstream status` 的 `alarms`（`local_mail:<状态>:<号>`）；回报后留在服务器 `aigit upstream status`（登记 `install --server` 后进入服务器 `aigit status`，以及 `aigit-web`）的 `mail` 和顶层 `alarms` 里（`mail:aborted:<号>`）；停在服务器信箱超过 `alarmAfter` 还是 `new`/`taken` 的信会报滞留警报 `mail:stale:<号>`；不认识的状态值报 `mail:unknown:<号>` 且可 `dismiss`。`aigit-upstream` 本身不自动重跑中断的信，也不加 `mail retry`/`mail ack`（同号重跑会被服务器 `taken` 拒掉，且盲重跑旧请修违背只跑一次；清除警报已有 `dismiss`）：放信的插件通过 `aigit upstream mail show <号> --json` 查精确终态与 `dismissed`（区分被人清除的失败信与正常 `done`，`aigit-test` 已改用它并在前封未 `done` 时重发完整请修，但主干没有新一轮测试触发前仍不会主动补发）；人看到警报，也可以自己在那个目录里补跑。

**风险：** 没中断的信跑一次，`aborted` 的信最多跑一次（可能 0 次或 1 次）且留在警报里；若机器彻底离线、换了机器号或一直没有新一轮触发，需人看 `mail:stale`/`mail:aborted` 警报处理。

## 2. 请求号只留 7 天（含 `formal/README.md` 第 15、16 条）

**定了：** 认服务器上的请求一律只认内核排队记录持久保存的精确 `request_id`（不过期，不依赖 7 天幂等缓存），不再按“版本 + 是否送过”或裸 `reverts`/`to` 猜测：

- 每条请求带唯一请求号：普通落地 `up/<机器号>/<本机队列号>/<版本>`，单次撤回 `up/rev/<机器号>/<本机队列号>/<落地>`，退回主干 `up/rb/<机器号>/<本机队列号>/<目标>`。内核在 `queue` 表原样保存 `request_id`（原位顶替时换成新请求的号）并在 `entry`/`queue`/`show["queue"]` 返回；服务器插件不再在 `upstream/server.db` 重复记一份。
- 送请求前：普通落地先问服务器 `show`——这一版已落且未撤回就直接记收尾并刷新主干；否则核对 `show["queue"]["request_id"]`（`show["queue"]` 不包含撤回请求），只要 `show["queue"]` 已被别的请求覆盖（无论本机行是 `new` 还是 `sending`，覆盖 `formal/README.md` 第 16 条），一律回退查 `queue(all=true)` 按精确 `request_id` 找。单次撤回和退回主干直接按 `queue(all=true)` 找精确 `request_id`（退回主干不论是否送过都带 `upto`，服务器主干不是它就报 `main_moved` 不转发）。
- 只要服务器上那条记录的 `request_id` 对得上，不论它是排着还是已结束、也不论本机 `state.db` 是 `sending` 还是丢写入回到了 `new`（`formal/README.md` 第 15 条），一律认下不再排一次；对不上的（例如同版本上一次被退回的旧记录、或他机请求）绝不误认。
- 本机同一改动有多条待发落地请求时只发最新一版；发之前先把 `new` 切到 `sending`（没改到行立刻停）并核对本机条目仍是 `waiting` 且目标一致。服务器为每台机器维护单调会话代数（每次 `hello` 递增），旧连接晚到的写一律以 `stale_session` 拒绝。

**为什么：** 内核的排队记录已持久存下 `request_id` 且同事务落盘，直接按精确请求号认最简洁可靠，彻底消除了按版本或目标猜测导致的同版本重提吞请求、跨机误杀和删库丢 `sending` 重排。普通落地平时只问一次 `show`，不随队列长短变；撤回、退回主干和极少数回退路径才查 `queue`。

**风险：** 如果旧请求已被服务器上更新的一版原位顶替，那条排队记录的 `request_id` 换成新请求的，旧请求被认作已顶替，本机不会拿旧请求去取消新版，也不会把新版结果张冠李戴。若旧 `serve` 在新 `hello` 前已派生出内核子进程 `aigit request` 并在短窗口内才落库，已取消的记录靠第 4 条保留宽限期补取消。

## 3. 本机原位换版本

**定了：** 请求号带上版本：`up/<机器号>/<本机队列的号>/<版本>`。本机原位换了新版本（号不变）时，是另一个请求；服务器上旧版本那一条取消掉，免得旧版还能落地。

**为什么：** 内核同号、内容不同的请求报 `request_reused`。服务器也支持原位换，就要知道它是哪台机器的哪个号，规则更多。

## 4. 本机取消（含 `formal/README.md` 第 19、20 条）

**定了：** 取消先问服务器，拿不到答复或抢不到锁就停在 `cancel_pending`；全部同步/异步/换版取消共用唯一函数 `find_and_cancel_on_server`，全部本机收尾共用 `canceling -> finish_canceling -> canceled`。

- `pre-land`（`stage: "land"`）答“还要等”时一律带 `auto: true` 与 `ask_cancel: true`（`../../plugins/pre-land.md`；仅在删掉 `remote` 仍有在途请求时只带 `ask_cancel: true` 不带 `auto`，需人工介入）；若 `state.db` 被删后内核重问（`attempt > 1`），缺失行直接按 `sending` 重建（`formal/README.md` 第 20 条），取消或原位换版时必查服务器。之后本机 `aigit queue cancel`、`aigit close` 或原位换版本时，内核按 `queue_holders` 以 `stage: "cancel"` 先问 `aigit-upstream`：
  - 请求从未送出（`new`）：在 `state.db` 原子改到 `canceling` 后立刻放行（不连网、不记 `superseded`，防止进程崩在内核提交前漏收尾）；已终结（`canceled`/`canceling`/`denied`/`told`/`noop`）也直接放行；已知落了（`settling`/`landed`）立刻拒绝（`cancel_refused`）；目标已与本机队列不符（并发原位换版）立刻拒绝不误杀新版。
  - 已经送出或可能送出（`sending`/`sent`/`cancel_pending`，或 `state.db` 丢过行）：按锁序 `pass.lock -> state.db -> CLI/RPC` 先非阻塞 `try_lock(pass.lock)`。抢不到锁立刻写 `cancel_pending` 答 `Pending` 打破死锁；抢到锁后复核版本、落盘 `cancel_pending`（`synchronous=FULL`），以 15 秒总 `deadline` 短连服务器做轻量 `hello` 并调 `find_and_cancel_on_server`（每次 `op:"cancel"` 生成唯一 `request_id` 避开 7 天缓存毒化）：
    - 取消成功（或确认没收到过且记 `superseded` 防在途延迟写）：写 `canceling` 放行；
    - 服务器已经在落（`landing`）或已落（`landed`）：答拒绝（`cancel_refused`），提示要撤回请在服务器上运行 `aigit revert`；
    - 同一版在服务器上合并进了别的机器的排队项（`SharedInLine`，`formal/README.md` 第 19 条）：答拒绝（`cancel_refused`），提示还有别的机器在排队；
    - 服务器侧 `pre-land` 拒绝/挂起取消：分别按 `Refused`（答拒绝恢复原态）与 `Pending`（留 `cancel_pending`）独立处置，不误报断网也不打挂同步；
    - **断网或连不上（含 15 秒总超时、协议/会话出错）**：答“还要等”（内核返回 `cancel_pending`，本机排队记录保持 `waiting`）。联网后下次同步由 `process_cancel_pending` 续做（遇 `landing` 保持 `cancel_pending` 不提前写假 `cancel_late`，本机已 `rejected`/`noop` 仍照常取消服务器条目，遇 `busy` 留待下轮重试）。
- **本机原位换版本**与同链他插件拒绝：同步时走同一 `find_and_cancel_on_server` 与 `superseded`（未命中且可能仍在途的保留 600 秒宽限期），晚了或合单记 `cancel_late`。
- **`cancel_late` 警报仍保留**：联网直接取消当场 `cancel_refused`，不再产生 `cancel_late`；但断网 `cancel_pending` 重连后服务器已落/合单、取消途中进程被杀后服务器已落、以及原位换版本旧版已落这三类异步晚取消仍需要 `cancel_late` 通知作者。主干上 `revert` 掉该落地后同步自动清掉，也可手动 `aigit upstream dismiss`。

**为什么：** 不等服务器确认就说“已取消”，作者会误以为没落；非阻塞 `try_lock(pass.lock)` 消除了与 `aigit-work.lock` 的 AB-BA 死锁，统一走 `find_and_cancel_on_server` 与 `canceling` 消除了同步/异步双轨互相踩踏。

**风险：** 联网取消增加一次到服务器的短连往返（全过程总预算上限 15 秒）；在内核 `op:"cancel"` 支持 `expected_request_id` 原子前置校验前，`entry` 查询与 `cancel` 之间仍存在极短的服务器并发换版 TOCTOU 窗口；断网期间服务器若已经落地，只能在重连同步时认出并报 `cancel_late`。

## 5. 结果存在哪（含 `formal/README.md` 第 18 条）

**定了：** 存在本机数据目录的 `upstream/state.db`，每个本机请求一行：状态、服务器上的号、服务器没落的原因。本机服务查到服务器的结果就写进去：落了先记 `settling`，跟上主干后本机条已落即转 `landed`，若本机主干已追上而本机条仍停在队列里，先核对拉回的服务器主干 `UPSTREAM_MAIN` 上该版是否仍落着（`formal/README.md` 第 18 条）——仍落着就留在 `settling`（并在 `aigit upstream status` 标明受阻原因与 `aigit upstream reset` 解法），已不在才判撤回/退回（退回主干类 `retry` 自然收尾，其余转 `denied` 给出明确原因并 `retry` 收尾）；`noop` 先跟主干再 `retry` 自然结成 `noop`；`canceled`（或被服务器原位顶替）进 `canceling`，由唯一入口 `finish_canceling` 核对本机版本未变且未结束再调本机 `queue cancel` 结成 `canceled`；`rejected` 写下原因并 `aigit queue retry`。落地前程序被问时不连网，照这一行答。

**为什么：** 内核答还要等的请求过一阵会自己重问（`aigit.reaskAfter`，默认 10 分钟），同时 `state.db` 丢失重建后首次同步也会直接查本机活跃队列把 `waiting` 项按 `sending` 补回来。重问时本机服务可能没在跑，所以结果不能只在它的内存里。这一行丢了（断电或删库）也不要紧：回到 `sent` 再按号问一次服务器；回到 `sending` 或 `new` 按第 2 条凭内核 `queue.request_id` 精确认下，不再排一次。

**风险：** 服务器有了结果、本机服务还没同步到时，重问照样答还要等，要等下一次同步。

## 6. 事件读到哪记在哪

**定了：** 读到本机、服务器的第几个事件，记在 `state.db`，记下要做的事和移位置在同一个事务里。它只是个记号：往下拿的东西（主干、别的机器的版本、信、请求的结果）都从服务器现在的状态重新拿，事件只说“该去看哪个改动了”。`state.db` 丢失重建后首次同步走 `bootstrap_open`：拉服务器仍开着的改动，同时核对本机中心里还开着的远端改动并把服务器已关闭的补关，不留假冲突。`hello` 带着服务器机器号 `server_machine`、信箱标识 `mail_box` 和 `last_event`：服务器标识变了就报 `server_changed` 并作废按旧服务器记的全部缓存重算；仅信箱标识变了就报 `mailbox_reset` 并按新信箱防重；位置比 `last_event` 还大时从 0 重读。

**为什么：** 放在内存里，每次本机服务起来都要从头读一遍服务器的全部事件；放在盘上，平时只读新的。

**风险：** 服务器从备份恢复后，一个改动新的一版在服务器上的“第几版”可能和本机已经拿到的那一版一样，本机按“第几版”判断新旧，会漏拿这一版，要等它再记一版。

## 7. 本机不落地靠什么

**定了：** 内核硬开关为主，加上服务器拒收兜底：

- 本机内核开关：`aigit upstream install` 校验已配 `aigit-upstream.remote`，先给本仓库设 `aigit.landHere false`（`--replace-all` 并复核生效配置，防 `--worktree` 覆盖假成功）与 `aigit-upstream.role = client`，再登记 `aigit.preLand`、`aigit.onEvent`、`aigit.status`；`uninstall` 先停服务、撤登记、清 `role`，最后再拿掉 `aigit.landHere`。`install --server` 设 `role = server` 并拒绝 `remote`/`landHere false`/客户端钩子；`Server::open`/`hello` 校验服务器 `lands == true`。2026-12-08 之前装过的旧客户端下次同步时仅在生效配置未写 `aigit.landHere` 时自动补设 `false`（过渡兼容集中在 `install.rs::ensure_land_here_compat`，2027-03-01 后可删）。
- `aigit.preLand` 仍保留登记：内核在 `aigit.landHere false` 下把 `allow` 转成 `by: "aigit.landHere"` 的等待（不带 `auto` 也不带 `ask_cancel`），所以仍需 `aigit-upstream` 回答 `pending` + `auto: true` + `ask_cancel: true` 来让 `aigit land` 自动收尾退出 0、接管取消与换版确认（第 4 条）、记下撤回发起人 `who`、拉起常驻服务，并把服务器拒绝原因原样转给本机队列；不再要求它必须排在 `aigit.preLand` 最后。
- `not_installed` 警报仅在客户端角色检查，核对全部必需项：`aigit.landHere false`、`aigit.preLand`、`aigit.onEvent`、`aigit.status`（断网也查，不拒绝同步）；配置矛盾时在 `status` 报 `role_conflict`/`lands_here_disabled`。
- 服务器兜底：若有人手工把 `aigit.landHere` 改回 `true` 让本机自己落了地，该提交随本机主干送上去时，服务器 `main_in` 仍以 `landing_outside` 拒收（第 8 条）。

**为什么：** 过去只能靠把 `aigit-upstream` 放在 `aigit.preLand` 最后来拦落地，换顺序或漏装就会悄悄落到本地主干；接上内核 `aigit.landHere false` 后，本机不推进主干成了内核硬保证。

**风险：** 若用户手工把 `aigit.landHere` 改回 `true` 导致本机自己落了地，本机主干和服务器分开，仍会触发 `not_installed` 与服务器 `landing_outside` 拒收，需按第 8 条处理。

## 8. 本机 `main` 分支上的提交服务器并不进去

**定了：** 报警并停下，不自动处理。

- 和服务器主干冲突：`main_in` 回答 `conflict` 和冲突的文件，本机记警报 `main_conflict`（客户端不再写 `apart`；服务器汇总到 `apart:<机器>` / `client_apart:<机器>`），说明里有文件和解法（解决后提交，下次同步会接过去）。本机主干照旧，不再跟服务器。人在本机检出 `main` 的目录里 `git merge refs/aigit/upstream/main`，解决后提交；这个合并提交带着服务器主干上的真落地说明行，同步前本机 `take_in` 不会直接收进本机主干，到下一次同步时 `up::main` 查到本机 `main` 分支头（`{"op":"main"}` 的 `mirror.at`）在本机主干之后且带着服务器主干的新提交，便以 `landings_from: "refs/aigit/upstream/main"` 担保调用本机 `advance` 让本机主干前进，再送上服务器由服务器做合并提交（第一父提交是服务器主干）并进主干；若本机 `advance` 拒绝（比如分支上还混着手写假说明行），原样把内核错误放进 `main_conflict` 警报、不重试。
- 带着落地说明行（`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`）：落地只该由服务器的队列产生。本机 `main` 分支上手写的说明行会先被本机 `take_in`（内核 `advance`，`landings: false`）当场拒收，本机主干不动、`mirror` 记 `state: "apart"` / `reason: "landing_outside"`，`aigit-upstream` 不会把它送上服务器；若分支上既有服务器主干真落地又有手写假说明行，上面 `landings_from` 也只担保服务器主干能到的提交，照样拒收假的那条并记 `main_conflict`。服务器的 `main_in` 同样经内核 `advance`（不带 `landings`）兜底拦截（如有人关掉 `aigit.landHere` 在本机自己落了地）。人要改掉提交说明（`git commit --amend`、`git rebase`）再提交；是本机中心自己落的地，先 `aigit upstream install`，再运行 `aigit upstream reset` 对齐服务器主干，重新请求落地。

**风险：** 内核已改为只把中心里确实存在的 `(change, version)` 认作落地，且客户端 `install` 已启用 `aigit.landHere false` 从根源杜绝本机中心自己落地。仅当用户手工改回 `aigit.landHere true` 或在本机 `main` 分支手写本机已有版本的落地说明行时，本机才会误认落地并被服务器 `main_in` 以 `landing_outside` 拒收，直到人按上面步骤处理。

## 9. 服务器主干被 git 退回

**定了：** 报警并停下。两道防线：
- 本机只记一个引用 `refs/aigit/upstream/main`（见过的最新服务器主干；旧版遗留 `refs/aigit/upstream/seen` 升级时自动清掉），`main_in` 成功后立刻落盘。每次 `fetch_main` 先拉取服务器对象而不覆盖旧 `UPSTREAM_MAIN`：若新服务器主干不包含旧 `UPSTREAM_MAIN` 且本机主干经 `git merge-base --all`（覆盖 criss-cross 多父合并，git 出错直接往上报不吞成 `false`）仍带着被退掉的提交，先落盘 `rewound` 警报（`synchronous=FULL`），再推进 `UPSTREAM_MAIN`；`up::main` 只要见到 `rewound` 警报且本机主干还未对齐到服务器主干，就拒绝再送 `main_in`（对应 `formal/README.md` 第 14 条，覆盖连续退回两次或手工 `reset` 后再退回）。本机不带着被退掉的提交时直接接受退回后的主干。人直接运行 `aigit upstream reset` 一次把本机 `main` 分支与本机主干对齐到 `refs/aigit/upstream/main` 并清警报，之后接着同步。
- 服务器也在 `upstream/server.db` 记着历次被 git 退回掉的旧主干 tip（由 `main_advanced(rewritten=true)` 正向事件与上次 `main_in` 位置维护；内核 `dropped` 表只记带落地说明行的落地提交，不记经 `main_in` 并入的普通 git 提交，因此仍需保留 `rewound_tips`）：即使某台机器把提交推上去、回答丢了、还没拉回就被服务器退回（本机从未见过），下次 `main_in` 再送回去时服务器同样拒收并回答 `rewound`，本机记 `rewound` 警报。

**为什么：** 不这样，本机会把带着的那些提交当成“本机 `main` 分支上的提交”送回去，服务器主干在它们的第一父提交线上，直接前进，退回就被悄悄撤销了。

**风险：** 本机在退掉的提交上又用 git 做了提交，`reset` 会把它们也去掉；要留着，先在别的分支上留一份，退回之后再拣回来。
