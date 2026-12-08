# 形式化模型

用 Lean 4（`leanprover/lean4:v4.36.0`，见 `lean-toolchain`）写的参考模型，不用 Mathlib。单独检查，不进 `cargo test`（要装 Lean）：

```
cd formal && ./check.sh
```

`check.sh` 先 `lake build`，再用 `Axioms.lean` 列出各条主要定理用到的公理，有 `sorryAx` 就失败，最后核对 `queue-v2-golden.jsonl` 和新队列模型 `QueueV2` 生成的一样。用到的公理只有 Lean 标准的 `propext`、`Classical.choice`、`Quot.sound`。`.lake/` 是构建产物，不进仓库。

## 旧版的（对的是旧版服务器）

从旧版的 `aformal` 原样搬来，对的是旧版服务器（`crates/aigit-server`，现在已经没有了），新内核不能直接用：

- `AigitFormal/Queue.lean`：旧队列的活性 `Queue.eventually_leaves`。按队列顺序验证；有待落地提交时队列不前进；环境超时放回队尾，次数有限；落地恢复连续失败到上限时通知负责人。
- `AigitFormal/Order.lean`：冲突时“谁迁就谁”的次序不成环（`Order.no_cycle`、`Order.someone_free`）。新内核没有这条次序，留着备用。
- `AigitFormal/Parallel.lean`：并行预先验证时，落地的一定是验过的那棵树（`Parallel.safe` 等）。等“一次验证多个候选”要做时再用。

## 多机同步（`AigitFormal/Upstream/`，对的是 `docs/plus/upstream/`）

照插件现在的做法和 `docs/plus/upstream/gaps.md` 定下的几条建模。模型里有服务器上的中心（主干、队列、退回的请求、每个改动最后一条请求、每台机器的信箱和报成中断的信）、任意多台机器（本机中心：主干、排队记录、下一个记录号；`aigit-upstream` 记在盘上的：拉回来的服务器主干、见过的服务器主干、信开始跑了、跑完了、中断了；内存里的：开始了还没跑的信、跑了还没记下的信）。

来往都是机器发起的一问一答（插件的 `link.call`；服务器推下来的只是提醒，不建）：服务器那边一步做完，回答可能丢。请求丢了就是这一步没走；回答丢了就是本机那一半不做（`sendEnq … false`），或者本来就是另一步（`pushMain` 之后要 `fetchMain` 才知道服务器主干）。git 推拉也是一问一答，读写的是服务器当时的状态。每一问都能重复任意次、和别的动作任意交错，本机服务在任意两步之间都可能被杀（`crash`）。每个动作都是全函数，对手任选动作序列。

