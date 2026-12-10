# `aigit-upstream`：模型找出的缺口怎么定的

Lean 模型（`../../../formal/README.md` 的“设计要补的”第 1–9 条）找出多机同步设计没说清的九处。这一篇一条一条写：定了什么、为什么、还有什么风险。第 1–9 条均已同步进 `formal/AigitFormal/Upstream/`（5 组定理 (a)–(e) 及活性），模型又反过来找出第 14–16、18–20 条，也已按实现补齐（仅第 17 条等内核 `wdfixk` 落地）。

定的时候守几条：往下送的东西都能从服务器现在的状态重新拿到，事件只是提醒；本机少记状态，恢复只走“核对主干”这一条路；规则覆盖不到的显式拒绝、说明原因；能照 git 做就照 git 做。

测试在 `aigit-plus/aigit-upstream/tests/sim/gaps.rs`，用 `sim/` 的假网络，每条一个。

## 1. 信箱只跑一次

**定了：** 最多一次。
- 状态名两端与 `kit::tell` 统一用服务器那一套（`new`/`taken`/`done`/`failed`/`aborted`/`dir_gone`），以服务器 `mail.db` 为准；本机 `state.db:mail` 记发 `mail_take` 前落盘带口令的 `new` 行、领了在跑的 `taken` 行，以及尚未回报的结果，服务器确认 `mail_done` 即删。
- 客户端 `op:"mail"`、`mail_take`、`mail_done` 均带 `hello` 记下的 `mail_box`（不采信回答里的 `mail_box`），服务器这三项只认当前会话的机器（请求 `machine` 不符报 `machine_mismatch`，动别机信件按 `not_found` 回），信件号字段统一叫 `id`（旧字段 `mail` 留在 `compat.rs` 过渡兼容）。
- 本机核对目录存在后，先在 `state.db:mail` 落盘 `new` + 随机 `claim` 口令（`synchronous=FULL`）并调服务器 `mail_take` 原子记为 `taken`（扛住 `state.db` 丢失），再在目录里执行命令（与 `at` 共用一处执行：JSON `ok:false` 且退出码 0 时统一算 1，写进信箱的失败结果按 64 KiB 截断）；跑到一半本机服务被杀（或 `state.db` 丢失），下次不再跑，回报成中断：状态 `aborted`，说明“中断：……没有再跑”。
- 若 `mail_done` 回包丢失，下次同步扫描本机残留记录补发幂等 `mail_done` 自愈；服务器 `mail_done` 严格校验状态必属终态（`done`/`failed`/`aborted`/`dir_gone`），信箱缺失、标识不符或服务器已有信箱却带 `mail_box: null`/空串来时，三项信箱请求统一经同一函数回 `ok: false, error: "stale_mailbox"`（客户端三处走同一处理函数丢弃旧信箱待报记录并写日志）。两端按同一条件在 30 天后清理已结束的信。`aborted` 是上一版加的状态值，意思就是中断，不再改名（JSON 只加不改）。

**为什么：** aigit 的命令没法和“记下跑过了”做成一步。先跑后记，被杀在中间就跑两遍；信里是 `agent tell` 这类话，说两遍比少说一遍更打扰 agent。服务器 `mail.db` 同时带持久随机 `box_id`，客户端按 `(box_id, id)` 追踪待报结果，服务器重建信箱或换服务器不会吞新信。

**中断与滞留的信谁来管：**
- 本机还没回报给服务器的全部记录（与补报共用同一个 `unreported_mail` 查询：`failed`/`aborted`/`dir_gone`/`unknown` 写成出了问题，`new`/`taken`/`done` 写成等着回报，状态文字统一从 `MailState` 取）会直接出现在本机 `aigit upstream status` 的 `alarms`（`local_mail:<状态>:<号>`）；回报后留在服务器 `aigit upstream status`（登记 `install --server` 后进入服务器 `aigit status`，以及 `aigit-web`）的 `mail` 和顶层 `alarms` 里（`mail:aborted:<号>`）。
- 停在服务器信箱超过 `alarmAfter` 还是 `new`/`taken` 的信会报滞留警报 `mail:stale:<号>`；不认识的状态值报 `mail:unknown:<号>` 且可 `dismiss`（`alarms::CATALOG` 按 `MailState` 明确登记 `mail:<failed|aborted|dir_gone|unknown>:` 四种前缀，不再用宽前缀 `mail:` 把 `new`/`taken`/`done` 当成可清，`dismiss --help` 与报错格式共用同一处定义，实际信件状态由 `MailBox::dismiss` 核对）。
- `aigit-upstream` 本身不自动重跑中断的信，也不加 `mail retry`/`mail ack`（同号重跑会被服务器 `taken` 拒掉，且盲重跑旧请修违背只跑一次；清除警报已有 `dismiss`）：放信的插件通过 `aigit upstream mail show <号> --json` 查精确终态与 `dismissed`（区分被人清除的失败信与正常 `done`，`aigit-test` 已改用它并在前封未 `done` 时重发完整请修，但主干没有新一轮测试触发前仍不会主动补发）；人看到警报，也可以自己在那个目录里补跑。

