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

模型、定理、前提和没建的写在 [`upstream.md`](upstream.md)。证的是：落地只由服务器做（`Landed.lean`）；信最多跑一次、不无声地丢、不被杀时会走完（`Mail.lean`）；本机请求不丢（`Request.lean`）；送出的请求确实进了服务器队列或那一版已落，退回确实是服务器退的（`Reaches.lean`、`ReachesStep.lean`）；退回丢掉的提交回不到服务器主干、推不撤掉别人拉回去的东西（`Rewind.lean`）；一个改动最多一条在排、每条最多落一次（`Once.lean`）；同步过的机器上，服务器的队列不停时每个请求都会结束，结束时说的和服务器对得上（`Live.lean`）。`Counter.lean`、`CounterCancel.lean` 跑出评审找到的、修掉的和还在的问题。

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
2. ~~请求号只保存 7 天。~~ 定了：内核把请求号永久记在队列条目上，插件按请求号认，先记 `sending` 再送（第 2 条）。模型已改，见 `Reaches.lean`；还有两处漏洞，见第 16、17 条。
3. ~~本机原位换版本。~~ 定了：请求号带上版本，是另一个请求（第 3 条）。是模型的前提。
4. ~~本机取消。~~ 定了：转给服务器，晚了报警（第 4 条）。建了（`CounterCancel.lean`），还有两处漏洞，见第 19、20 条。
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

14. ~~接受了退回之后 `seen` 不跟上。~~ 插件原来只在服务器主干包含 `seen` 时才移 `seen`，同步停在拉回之后、跟上之前，或者人 `reset` 之后，第二次退回会被撤掉（`rewind_undone_by_old_seen`、`git_reset_undone_by_old_seen`）。已修：`mainline.rs` 的 `note_server_main` 本机没带着退掉的提交时移到拉回的主干，带着上一次拉回的主干丢掉的提交时（直接 `git reset` 过）退回 `prev`；`aigit upstream reset` 同时设 `seen`；服务器记 `rewound_tips` 并在 `main_in` 拒收，`main_in` 带 `base`，基不在服务器主干上时报 `rewound`。模型照现在的做法证了 `no_push_dropped`、`dropped_stays_out`、`push_keeps_base`。
15. ~~`state.db` 丢了 `sending`。~~ 原来 `new` 只认还在排的请求，服务器上那条已经被退回时会再排一次（`db_loss_old_queued_twice`）。已修：内核把请求号永久记在队列条目上（`queue.request_id`），`up/requests/mod.rs` 的 `already_asked_landing` 按请求号认下，不论状态；`sending` 的行还按请求号翻服务器的整个队列（`db_loss_recognized`）。
16. **`new` 的行只看最后一条请求。** upstream3 之后还在。`already_asked_landing` 对 `new` 的行只比 `show` 的 `queue`（这个改动最后一条请求），`sending` 的行才按请求号翻整个队列。`state.db` 丢了 `sending`（`db_loss_queued_twice_overtaken`），或者整个删掉、内核过了 `reaskAfter` 重问、`pre-land` 把行重建成 `new`（`db_deleted_queued_twice_overtaken`，`synchronous=FULL` 挡不住删库）；别的机器的请求盖过之后，自己那条（已经被退回）认不出来，过了内核 7 天的回答记录就再排一次。7 天内回答记录给回原来那条（`db_deleted_overtaken_in_7_days`）。建议：`new` 的行也按请求号翻整个队列，和 `sending` 一样；照这样改了就认下（`db_deleted_overtaken_by_id`，`Cfg.newById`）。
17. **并进别人那条的请求丢了回答。** 同一版已经有别的机器的请求在排，内核把那条的号回答给它，`queue.request_id` 只记最先那个请求；回答丢了、那条又被退回，重送时最后一条和请求号都对不上，过了 7 天就再排一次（`lost_answer_merged_requeued`）；7 天内回答记录给回那条，行拿到它的退回（`lost_answer_merged_in_7_days`）。内核在改（wdfixk），反例留着。接法：内核把拿到这条回答的请求号永久记下以后，模型里 `enq` 并进已有条目时已经把请求号加进 `who`，只要让 `recOf`（`enqR` 查回答记录那一步）先在 `tab` 里找 `who` 含这个请求号的条目、找不到再查 `answers`，`expire` 就不再影响它；加一个 `Cfg` 开关对照，`lost_answer_merged_requeued` 在开关打开时应得 1 条，`one_queued`、`request_reaches` 的证明里 `enqR_result` 要多一种“按 `who` 找到”的情形。若内核改成别的做法（比如按请求号建永久表），照着改 `recOf` 即可。
18. **回退被服务器退回掉以后，收尾判成“撤回了”。** 之前怀疑的，用 `decide` 证实（`rewound_revert_told_reverted`）：版本落了、又被撤回，本机一次跟上两者（内核同一次读到落地和它的撤回，不记已落地，本机条目还在等）；服务器把撤回提交 git 退回掉，本机拉回来。本机主干还带着撤回（它在 `rewound_tips` 里，本机不跟也不送），拉回来的服务器主干是本机主干的祖先，`finish_settling` 算 `caught_up`，本机条目还在等，就记成不放行、撤回了；可服务器主干上这一版是落着的。建议：收尾判撤回前再看拉回来的服务器主干上这一版是不是落着的，落着就不判、等本机跟上（或报 `rewound` 让人 `reset`）；这样就等着，`reset` 后记成已落地（`rewound_revert_kept_by_check`，`Cfg.settleCheck`）。
19. **取消并进了别人那条的请求，那一版照样落地，没人知道。** `try_cancel_server_entry` 看到服务器那条的 `request_id` 不是自己的，就当取消成功，不记 `superseded`，也不报 `cancel_late`；那条是别的机器的请求，照样排、照样落地（`merged_cancel_lands`）。不误杀别人的请求是对的，但人取消的这一版最后上了服务器主干，本机却记着已取消。建议：这时回答“同一版还有别的机器在排，取消不了”（`cancel_refused`），或者至少报一条和 `cancel_late` 同类的提示。
20. **删了 `state.db` 以后，取消 `new` 的行只在本机取消。** 删库后内核重问，`pre-land` 把行重建成 `new`；取消时 `fast_cancel_decision` 把 `new` 直接记成取消，不连服务器，`forward_cancels` 也说“`new` 绝不记” `superseded`。可这个请求早就在服务器上排着，照样落地（`db_loss_new_cancel_lands`）。建议：重建的行和 `recover_request` 一样记成 `sending`（可能送过），或者 `new` 的行取消前按请求号查一次服务器。

## 下一步

- 多机同步已经实现，同样给 `Upstream` 生成对照文件，由 `aigit-plus/aigit-upstream/tests/sim/` 的假网络重放。