| 文件 | 定理 | 意思 |
|---|---|---|
| `Landed.lean` | `landings_only_by_land` | (a) 只有服务器中心落地队首这一个动作会产生落地 |
| | `server_main_landings` | (a) 服务器主干上的落地提交都是服务器做的，本机中心自己落地时也一样：服务器不收（`landing_outside`，第 7、8 条） |
| | `landed_by_server` | (a) 本机中心不自己落地时，本机把请求记成已落地，服务器一定落过这一版 |
| | `local_main_landings` | (a) 同样前提下，本机主干上的落地提交都是服务器做的 |
| | `local_main_ff` | (b) 除了人照警报做的 `reset`，任何动作都不会从本机主干里拿掉提交，不限于可达状态 |
| `Mail.lean` | `mail_at_most_once` | (c) 任何可达状态里，每封信最多跑过一次，被杀多少次都一样 |
| | `mail_not_lost` | (c) 放进信箱的信，要么还在信箱里，要么在本机记成跑完，要么在服务器的警报里报成中断 |
| | `mail_aborted_started`、`mail_aborted_stays` | (c) 报成中断的信确实开始跑了、没记下跑完、现在没在跑；之后不管发生什么都不再跑 |
| | `mail_finished_ran` | (c) 记成跑完的信恰好跑过一次 |
| | `mail_settles` | (c) 从任何可达状态起，取信、跑、记下、回报这四步中间不被杀，这封信就离开信箱，并且跑完或报成中断 |
| `Request.lean` | `enqueued_once`、`lands_once` | (d) 不靠请求号：回答丢了重送、服务器早忘了号、本机服务被杀，每个本机请求最多进服务器队列一次、最多落地一次（第 2 条） |
| | `request_kept` | (d) 任何动作（包括杀掉本机服务）都不会让本机的请求消失或换改动、换版本 |
| | `request_reaches` | (d) 还没结果的请求送一次、收到回答，就成了已送到或已落地 |
| `Rewind.lean` | `no_push_dropped` | (e) 服务器主干被 git 退回任意多次，一台机器推主干时新加进服务器主干的提交，要么它从没记成见过，要么它最后一次拉回来的服务器主干里还有：见过、又见到被退掉的提交，它不会送回去（第 9 条） |
| `Counter.lean` | `rewind_undone_by_code_seen`、`rewind_kept` | 照插件现在的 `seen` 规则，退回被悄悄撤销；照第 9 条写的规则，同一串动作不会 |
| | `rewind_undone_if_unseen` | 推上去、回答丢了、还没拉回来就被退掉的提交，本机没见过，下次照样送回去 |
| | `local_landing_refused` | 本机中心自己落地，落地提交在本机主干上，服务器不收 |
| | `mail_aborted_not_run`、`mail_aborted_ran` | 记下开始后被杀，没跑和跑完了都报成中断，都不再跑 |
| | `queued_twice_after_db_loss` | `state.db` 丢了最后的写入、请求从 `sending` 回到 `new`，服务器上那条已经被退回时会再排一次 |

用到的前提（模型里照这样定，设计里有的照设计）：

- 本机中心自己不落地（`aigit-upstream` 是 `aigit.preLand` 的最后一个）；`Cfg.localLand` 打开时本机中心可以自己落地，`server_main_landings` 照样成立。
- 内核一个改动同时最多一条在排的请求（另有正在问、正在落的一条时，它回到队列前会被后面的新版顶替，`docs/core/merge.md` 的“一个改动一条在排的请求”）；模型里记录的版本不变（原位换版本是另一个请求，第 3 条）。
- 服务器交出去的东西交之前已经落盘，服务器崩溃等于停一会儿。请求号不建：什么时候忘都一样。
- `state.db` 写下的不丢（`Cfg.dbLoss` 打开时可以丢，见 `queued_twice_after_db_loss`）。
- 服务器主干可以被 git 退回到任意更早的地方（`rewind`）。`reset` 是人照 `rewound` 警报把本机主干退到拉回来的服务器主干，模型里同时把它记成见过（下一次同步会这样记）；两步之间服务器又退回的竞态不在模型里。
- 推主干送的是整个本机主干；服务器合并冲突就是这一步没走。

**改了的。** 旧模型用 `Cfg.atomicMail` 证“跑信和记号是一步时恰好一次”（`mail_exactly_once`、`mail_stays_once`、`mail_twice_without_atomic`），和实现的先记后跑不符，去掉了，换成 `Mail.lean` 的几条：保证最多一次、不无声地丢，不保证跑完。请求号表和 `Cfg.keepRids`（`run_rids_mono`、`queued_twice_if_ids_expire`）也去掉了：现在不靠请求号认。会丢、重复、乱序的消息袋换成一问一答：一条连接上的请求按次序处理，断了就重来，实现里没有能在网络里放很久的旧消息。

**没建的。** 第 4 条（本机取消）：取消在服务器上是让一条请求离开队列、不落地，在本机是让记录结束；落两次、凭空落地和请求怎样离开队列无关，加进来只是多一种和 `reject` 一样的动作。取消晚了以服务器主干为准，就是 `landed_by_server`。第 5 条（结果存在本机）：模型里本机的请求状态本来就在盘上，被杀不丢，证不出新东西；丢了最后写入的情形用 `Cfg.dbLoss` 建了，找出一处问题（下面第 15 条）。第 6 条（事件位置只当记号）：模型里不读事件，往下拿的东西都从服务器现在的状态拿，这就是第 6 条的前提。

