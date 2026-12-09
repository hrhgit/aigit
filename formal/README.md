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

模型、定理、前提和没建的写在 [`upstream.md`](upstream.md)。证的是：落地只由服务器做（`Landed.lean`）；信最多跑一次、当前信箱里的不无声地丢、不被杀时会走完（`Mail.lean`、`MailLive.lean`）；本机请求不丢（`Request.lean`）；阶段 B 送出的请求服务器按请求号找得到，退回确实是服务器退的（`Reaches.lean`、`ReachesStep.lean`）；单引用下退回丢掉的提交回不到服务器主干（`Rewind.lean`）；一个改动最多一条在排、每条最多落一次、`state.db` 丢了也不重排（`Once.lean`）；撤回只撤自己（`Withdraw.lean`）；同步过的机器上，服务器的队列不停时每个请求都会结束（`Live.lean`、`LiveRound.lean`）。`pre-land` 放行了取消的请求不被落地（`no_unwanted_landing`）不成立，见第 21、22 条。`Counter.lean`、`CounterCancel.lean` 跑出取舍两边和还在的问题。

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
2. ~~请求号只保存 7 天。~~ 定了：内核把请求号永久记在队列条目上，插件按请求号认，先记 `sending` 再送（第 2 条）。模型已改，见 `Reaches.lean`；第 16 条已修，内核侧还有第 17 条。
3. ~~本机原位换版本。~~ 定了：请求号带上版本，是另一个请求（第 3 条）。是模型的前提。
4. ~~本机取消。~~ 定了：转给服务器，晚了报警（第 4 条）。建了（`CounterCancel.lean`），第 19、20 条已修。
5. ~~结果存在哪里。~~ 定了：存在本机 `state.db`（第 5 条）。丢最后写入的情形用 `Cfg.dbLoss` 建了。
6. ~~事件读到哪里记在哪。~~ 定了：位置只当记号（第 6 条）。是模型的前提。
7. ~~本机不落地靠什么。~~ 定了：`aigit.preLand` 加上服务器不收（第 7 条）。见 `server_main_landings`。
8. ~~本机 `main` 分支上的提交服务器并不进去时。~~ 定了：报警并停下，带落地说明行的不收（第 8 条）。见 `server_main_landings`、`local_landing_refused`。
9. ~~服务器主干被 git 退回。~~ 定了：记着见过的服务器主干，本机带着退掉的提交时不送不跟（第 9 条）。见 `no_push_dropped`、`dropped_stays_out`；插件原来的做法和这条有出入，见第 14 条。

新队列（`docs/core/merge.md` 的“落地前问 hook”）：

10. ~~还要等的请求不会自己重问。~~ 定了，已落地：答还要等的程序在等的事办完时自己调 `aigit queue retry`；内核兜底：上次答话已经过了配置时长（默认 10 分钟，0 不兜底）的 `waiting` 请求，命令结束时拉起处理程序，处理程序在每个请求之前把它放回排队、从第一个 hook 重新问。没有命令在跑就不重问。
11. ~~内核的队列没有报警规则。~~ 定了，已落地：按排队时间报警，从排上队到现在超过配置时长（默认 30 分钟，0 不报）还没离开队列，就给它报警，只报一次；不再按“第几次答还要等”报。
12. ~~报警可能报在前面的请求上。~~ 定了，已落地：每个请求各算各的排队时间，报在它自己身上（`eventually_leaves`）。
13. ~~原位换版本会把问的次数清零。~~ 定了，已落地：原位换版本不清零问的次数，排队时间也不重算。模型里换版本是对手每步都能做的事，不再是前提。

多机同步，模型新找出的：

