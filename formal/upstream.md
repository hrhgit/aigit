# 多机同步的模型（`AigitFormal/Upstream/`，对的是 `docs/plus/upstream/`）

照插件现在的做法（`aigit-plus/aigit-upstream`）和 `docs/plus/upstream/gaps.md` 建模，模型怎么记的写在 `Model.lean` 开头，类型在 `Types.lean`。模型里有服务器上的中心（主干、队列表、内核 7 天的回答记录 `requests`、git 退回丢掉的提交 `rewound_tips`、每台机器的会话代数、路上的写请求、每台机器的信箱、取走的信 `mail_take`、跑完的和报成中断的信）、任意多台机器（本机中心：主干、排队记录、下一个记录号；`aigit-upstream` 的 `state.db`：每条本机请求一行、`superseded` 表、取了、跑完、记成中断的信；拉回来的和见过的服务器主干；内存里开始了还没跑、跑了还没记下的信）。

来往都是机器发起的一问一答（插件的 `link.call`；服务器推下来的只是提醒，不建）：服务器那边一步做完，回答可能丢。请求丢了就是这一步没走；回答丢了就是本机那一半不做（`sendEnq … false`、`pushMain … false`、`cancelSrv … false`）。旧连接上的写请求可以晚到（`sendLate`）：服务器先查会话（`check_session`，`checkFly`），再交给 `aigit request` 子进程写（`commitFly`），中间可以插任意多步。每次 `hello`（同步开头、取消前）都让这台机器的会话代数加一。每一问都能重复任意次、和别的动作任意交错，本机服务在任意两步之间都可能被杀（`crash`）。每个动作都是全函数，对手任选动作序列。`Cfg` 打开设计允许出的错（`localLand`、`forge`、`dbLoss`）或放回修之前的做法（`oldAsk`、`oldSeen`、`noBase`、`noTips`、`noSettle`、`noSession`、`noGrace`、`oldMergedCancel`、`oldRebuildNew`，以及把 `settleCheck`/`newById` 关回 `false`），`Counter.lean`、`CounterCancel.lean` 拿它跑出修掉的和仍留给内核的问题。

## 这一轮新建的

| 新建的 | 照的实现 | 模型里 |
|---|---|---|
| 取消 | `land.rs` `pre_land_cancel`、`confirm_cancel_on_link`；`up/requests/cancel_rpc.rs` `find_and_cancel_on_server`、`up/requests/cancel.rs` `process_cancel_pending`、`forward_cancels`、`cancel_superseded`（`SUPERSEDED_KEEP_SECS = 600`）；内核只取消没开始的条目 | `askCancel`、`cancelSrv`、`fwdCancel`、`cancelSup`、`cancelOn`、`lateSt`、`graceOver`；`DSt.cancelPending`；合单或晚了记进 `late`（`cancel_refused` / `cancel_late`） |
| 原位换版本 | 内核 `commit_enqueue`：没开始的排队/等待条目原位换成新版、新请求号 | `replace`：旧的本机条目取消，新版是 `next` 上的新条目 |
| `recover_waiting` | 整行丢了按本机还在排的条目重建成 `sending` | `recover`（上一轮就有）；重建时读本机中心别的字段仍不建 |
| `noop`、`landing` | 内核 `noop` 结束、开始落地后不能取消 | `Act.noop`、`Act.start`，`SSt.noop`、`SSt.landing`，`inLine` |
| 会话、旧连接晚到的写 | `serve` 的 `check_session` 后交给子进程写 | `ep`、`Fly`、`sendLate`、`checkFly`、`commitFly`、`hello` |
| 回滚 | 服务器回滚到某一版：新提交撤回其后的落地 | `rollback n`、`Commit.rb`，`landedIn` 不算被它撤回的 |
| 内核 7 天回答记录 | `request.rs`：只记条目回答，不记报错；过期后忘掉 | `answers`、`enqR`、`expire`（路上还有这个请求的写时不过期） |

## 定理