## 新内核的队列（`AigitFormal/QueueV2/`，对的是 `crates/aigit-core/src/queue/` 与 `overdue.rs`）

照负责人定的新规则建模（内核已按此落地，验收 157–162）：

- `Model.lean`：一次问一个，按请求的先后取第一个排着的问。问的结果：还没问 hook 就离开队列、不算问了一次（冲突、没东西可落、被同一个改动更新的一版顶替、版本不见了，`Ans.drop`）；问过之后离开队列（落了、不放行、超时、出错）；主干动了就再问，到第 `MAX` 次（内核 `MAX_ATTEMPTS = 20`，每问一次算一次）退回；还要等的停下。内核兜底：停了 `R + 1` 格的放回排队重问（`Cfg.reask`，时长是参数）。报警按排队时间：每个请求记排上队以来过了几格（`age`），过了 `T` 格还在队列里就给它自己报警，只报一次（`T = 0` 不报）。每一步对手可以排进新请求、取消别的请求、从外面 `queue retry`、原位换版本，按请求的号（`E.id`）挑；换版本让请求回到排着，问的次数、排队时间和报警都不变。
- `Alarm.lean`：
  - `QueueV2.eventually_leaves`：报警开着（`0 < T`）时，不管 hook 怎么答、主干怎么动、来多少新请求、取消、重试、换版本多少次，有没有兜底，排着的请求在 `T` 步之内离开队列，或者它自己报了警。
  - `QueueV2.no_early_alarm`、`no_early_alarm_target`：报警的请求都排了至少 `T` 步；在 `T` 之前离开队列的请求从不报警。
  - `QueueV2.alarm_once`：每个请求最多报一次警。
- `Live.lean`：`QueueV2.leaves_unless_pending`。兜底开着时，对任意的 `P`，排着的请求在 `M P c q` 步之内离开队列，或者它自己或排在它前面的某个请求已经答了 `P` 次还要等。也就是队列只会被“还要等”拖住，每次最多拖 `R + 1` 格；换版本不让任何东西重来。`M` 是一个每步都降的量。
- `Counter.lean`：`QueueV2.stuck_without_reask`。没有兜底、也没人 retry 时，答一次还要等的请求永远留在队列里，之后 hook 都放行也没用；报警也关着时没人知道。`leaves_with_fallback`：同样的回答，开着兜底就重问、落地。
- `Trace.lean`、`Golden.lean`、`queue-v2-golden.jsonl`：给 `QueueV2` 带上结果记录，证明带记录的一步就是 `QueueV2.world` 的一步（`stepL_world`，不带别的前提：对手按号挑请求，和内核一样），生成 21 条轨迹（9 条定向 + 12 条固定种子随机，覆盖重问到期、报警到点只报一次、换版本不清零、还要等被 retry、主干变了重做、上限 20 次退回、没问就离开不算一次）。默认级测试 `crates/aigit/tests/queue_golden/` 拿真 `aigit` 程序逐步重放：外面的动作走程序用的命令（`aigit request`、`queue cancel`、`queue retry`，`retry` 核对 `retried`），`drop` 由一个和它冲突的主干提交造出来；每步直接读库（不跑会在退出时报警、拉起处理程序的命令），核对队列顺序、状态、`attempts`、各状态带的字段（排着的清掉了原因、说明、候选和主干）、结束的原因、`queue_alarm` 事件的全部字段、`reask` / `waiting` 事件，再看 `status` 的 `queue_alarms`、并确认它退出时没有要补报的警；最后核对主干上落地的版本、次序和次数。

对照重放时故意不重放的部分及原因：