**风险：** 没中断的信跑一次，`aborted` 的信最多跑一次（可能 0 次或 1 次）且留在警报里；若机器彻底离线、换了机器号或一直没有新一轮触发，需人看 `mail:stale`/`mail:aborted` 警报处理。

## 2. 请求号定死与无状态对账（含 `formal/README.md` 第 15、16 条）

**定了：** 客户端不再维护 `requests`/`superseded` 状态表，也不全表扫 `queue(all=true)`；每轮同步直接对比本机内核活跃队列与服务器内核现状，只凭精确 `request_id` 认条目：

- 每条排队请求（落地、撤回、退回主干）按“机器号、本机条目号、种类、目标”定死为 `up/<机器号>/<本机号>/<种类>/<目标>`（`kind` 为 `land`/`revert`/`rollback`；旧格式 `up/<机器号>/<号>/<版本>`、`up/rev/…`、`up/rb/…` 解析集中在 `compat/requests.rs`，2027-03-01 后可删）。内核 `asked` 表永久记住每个 `request_id` 对应哪条排队记录（含合并进同一条的多机请求），并经 `op:"queue"(request_prefix)`（只列未结束且未撤回的请求）与 `op:"entry"`/`enqueue`/`revert`/迟到 `cancel` 统一返回含 `live`/`withdrawn`/`replaced` 的完整条目回答。
- 每轮对账：读本机活跃队列（`op:"queue", all:false`）和经全仓唯一函数发一次 `op:"queue"(request_prefix:"up/")` 并按本机过滤的服务器活跃列表（服务器 `status` 共用同一函数且不过滤、按机器分组并标出已注销机器）。服务器已有该 `request_id` 且未结束就不再排；本机 `denials` 已有记录的也不再送（阶段 B、`pre-land`、取消与 `status` 共用 `State::denial_for` 一处判定，本机表只查现行请求号）；不在活跃列表里的用 `op:"entry"(request_id)` 查终态，查不到（从未到达或被丢包）就安全重发（退回主干始终带本机 `upto`，服务器主干已变则以 `upto_stale` 拒收，旧服回带 `data.upto` 的 `main_moved` 在 `compat/requests.rs` 归一化；同一改动本机多条待发落地只发最新一版）。服务器每次 `hello` 为该机生成全新随机 128 位会话号（`server.db:sessions.session_id`，取代顺序计数器），并用每机阻塞写锁 `sessions/<机器>.write.lock` 串行化同机写操作与 `hello` 换会话，`server.db` 丢失重建或 `machine forget` 后旧连接也不会撞号，晚到的写一律以 `stale_session` 拒绝（升级时旧连接一律算过期重连）。
- 不论 `state.db` 丢失还是应答丢包，同一本机条目算出的 `request_id` 永远不变，重发幂等不排两次，也不再需要 7 处手写目标比对。

**为什么：** 过去 `state.db` 另存一份 11 态影子表，任何失步都要靠补丁兜底；改为两边内核直接对账加按前缀列队列，既消除了全表扫描，又天然免疫删库与丢包。

**风险：** 若旧 `serve` 在新 `hello` 前已派生写操作并滞后到达，服务器按 `stale_session` 拦截；旧请求若已被服务器上更新版本顶替，`op:"entry"` 返回 `replaced: true`，本机不会拿旧号误杀新版。

## 3. 本机原位换版本

**定了：** 请求号带上版本：`up/<机器号>/<本机号>/land/<版本>`。本机原位换了新版本（号不变、版本变了）时，旧请求号在服务器活跃列表里已没有对应的本机条目，对账时直接带 `if_request: <旧号>` 取消旧请求，再按新请求号发出新版。