14. ~~接受了退回之后 `seen` 不跟上。~~ 插件原来只在服务器主干包含 `seen` 时才移 `seen`，同步停在拉回之后、跟上之前，或者人 `reset` 之后，第二次退回会被撤掉（`rewind_undone_by_old_seen`、`git_reset_undone_by_old_seen`）。已修：`mainline.rs` 的 `note_server_main` 本机没带着退掉的提交时移到拉回的主干，带着上一次拉回的主干丢掉的提交时（直接 `git reset` 过）退回 `prev`；`aigit upstream reset` 同时设 `seen`；服务器记 `rewound_tips` 并在 `main_in` 拒收，`main_in` 带 `base`，基不在服务器主干上时报 `rewound`。upwire 后 `seen` 删了、只剩一个引用，原来的反例删了（`upstream.md` 删掉的表）；模型照现在的做法证了 `no_push_dropped`、`dropped_stays_out`、`push_keeps_base`、`alarm_before_ref`。
15. ~~`state.db` 丢了 `sending`。~~ 原来 `new` 只认还在排的请求，服务器上那条已经被退回时会再排一次（`db_loss_old_queued_twice`）。已修：内核把请求号永久记在队列条目上（`queue.request_id`），`up/requests/mod.rs` 的 `already_asked_landing` 按请求号认下，不论状态；`sending` 的行还按请求号翻服务器的整个队列。upreq 后没有行了，反例删了，由 `db_loss_queued_once` 排除。
16. ~~`new` 的行只看最后一条请求。~~ 原来删 `state.db` 或丢 `sending` 后被他机盖过且过 7 天会重排。不再适用：客户端没有每请求的行了（upreq），阶段 B 按请求号问服务器（`entry` 带 `request_id`），内核按 `asked` 认得出所有拿到过条目的请求；`db_loss_queued_once` 证了 `state.db` 怎么丢，一个请求最多是一条的请求者、最多一次落地是它要的。原来的反例删了。
17. ~~并进别人那条的请求丢了回答。~~ 原来 `queue.request_id` 只记最先那个请求，回答丢了、那条被退回、过 7 天再排一次。已修：内核 `asked` 永久记下每个拿到这条的请求（`request/asked.rs`），模型里 `entryOf` 先按 `who` 找；`lost_answer_merged_found` 认得出，`Cfg.firstOnly` 放回旧做法作对照（`lost_answer_merged_requeued`、`lost_answer_merged_in_7_days`）；`db_loss_queued_once`、`request_settles` 的前提是 `firstOnly` 关。
18. ~~回退被服务器退回掉以后，收尾判成“撤回了”。~~ 已修，现在在阶段 C（`outcome.rs` `settle_action`）：条目已落、服务器主干上没有这一版、本机主干已跟上时才判撤回；服务器主干上还落着就等，`reset` 后已落地（`rewound_revert_kept_by_check`，不再有开关）。没有一般定理。
19. ~~取消并进了别人那条的请求，那一版照样落地，没人知道。~~ 不再适用：取消只撤这一个请求（`if_request`、`mark_withdrawn`），别的请求者还在、条目照常落，全撤完且没开始才取消（`withdraw_keeps_others`、`cancel_keeps_others`、`merged_cancel_keeps_other`、`merged_all_withdraw_cancels`）。合单的机器自己撤了，它的条目取消是对的。
20. ~~删了 `state.db` 以后，取消 `new` 的行只在本机取消。~~ 不再适用：没有行了，取消总是 `hello` 后按请求号问服务器（`land.rs` `confirm_cancel_on_link`），`cancel_ends_request` 证了服务器答办完后请求哪里都不再活跃。剩下的漏洞见第 21、22 条。
21. **过了会话检查的晚写，取消之后进队落地，没人知道。** 送出的写在取消的 `hello` 之前过了会话检查，之后才写进内核（查和写是两步）；取消按请求号查不到，`pre-land` 放行、本机条目取消；晚写让请求进队。落地之前有一次同步，阶段 A 会撤掉它（`late_write_caught_by_sync`）；先落地就再没人知道：请求不再活跃，阶段 A 只列活跃的，记得这次取消的宽限期已删（`late_write_lands_unseen`，`no_unwanted_landing` 的反例）。代码：`server/mod.rs` `handle_in_session`（`check_session` 后才写）、`land.rs` `confirm_cancel_on_link`（查不到即 `Canceled`）、`up/requests/reconcile.rs` 阶段 A（`list_by_prefix` 只列活跃的）。代码已按 `59416c13f` 改，等模型重证。
22. **阶段 B 重送已被判太旧的请求。** 请求被判比别人在排的版本旧，`denials` 记了 `older`；那一版被退回后、`pre-land` 再问之前，下一次同步的阶段 B 不看 `denials`，又把它送进队；`pre-land` 按 `older` 不放行，服务器照样落地（`older_resent_lands_denied`，`no_unwanted_landing` 的第二个反例）。`denials` 在时取消也直接放行、不碰服务器，同样落地。代码：`up/requests/reconcile.rs` `send_missing_requests`（不读 `denials`）、`land.rs` `pre_land_cancel`（有 `denials` 即放行）、`up/requests/mod.rs`（写 `denials` 后 `retry`，窗口在这之后、`pre-land` 再问之前）。代码已按 `6e18bfb0b` 改，等模型重证。
23. **清警报的 `client_alarms` 过了会话检查后才写，抹掉新报的 `apart`。** 机器报“没有分叉警报”（会清 `apart:<m>` 和 `client_apart:<m>`），这次写在下一次 `hello` 之前过了会话检查、之后才写；中间同一台机器的推被拒、服务器刚报了 `apart:<m>`，晚到的清除把它抹掉（`alarm_clear_wipes_new_alarm`）。等到 `hello` 之后才查的会被拒（`stale_alarm_clear_refused`、`stale_alarm_clear_run`）。下一次推被拒时会再报。代码：`server/mod.rs` `handle_in_session`（`check_session` 后才 `report_client_alarms`）、`sync_client_apart_alarm`（空列表清两个警报）。代码已按 `2a5fa82d0` 改，等模型重证。

## 下一步

- 多机同步已经实现，同样给 `Upstream` 生成对照文件，由 `aigit-plus/aigit-upstream/tests/sim/` 的假网络重放。