- `E.target`：只用于证明里选定观察目标；内核对所有请求一视同仁。
- `Cfg.MAX ≠ 20`：内核 `MAX_ATTEMPTS` 固定为 20，对照轨迹统一取 `MAX = 20`。
- 一个改动一条在排的请求、被更新的一版顶替（`canceled`，原因 `replaced`）：模型里一个请求不带改动和版本。原位换版本就是模型的“换版本”；没问 hook 就离开（顶替、冲突、没东西可落）是 `Ans.drop`，不算一次问；正在问、正在落时来了新版，新版排在后面，前一个回到队列时被顶替，在模型里是这一步的 `Ans.drop` 或 `Ans.deny`。“同一个改动的几版按先后落”这条顺序模型不管，由 `kernel_queue_rule.rs` 测。对照轨迹每个请求各是一个改动，`drop` 用冲突造出来。
- 空改动（`noop`）、hook 超时 / 崩溃 / 输出超限、处理程序崩溃恢复：模型把这些离开队列的情况归为 `Ans.drop`、`Ans.deny` 或放进前提，对照轨迹用冲突覆盖 `Ans.drop`、用假 hook 不放行覆盖 `Ans.deny`，其余由 `kernel_hooks.rs`、`kernel_queue.rs`、`kernel_runner.rs` 和 `sim` 分别测。
- 真实墙钟等待与单次 `queue run` 连续批处理：重放把 SQLite 的 `enqueued`/`updated` 往回拨 1000 秒算走一格（阈值配为 `N * 1000 - 500` 秒避开秒级抖动），并用测试开关 `AIGIT_TEST_ONE_STEP` 让一次 `queue run` 只问队首一项，以对齐模型每步只问一次的粒度；处理程序连着处理时每个请求之前都看一次到期的重问和报警，由 `kernel_overdue.rs` 的 `one_runner_asks_again_what_came_due_while_it_worked` 不带这个开关测。命令结束（`kick_runner`）触发报警和拉起处理程序的路径由同目录的 `command_exit_matches_queue_v2_reask_and_alarm` 另行核对，没到期时核对确实没有拉起处理程序。
- 同格同时触发重问和报警时 `queue_alarm` 事件里的 `state` 字段：`queue run` 先重问再报警（记 `queued`），命令出口 `kick_runner` 先报警再拉起处理程序（记 `waiting`）；模型只关心该请求是否报过警（`al`），不区分事件里的这个字段。

“前面的请求”在 `leaves_unless_pending` 里去不掉：前面的请求答还要等、又马上被重问（外面一直 retry，或者兜底时长比别的请求排的短），它每一步都是第一个排着的，后面的请求一直轮不到问。这时靠的是按排队时间的报警，`eventually_leaves` 报在后面这个请求自己身上。

原位换版本只让请求回到排着，问的次数不清零，`MAX` 照样有限；排队时间不重算，报警照样按时到。只有一处要加前提：换版本恰好落在处理程序读出请求和做好候选之间，这一次不问、也不算次数，处理程序马上重来；这样无限次打断，`leaves_unless_pending` 就不成立（`eventually_leaves` 照样成立，靠的是排队时间）。

前提（也写在 `Model.lean` 开头）：时间只在有命令结束时往前走，有活的时候总有命令在结束（命令结束时报警、到期的拉起处理程序；处理程序每处理一个请求之前看一次到期的重问和报警，一批处理完还有到期的就接着做），模型的一步是一格时间、有一条命令结束；有活的时候总有处理程序在跑（有命令结束时拉起它，或者它还活着）；问一次算一步（处理程序死在“正在落地”时，下一个先核对主干，这一问照样结束），所以主干最终读得出来：读不出时有请求正在落地，处理程序就停下不动，这期间队列不走；换版本不会无限次打断处理程序认领候选（上一段）；取消目标请求本来就是离开队列，不用证。

## 设计要补的

多机同步（`docs/plus/upstream/`）。第 1–9 条都定了，怎么定的见 `docs/plus/upstream/gaps.md` 同号的一条，这里只留和模型的对应：