**为什么：** 内核同号、内容不同的请求报 `request_reused`；用定死请求号后，原位换版与普通取消完全合为同一条“服务器有而本机无则条件取消”规则，不需要单独维护 `superseded` 表。

## 4. 本机取消与统一作废（含 `formal/README.md` 第 19、20、24–26 条）

**定了：** 一条统一规则管住所有本地作废（取消、拒绝、清掉 `want_cancel`）：**本机作废一个请求号之前，一律经 `up/requests/mod.rs::retire_request` 先向服务器发 `op:"cancel" {if_request: <请求号>}`（不分送出过没有，未排过也会被服务器内核永久记进 `withdrawn_requests`；现行号未排过时 `compat` 对旧格式请求号同样发 `cancel {if_request}`）**：
- 服务器答已撤回或已结束（未落地）：在一笔 SQLite 事务（`State::record_settled`）里删 `want_cancel` 并写 `denials`，随后同步路径经本机长连接发 `cancel` 或 `retry` 收尾；
- 服务器连不上、出错或答 `cancel_pending`：什么都不作废，这一轮仍留在等待，下轮再来；
- 服务器答已在落地或已落地（`TooLate`）：不在本机作废，按已落地路径跟主干（阶段 C 已追平主干且服务器已撤回 `live == false`，或旧服退回提交缺 `Aigit-Rollback-Upto` 经 `compat` 兜底时，允许照结果收尾本机条目）。

由此 **`denials` 的意思固定为“服务器已经了结，本机照这个收尾”**（所有消费方按此成立）：
- `pre-land` 两个阶段都直接从内核输入读 `machine`（旧内核缺省时在 `compat` 回退读 `op:"main"`，读失败均答 `deny` 带 `infra: true`）。`stage: "land"` 全程只读、不写库、不连网：查 `denials` 为 `Rejected(reason)` 答拒绝，为 `Canceled` 答等待（理由写“服务器已取消，等本机收尾”，`status` 报 `canceling` / “正在取消”），有 `want_cancel` 答等待确认取消，否则答“还要等”带 `auto: true` 与 `ask_cancel: true`（仅删掉 `remote` 且仍设 `aigit.landHere false` 时不带 `auto`）。
- `stage: "cancel"` 先验本机队列版本未变（不符拒绝防误杀新版），再只读查 `denials`（命中即放行，不碰 `pass.lock`、不连服务器）；未命中时按 `pass.lock -> state.db -> RPC` 锁序先非阻塞 `try_lock(pass.lock)`：
  - 抢不到锁：开库记 `want_cancel`（`synchronous=FULL`）立刻答 `Pending`（`cancel_pending`），打破与 `aigit-work.lock` 的死锁；
  - 抢到锁后只开一条读写连接（`Machine::from_git`），复查 `denials`，携 15 秒总 `deadline` 握手并调同一个 `retire_request`：服务器了结即落盘 `Denial::Canceled` 并放行；`landing`/`landed` 答 `cancel_refused`（异步重连记 `cancel_late:<请求号>`）；仅断网/超时（`offline`）记 `want_cancel` 答 `cancel_pending`；其余错误（`server_changed`、`duplicate_machine`、`protocol`、本机中心错）一律答 `deny` 带 `infra: true`。
- **换服务器与升级迁移**：换服务器（`server_changed`）时旧服务器上了结的不算数，把 `denials(kind='canceled')` 变回 `want_cancel`（不丢用户取消意图）、删掉 `rejected`（下轮在新服务器重新判并了结）；换机器号（`machine_changed`）请求号整个换掉，照旧清空两表。旧版升级首次开库时按同一函数处理一次未核实的 `denials`（只读打开未迁移库也不采信旧 `denials`）。
- **`cancel_late:<请求号>` 警报**：`clear_reverted_cancel_late` 用 `parse_request_id` 认齐落地、撤回、退回主干三种请求，服务器条目未落地即结束、不再 `live` 或被撤回改动已重新落回主干时自动清掉，也可手工 `aigit upstream dismiss`。
- **卸载与去掉远端**：`aigit upstream uninstall`、原地切换角色或删掉 `aigit-upstream.remote` 不会自动去取消服务器上还在排的请求；这些请求在服务器的 `aigit upstream status`（以及服务器 `aigit status`）的 `queue` 里看得到（注销机器标 `已注销`），需要由人在服务器上执行 `aigit queue cancel <号>` 取消。