| 文件 | 定理 | 意思 |
|---|---|---|
| `Landed.lean` | `landings_only_by_server`、`landings_server` | (a) 只有服务器落地队里的条目、撤回和回滚会产生落地提交 |
| | `server_main_landings` | (a) 服务器主干上的落地提交都是服务器做的；本机中心自己落地、手写落地说明行时也一样：服务器不收 |
| | `landed_by_server`、`local_main_landings` | (a) 本机中心不自己落地、没人手写落地说明行时，本机记成已落地的版本服务器落过；本机主干上的落地提交都是服务器做的 |
| | `local_main_ff` | (b) 除了 `aigit upstream reset` 和直接 `git reset`，任何动作都不会从本机主干里拿掉提交 |
| `Mail.lean` | `mail_at_most_once`、`mail_not_lost`、`mail_aborted_started`、`mail_aborted_stays`、`mail_finished_ran`、`mail_done_ran`、`mail_settles` | (c) 信最多跑一次、不无声地丢、报成中断的不再跑；活性见 `mail_settles` |
| `Request.lean` | `request_kept` | (d) 任何动作都不会让本机的请求消失或换改动、换版本 |
| `ReachesStep.lean` | `request_reaches` | (d) 还在排的请求送一次、收到回答，就成了：已送到服务器上收了它的那条；或者这一版已落、去收尾；或者有更新的一版在排，不放行 |
| | `rejected_by_server` | (d) 本机记成“服务器退回”的请求，服务器上确实有一条收了它、同改动同版本、被退回的 |
| `Rewind.lean` | `no_push_dropped`、`dropped_stays_out`、`push_keeps_base` | (e) 退回丢掉的提交回不到服务器主干（除了服务器自己又做的撤回、回滚提交）；推不撤掉别人拉回去的东西 |
| `Once.lean` | `one_queued`、`lands_once` | (f) 每个改动最多一条在排（`queued` 或 `landing`）；每条请求最多落地一次 |
| `LiveInv.lean` | `invC_reach` | (g) `state.db` 里 `canceled` 的行，本机条目都已经结束 |
| `Live.lean` | `request_settles` | (h) 请求的活性，见下 |
| | `final_agrees` | (h) 结束时本机记成已落地的，服务器落过；记成退回的，服务器退回过 |

`request_reaches`、`rejected_by_server`、`request_settles`、`final_agrees` 的前提是 `Cfg.oldAsk` 关着；`no_push_dropped`、`dropped_stays_out` 的前提是 `Cfg.noTips` 关着，`push_keeps_base` 的前提是 `Cfg.noBase` 关着；别的定理不带 `Cfg` 前提。

## 请求的活性（`request_settles`）

任何可达状态里，机器 `m` 的本机条目 `e` 还在等、这台机器同步过（`Synced`）时，跑一轮 `round m e`，请求就结束了（`Final`）；或者它的行送到了服务器上一条还在排的条目 `i`，这时服务器不管怎么判 `i`（`Decides`），再跑一轮就结束。结束（`Final`）是：本机条目不再等（已落地、不放行、已取消），`state.db` 的行到了终态（`told`、`denied`、`noop`、`landed`、`canceled`）。和服务器对得上见 `final_agrees`；`told reverted` 不总对，见 `README` 第 18 条。

前提，都写成定义：

- `round m e`：插件服务对这一行的一轮，每问都收到回答：`pre-land`、送、取消的那一问、查状态、拉主干、跟上、收尾、再 `pre-land`（内核过了 `reaskAfter` 会再问）。
- `Synced s m`：这台机器的本机主干上只有服务器主干也有的提交（自己的提交推上去了）。
- `Decides i a`：服务器对条目 `i` 落地、退回或判成没东西可落；这就是公平性前提：服务器的队列不停。
- 插件是 upfix4 之后的（`oldAsk`、`noSettle` 关着）。

证不了的：本机主干带着服务器拒收的提交（被退回丢掉的）时 `Synced` 回不来，`settling` 的行每一轮都还在等（`unsynced_stuck`），要人 `aigit upstream reset`（`unsynced_reset_ends`）。`noSettle` 时一直 `waiting`，见 `s7_stuck_without_settle`。

## 反例

`Counter.lean` 用 `decide` 跑出具体的动作串：

| 定理 | 跑出的 |
|---|---|
| `s1_old_takes_rejected` / `s1_fixed` | 按改动的最后一条请求认（`oldAsk`）时新请求拿到旧的退回；按请求号认就进队（S1、S2、M8） |
| `s5_undone_without_base` / `s5_kept_by_base`，`unseen_undone_without_tips` / `unseen_kept_by_tips` | 不带基、不记 `rewound_tips` 时退掉的提交被推回去；带着就拒收（S5） |
| `rewind_undone_by_old_seen` / `rewind_kept_by_seen`，`git_reset_undone_by_old_seen` / `git_reset_kept_by_seen` | 第 14 条（S4） |
| `s7_stuck_without_settle` / `s7_ends_and_retries`、`s7_rewound_ends` | 落了又撤回时不收尾就一直 `waiting`；现在收尾成不放行（S7） |
| `db_loss_old_queued_twice` / `db_loss_recognized` | 第 15 条（过了 7 天才会发生） |
| `db_loss_queued_twice_overtaken`、`db_deleted_queued_twice_overtaken` / `db_deleted_overtaken_in_7_days`、`db_deleted_overtaken_by_id` | 第 16 条（upstream4 已修，`newById` 默认 `true`）：`new` 行也按精确 `request_id` 翻服务器整个队列 |
| `lost_answer_merged_requeued` / `lost_answer_merged_in_7_days` | 第 17 条（内核 wdfixk 待修）：过了 7 天再排一次；7 天内回答记录给回别人那条，行拿到它的退回 |
| `rewound_revert_told_reverted` / `rewound_revert_kept_by_check` | 第 18 条（upstream4 已修，`settleCheck` 默认 `true`）：判撤回前先核对 `UPSTREAM_MAIN` 上该版是否仍落着 |
| `local_landing_refused`、`forged_landing_counts`、`mail_aborted_not_run`、`mail_aborted_ran`、`mail_db_lost_not_rerun` | M6、M7 |