1. ~~信箱的“只跑一次”记在哪里。~~ 定了：先记后跑、最多一次，中断的报 `aborted`（`gaps.md` 第 1 条）。模型已改，见 `Mail.lean`。
2. ~~请求号只保存 7 天。~~ 定了：按服务器上这个改动现在的状态认，先记 `sending` 再送（第 2 条）。模型已改，见 `Request.lean`；丢了最后写入时还有漏洞，见第 15 条。
3. ~~本机原位换版本。~~ 定了：请求号带上版本，是另一个请求（第 3 条）。是模型的前提。
4. ~~本机取消。~~ 定了：转给服务器，晚了报警（第 4 条）。没建，原因见上。
5. ~~结果存在哪里。~~ 定了：存在本机 `state.db`（第 5 条）。没建，原因见上。
6. ~~事件读到哪里记在哪。~~ 定了：位置只当记号（第 6 条）。是模型的前提。
7. ~~本机不落地靠什么。~~ 定了：`aigit.preLand` 加上服务器不收（第 7 条）。见 `server_main_landings`。
8. ~~本机 `main` 分支上的提交服务器并不进去时。~~ 定了：报警并停下，带落地说明行的不收（第 8 条）。见 `server_main_landings`、`local_landing_refused`。
9. ~~服务器主干被 git 退回。~~ 定了：记着见过的服务器主干，本机带着退掉的提交时不送不跟（第 9 条）。见 `no_push_dropped`；插件的做法和这条有出入，见第 14 条。

新队列（`docs/core/merge.md` 的“落地前问 hook”）：

10. ~~还要等的请求不会自己重问。~~ 定了，已落地：答还要等的程序在等的事办完时自己调 `aigit queue retry`；内核兜底：上次答话已经过了配置时长（默认 10 分钟，0 不兜底）的 `waiting` 请求，命令结束时拉起处理程序，处理程序在每个请求之前把它放回排队、从第一个 hook 重新问。没有命令在跑就不重问。
11. ~~内核的队列没有报警规则。~~ 定了，已落地：按排队时间报警，从排上队到现在超过配置时长（默认 30 分钟，0 不报）还没离开队列，就给它报警，只报一次；不再按“第几次答还要等”报。
12. ~~报警可能报在前面的请求上。~~ 定了，已落地：每个请求各算各的排队时间，报在它自己身上（`eventually_leaves`）。
13. ~~原位换版本会把问的次数清零。~~ 定了，已落地：原位换版本不清零问的次数，排队时间也不重算。模型里换版本是对手每步都能做的事，不再是前提。

多机同步，模型新找出的：

14. **接受了退回之后 `seen` 不跟上。** 插件只在服务器主干包含 `seen` 时、或者本机主干有要送的提交时才移 `seen`（`mainline.rs` 的 `note_server_main`、`carries_dropped`）。本机主干没带着退掉的提交、又不用送时（比如同步停在拉回之后、跟上之前，或者人照警报 `reset` 之后），`seen` 一直停在退回前；之后服务器再退回一次，本机带着第二次退掉的提交也认不出，送回去撤销了退回（`rewind_undone_by_code_seen`）。`gaps.md` 第 9 条写的是“本机主干没带着退掉的提交时直接接受退回后的主干”，照这句每次拉回都移 `seen`，模型证了这样不会（`no_push_dropped`、`rewind_kept`）。另外推上去、回答丢了、没拉回来就被退掉的提交本机没见过，照样会送回去（`rewind_undone_if_unseen`），要服务器记着退掉的提交才防得住。**（插件已按此两处修改：本机 `mainline::note_server_main` 在未带着退掉提交时移 `seen`，服务器在 `upstream/server.db` 记住被退回的旧主干 tip 并在 `main_in` 拒收；测试在 `tests/sim/gaps.rs`。）**
15. **`state.db` 丢了 `sending`。** `gaps.md` 第 5 条说丢了最后写入、请求回到 `new` 时按第 2 条认下；但 `new` 只认还在排的请求，服务器上那条已经被退回时会再排一次（`queued_twice_after_db_loss`）。服务器 `show` 里最后一条请求的请求号就是 `up/<机器号>/<本机队列的号>/<版本>` 时不论状态都认下，就能补上。**（插件已按此修改：服务器在 `upstream/server.db` 记下转发入队的 `request_id` 并附在 `show`/`queue` 回答里，`up/requests.rs` 按请求号匹配不论状态均认下；测试在 `tests/sim/gaps.rs`。）**

## 下一步

- 多机同步已经实现，同样给 `Upstream` 生成对照文件，由 `aigit-plus/aigit-upstream/tests/sim/` 的假网络重放。