**为什么：** 凡作废必先在服务器记下撤回，挡住 `serve` 被杀后残留子进程的孤儿写；单笔事务消除“删了 `want_cancel` 却没写 `denials`”的崩溃窗口；条件取消按请求方单方撤回，既不让 A 撤掉 B 的共享条目，也不让 B 卡死 A。

**风险：** 每次作废增加一次 `cancel {if_request}` 往返（作废本身很少，断网时留待下轮）；断网期间服务器已在落或已落的，重连对账认出并记 `cancel_late:<请求号>`；卸载或移除远端前若有在途请求，需先在服务器确认或手工取消。

## 5. 结果存在哪（含 `formal/README.md` 第 18 条）

**定了：** 不再在 `state.db` 保存每条请求的状态行；服务器内核的 `queue`/`asked`/`withdrawn_requests` 就是事实依据，`state.db` 只留两张极小的交接表：`want_cancel(request_id)`（断网/并发取消交接）与 `denials(request_id, kind, reason)`（服务器已经了结后交接给本机收尾，语义与写入规则见第 4 条）。阶段 B 处理 `enqueue`/`revert` 返回的 `Queued` 回答与 `outcome.rs::ServerEntryOutcome::from_entry` 用同一判断（含 `withdrawn`/`replaced` 当轮收尾、不记 `enqueued`）；阶段 C 经 `outcome.rs::settle_action` 与 `retire_request` 统一收尾：

- 服务器已落：内核 `enqueue`/`revert`/迟到 `cancel` 与 `op:"entry"` 统一返回含 `live` 的完整条目（旧内核缺 `live` 在 `compat` 补查一次 `op:"entry"`，不再默认 `live = true`）。先跟上主干：落地、撤回和带 `Aigit-Rollback-Upto` 的退回主干均由本机内核在核对主干时直接记成 `landed`；若本机条仍停在 `waiting`，三种请求统一按回答里的 `live` 收尾——`live == false`（已撤回或退回）经 `retire_request` 写 `denials` 并 `op:"retry"`（旧服退回提交缺 `Aigit-Rollback-Upto` 时的兼容兜底留在 `compat/requests.rs`）；`live == true` 但本机主干分叉跟不上，留在 `waiting` 并在 `aigit upstream status` 说明 `aigit upstream reset` 解法。
- 服务器 `noop` / `canceled` / `withdrawn` / `replaced` / 内容拒绝：均经 `retire_request` 确认服务器已了结后单笔事务写 `denials` 并经本机长连接发 `cancel` 或 `retry` 收尾；服务器环境故障（`detail.infra`）、`busy`、`stale_session`、断流不写 `denials`，留待下轮重试。

**为什么：** 删掉影子状态后，`state.db` 丢了也不需要专门的重建恢复状态机——下一轮同步直接对照两边内核即可恢复全部认知。

**风险：** 服务器有了终态、本机服务尚未跑下一轮同步前，内核重问 `pre-land` 仍答还要等，等到下一次同步即收尾。

## 6. 版本、关闭与事件书签

**定了：** 删掉 `state.db` 里的 `sent`/`imported` 缓存表；每轮同步直接经两边 `latest(open=true)` 按提交号比对开放改动并双向补发/补导/补关（关闭带 `unless_queued: true` 由内核自查排队，不再按事件序号过滤该发什么、该导什么）。`state.db` 记的服务器事件序号只当“从哪开始等新事件”的书签。`hello` 仍核对 `server_machine`、`mail_box` 和 `last_event`：服务器标识变了报 `server_changed` 并清旧交接缓存；仅信箱标识变了报 `mailbox_reset`；书签大于 `last_event` 时重置。

**为什么：** 事件序号只管唤醒、不管数据对账，服务器从备份恢复导致事件序号倒退时，只要提交号不同照样导入，不会再漏版本。

**风险：** 每次同步双方各查一次当前开放改动的 `latest(open=true)`，开销随当前未关闭改动数走，不随历史已关闭改动数增长。

## 7. 本机不落地靠什么

**定了：** 内核硬开关为主，加上服务器拒收兜底：