`CounterCancel.lean`：

| 定理 | 跑出的 |
|---|---|
| `cancel_late_told` | 取消到服务器前已落地：服务器说晚了，行回到 `settling`，报 `cancel_late` |
| `stale_write_refused` / `stale_write_lands_without_session` | 送出后服务重启、人取消：取消的 `hello` 让旧连接的写被拒；没有会话（`noSession`）就在取消之后进队、落地，谁也不知道 |
| `late_write_lands_without_grace` / `late_write_caught_by_grace` | 过了会话检查、取消之后才写进去的：没有宽限期就落地没人知道；有宽限期 `superseded` 留着，下一次取消掉或报 `cancel_late` |
| `merged_cancel_lands` / `merged_cancel_refused` | 第 19 条（upstream4 已修，`oldMergedCancel` 默认 `false`）：取消合单条目返回拒绝/记 `late`，不再谎报取消 |
| `db_loss_new_cancel_lands` / `db_loss_rebuild_sending_cancels` | 第 20 条（upstream4 已修，`oldRebuildNew` 默认 `false`）：删库后 `attempt > 1` 重建为 `sending`，取消必查服务器 |

## 前提

- 服务器交出去的东西交之前已经落盘，服务器崩溃等于停一会儿。内核的回答记录建了（`answers`），过期是对手的动作（`expire`），但路上还有这个请求的写时不过期（写请求比 7 天快得多）。
- 宽限期：过了会话检查的写在 600 秒内写进内核（它是一个 `aigit request` 子进程的一次写），没过检查的会被取消时的 `hello` 挡掉（`graceOver`）。
- 只有中心里有的版本才算落地（kiface-b）。本机条目的版本不变，原位换版本是新条目（`replace`）。
- 服务器主干可以被 git 退回到任意更早的地方（`rewind`），也可以回滚（`rollback`，新提交撤回其后的落地）。`aigit upstream reset` 把本机主干、拉回来的和见过的服务器主干一起设成服务器主干；直接 `git reset` 只动本机主干。
- 推主干送的是整个本机主干；服务器合并冲突就是这一步没走。
- 信用 `(信箱, 号)` 认，号不重用。

## 没建的

- **服务器换了身份（S8，`local/mod.rs` `invalidate_caches`）**：模型里服务器只有一个。实现清掉 `superseded`、各行的服务器条目，`cancel_pending` 改成 `canceling`，进行中和 `denied`、`noop` 的行改回 `new`，向新服务器重送。要建得有两个服务器的队列表；在信这边就是换了一个信箱。
- **`bootstrap_open`（`down/mod.rs`）**：往下拉别的机器的改动（`down_dirty`、补关残留的远端改动），模型不建往下拉改动这一方向。
- **`pre_land` 的并发**：几个 hook 进程同时问同一条。实现靠 `move_request` 的比较再写；模型里 `preLand` 是一步（原子），所以只证了一个一个来时的结果。
- **`recover_waiting` 另一半**：重建时读本机中心的其他字段。
- 事件读到哪（第 6 条）：模型里不读事件，往下拿的都从服务器现在的状态拿。

## 改了的

- `landings_only_by_server`、`landings_server` 的结论多了回滚提交，`dropped_stays_out` 多了“服务器自己的回滚提交”；`Settled`、`one_queued` 按 `inLine`（`queued` 或 `landing`）算：开始落地的条目仍算在排。
- `db_loss_old_queued_twice`、`db_loss_queued_twice_overtaken`、`lost_answer_merged_requeued` 加了前提：内核的回答记录过期了（`expire`），原因是现在建了回答记录，7 天内它们不发生（`…_in_7_days`）。
- 上一轮说“取消、会话、回滚、回答记录不建”，这一轮都建了，见上表。