- 本机内核开关：`aigit upstream install` 先按 git 规则选远端、核对 `remote.<名>.url` 并做一次只读 `info` 探针往返确认连得上（旧服退回空机器 `hello`），再按统一清单写 `aigit.landHere false` 与 `aigit.landingsFrom = refs/aigit/upstream/main`（均 `--replace-all` 并复核生效配置，防 `--worktree` 覆盖假成功；两项配置含义见 `../../core/main-branch.md` 的“这个中心跟着别的中心”）、`aigit-upstream.role = client` 并登记 `aigit.preLand`、`aigit.onEvent`、`aigit.status`；`uninstall` 按同一清单停服务、撤登记、清 `role`、拿掉 `aigit.landHere`/`aigit.landingsFrom` 及自动写入的 `remote`。`install --server` 支持从客户端直接切换（手工配置的 `remote` 仍报 `role_conflict`）；`Server::open` 与入口角色把关统一校验服务器 `lands == true`。旧客户端下次同步时在生效配置未写这两项时自动补齐（过渡兼容集中在 `compat.rs::ensure_land_here_compat`，2027-03-01 后可删）。
- `aigit.preLand` 仍保留登记：内核在 `aigit.landHere false` 下把 `allow` 转成等待（见 `../../core/main-branch.md`），所以仍需 `aigit-upstream` 回答 `pending` + `auto: true` + `ask_cancel: true` 来让 `aigit land` 自动收尾退出 0、接管取消与换版确认（第 4 条）、记下撤回发起人 `who`、拉起常驻服务，并把服务器拒绝原因原样转给本机队列；不再要求它必须排在 `aigit.preLand` 最后。
- `not_installed` 警报仅在客户端角色检查，核对全部必需项：`aigit.landHere false`、`aigit.landingsFrom`、`aigit.preLand`、`aigit.onEvent`、`aigit.status`（断网也查，不拒绝同步）；配置矛盾时在 `status` 报 `role_conflict`/`lands_here_disabled`。
- 服务器兜底：若有人手工把 `aigit.landHere` 改回 `true` 让本机自己落了地，该提交随本机主干送上去时，服务器 `main_in` 仍以 `landing_outside` 拒收（第 8 条）。

**为什么：** 过去只能靠把 `aigit-upstream` 放在 `aigit.preLand` 最后来拦落地，换顺序或漏装就会悄悄落到本地主干；接上内核 `aigit.landHere false` 后，本机不推进主干成了内核硬保证。

**风险：** 若用户手工把 `aigit.landHere` 改回 `true` 导致本机自己落了地，本机主干和服务器分开，仍会触发 `not_installed` 与服务器 `landing_outside` 拒收，需按第 8 条处理。

## 8. 本机 `main` 分支上的提交服务器并不进去

**定了：** 报警并停下，不自动处理。

- 和服务器主干冲突：`main_in` 回答 `conflict`（含冲突文件）、`landing_outside` 或 `unrelated`，服务器与客户端共用 `reaction::classify` 分叉错码清单，服务器端统一记 `apart:<机器>`，本机记唯一一格分叉警报 `main_conflict`（客户端分叉警报只有 `rewound`/`main_conflict` 两个名字、同一时间最多一条，接上已分叉仓库的 `install` 也记 `main_conflict`，不再写 `apart`，读写只经 `State` 三函数，仅在本机主干成为服务器主干祖先或 `reset` 时清除；服务器仍汇总到 `apart:<机器>` / `client_apart:<机器>`），说明里有文件和解法（解决后提交，下次同步会接过去）。本机主干照旧，不再跟服务器。人在本机检出 `main` 的目录里 `git merge refs/aigit/upstream/main`，解决后提交；这个合并提交带着服务器主干上的真落地说明行，靠客户端的 `aigit.landingsFrom = refs/aigit/upstream/main` 配置担保（见 `../../core/main-branch.md` 的“这个中心跟着别的中心”），同步前本机 `take_in` 即可收进本机主干；若因本轮刚拉回更新或混有手写假说明行仍停在分支上，下一次同步时 `up::main` 的 `take_resolved_merge` 先核对 `aigit.landingsFrom` 已指向 `refs/aigit/upstream/main`（未配好报 `config`），再调本机 `advance` 让本机主干前进，随后送上服务器由服务器做合并提交（第一父提交是服务器主干）并进主干；若本机 `advance` 拒绝（比如分支上还混着手写假说明行），与 `follow_main` 共用 `mainline::handle_local_advance_error` 按 `reaction::classify` 记对应警报（分叉记 `main_conflict`/`rewound`，其余记同名或 `sync` 警报，瞬时错下轮重试）。
- 带着落地说明行（`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`、`Aigit-Rollback-Upto`）：落地只该由服务器的队列产生。本机 `main` 分支上手写的说明行会先被本机 `take_in`（内核 `advance`，`landings: false`）当场拒收，本机主干不动、`mirror` 记 `state: "apart"` / `reason: "landing_outside"`，`aigit-upstream` 不会把它送上服务器；若分支上既有服务器主干真落地又有手写假说明行，`aigit.landingsFrom` 也只担保服务器主干能到的提交，照样拒收假的那条并记 `main_conflict`。服务器的 `main_in` 同样经内核 `advance`（不带 `landings`）兜底拦截（如有人关掉 `aigit.landHere` 在本机自己落了地）。人要改掉提交说明（`git commit --amend`、`git rebase`）再提交；是本机中心自己落的地，先 `aigit upstream install`，再运行 `aigit upstream reset` 对齐服务器主干，重新请求落地。

**风险：** 内核已改为只把中心里确实存在的 `(change, version)` 认作落地，且客户端 `install` 已启用 `aigit.landHere false` 从根源杜绝本机中心自己落地。仅当用户手工改回 `aigit.landHere true` 或在本机 `main` 分支手写本机已有版本的落地说明行时，本机才会误认落地并被服务器 `main_in` 以 `landing_outside` 拒收，直到人按上面步骤处理。

## 9. 服务器主干被 git 退回

**定了：** 报警并停下。两道防线：
- 本机只记一个引用 `refs/aigit/upstream/main`（见过的最新服务器主干；旧版遗留 `refs/aigit/upstream/seen` 升级时自动清掉），`main_in` 成功后立刻落盘。每次 `fetch_main` 先拉取服务器对象而不覆盖旧 `UPSTREAM_MAIN`：若新服务器主干不包含旧 `UPSTREAM_MAIN` 且本机主干经 `git merge-base --all`（覆盖 criss-cross 多父合并，git 出错直接往上报不吞成 `false`）仍带着被退掉的提交，先落盘 `rewound` 警报（`synchronous=FULL`），再推进 `UPSTREAM_MAIN`；`up::main` 只要见到 `rewound` 警报且本机主干还未对齐到服务器主干，就拒绝再送 `main_in`（对应 `formal/README.md` 第 14 条，覆盖连续退回两次或手工 `reset` 后再退回）。本机不带着被退掉的提交时直接接受退回后的主干。人直接运行 `aigit upstream reset` 一次把本机 `main` 分支与本机主干对齐到 `refs/aigit/upstream/main` 并清警报，之后接着同步。
- 服务器也在 `upstream/server.db` 记着历次被 git 退回掉的旧主干 tip（由 `main_advanced(rewritten=true)` 正向事件与上次 `main_in` 位置维护；内核 `dropped` 表只记带落地说明行的落地提交，不记经 `main_in` 并入的普通 git 提交，因此仍需保留 `rewound_tips`）：即使某台机器把提交推上去、回答丢了、还没拉回就被服务器退回（本机从未见过），下次 `main_in` 再送回去时服务器同样拒收并回答 `rewound`，本机记 `rewound` 警报。
  - 对象被 `git gc` 回收不卡死且查询不随表长起进程：`carries_rewound` 用单次 `git cat-file --batch-check`（`Runner::existing_commits`）批量检查全表存在性，查不到某个退回尖端对象时跳过且不删记录，不对其跑 `merge-base`；客户端推上来带着该尖端的提交时对象随 `push` 回来，下次批量查重新找到后照样按 `rewound` 拦住。`LAST_MAIN` 仅在 `main_in` 成功时写入，只作 `sync_rewound` 额外兜底（正常情形以内核 `main_advanced` 事件为准）。
  - 内核库重建不失明与防截断：`main_in` 调 `op:"main"` 非 `ok` 直接回 `aigit`（不退回去用 `git rev-parse`）；`sync_rewound` 见 `last_event < rewound_seq` 时游标归零重扫，读 `events` 失败回 `aigit`（一时的，下轮再来），扫到页数上限仍未追平 `last_event` 时落盘进度并回 `busy`（没追上之前不并入，下轮接着扫）。

**为什么：** 不这样，本机会把带着的那些提交当成“本机 `main` 分支上的提交”送回去，服务器主干在它们的第一父提交线上，直接前进，退回就被悄悄撤销了。

**风险：** 本机在退掉的提交上又用 git 做了提交，`reset` 会把它们也去掉；要留着，先在别的分支上留一份，退回之后再拣回来。
