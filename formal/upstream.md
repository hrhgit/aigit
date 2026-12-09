# 多机同步的模型（`AigitFormal/Upstream/`，对的是 `docs/plus/upstream/`）

照插件现在的做法（`aigit-plus/aigit-upstream`）和 `docs/plus/upstream/gaps.md` 建模，模型怎么记的写在 `Model.lean` 开头。模型里有服务器上的中心（主干、队列表、git 退回丢掉的提交 `rewound_tips`、每台机器的信箱、取走的信 `mail_take`、跑完的和报成中断的信）、任意多台机器（本机中心：主干、排队记录、下一个记录号；`aigit-upstream` 的 `state.db`：每条本机请求一行，取了、跑完、记成中断的信；拉回来的和见过的服务器主干；内存里开始了还没跑、跑了还没记下的信）。

来往都是机器发起的一问一答（插件的 `link.call`；服务器推下来的只是提醒，不建）：服务器那边一步做完，回答可能丢。请求丢了就是这一步没走；回答丢了就是本机那一半不做（`sendEnq … false`、`pushMain … false`）。git 推拉也是一问一答，读写服务器当时的状态。每一问都能重复任意次、和别的动作任意交错，本机服务在任意两步之间都可能被杀（`crash`）。每个动作都是全函数，对手任选动作序列。`Cfg` 打开设计允许出的错（`localLand`、`forge`、`dbLoss`），或者放回修之前的做法（`oldAsk`、`oldSeen`、`noBase`、`noTips`、`noSettle`），`Counter.lean` 拿它跑出修掉的问题。

## 定理

| 文件 | 定理 | 意思 |
|---|---|---|
| `Landed.lean` | `landings_only_by_server`、`landings_server` | (a) 只有服务器落地队里的条目（`land`）和撤回（`revert`）会产生落地提交 |
| | `server_main_landings` | (a) 服务器主干上的落地提交（带落地说明行的，手写的也算）都是服务器做的；本机中心自己落地、手写落地说明行时也一样：服务器不收（第 7、8 条） |
| | `landed_by_server`、`local_main_landings` | (a) 本机中心不自己落地、没人手写落地说明行时，本机记成已落地的版本服务器落过；本机主干上的落地提交都是服务器做的 |
| | `local_main_ff` | (b) 除了 `aigit upstream reset` 和直接 `git reset`，任何动作都不会从本机主干里拿掉提交 |
| `Mail.lean` | `mail_at_most_once` | (c) 任何可达状态里，每封信最多跑过一次，被杀多少次、`state.db` 丢多少写入都一样 |
| | `mail_not_lost` | (c) 放进信箱的信，要么还在信箱里，要么记成跑完，要么在服务器的警报里报成中断 |
| | `mail_aborted_started`、`mail_aborted_stays` | (c) 报成中断的信确实被取走过、没记下跑完、现在没在跑；之后不管发生什么都不再跑 |
| | `mail_finished_ran`、`mail_done_ran` | (c) 本机记成跑完、服务器记成跑完的信恰好跑过一次 |
| | `mail_settles` | (c) 活性：从任何可达状态起，取信、跑、记下、回报四步各自前面插进去的动作都不杀这台机器的服务、不丢它的 `state.db`，信就离开信箱，跑完或报成中断 |
| `Request.lean` | `request_kept` | (d) 任何动作（被杀、`state.db` 丢写入都算）都不会让本机的请求消失或换改动、换版本 |
| `Reaches.lean` | `request_reaches` | (d) 还没结果、本机还在排的请求送一次、收到回答，就成了：已送到，并且服务器队列表里它指的那条确实把它收了、改动和版本对得上；或者服务器主干上这一版已落、本机去收尾；或者服务器上有同一个改动更新的一版在排，本机记成不放行 |
| | `rejected_by_server` | (d) 本机记成“服务器退回”的请求，服务器队列表里确实有一条收了它、同改动同版本、被退回的 |
| `Rewind.lean` | `no_push_dropped` | (e) 推主干从不把退回丢掉的提交加回服务器主干 |
| | `dropped_stays_out` | (e) 加强到服务器现在的主干：任何可达状态里，服务器主干上被退回丢过的提交只能是服务器自己又做了一次的撤回提交；推上来的、落地的都回不来 |
| | `push_keeps_base` | (e) 改动了服务器主干的推，推时带的基（这台机器最后拉回来的服务器主干）都还在服务器主干上：别的机器拉回去的东西不会被一次推撤掉（S5） |
| `Once.lean` | `one_queued` | (f) 服务器队列里每个改动最多一条在排：回答丢了重送、`state.db` 丢了重送，同一个请求也不会同时排两条 |
| | `lands_once` | (f) 服务器每条请求最多落地一次 |

`request_reaches`、`rejected_by_server` 的前提是 `Cfg.oldAsk` 关着，`no_push_dropped`、`dropped_stays_out` 的前提是 `Cfg.noTips` 关着，`push_keeps_base` 的前提是 `Cfg.noBase` 关着；别的定理不带 `Cfg` 前提，除非表里写了。

`Counter.lean` 用 `decide` 跑出具体的动作串：

| 定理 | 跑出的 |
|---|---|
| `s1_old_takes_rejected` / `s1_fixed` | 同一版第一次请求被退回，再请求一次、记下 `sending` 后回答丢了：按改动的最后一条请求认（`oldAsk`）时新请求拿到旧的退回、从没进队；按请求号认就进队（S1、S2、M8） |
| `s5_undone_without_base` / `s5_kept_by_base` | 机器拉回了 `git 1 0`，服务器把它退掉，机器再推：不带基时推回去；带基就拒收（S5；两边都关着 `rewound_tips`，只看基） |
| `unseen_undone_without_tips` / `unseen_kept_by_tips` | 推上去、回答丢了、没拉回来就被退掉的提交本机没见过，服务器不记 `rewound_tips` 时送回去；记着就拒收 |
| `rewind_undone_by_old_seen` / `rewind_kept_by_seen`，`git_reset_undone_by_old_seen` / `git_reset_kept_by_seen` | 第 14 条：`seen` 只在包含时才移，第二次退回被撤掉；照现在的 `note_server_main`（带 `prev`）不会（S4） |
| `s7_stuck_without_settle` / `s7_ends_and_retries`、`s7_rewound_ends` | 服务器落了又撤回、又被退回时，不收尾的本机条目一直 `waiting`；现在收尾成“不放行”，本机能再排（S7） |
| `db_loss_old_queued_twice` / `db_loss_recognized` | 第 15 条：`state.db` 丢了 `sending`，按旧的认法再排一次；按请求号认下（M7） |
| `db_loss_queued_twice_overtaken` | 第 16 条，还在：`new` 行只看最后一条请求，被别的机器的请求盖过后再排一次 |
| `lost_answer_merged_requeued` | 第 17 条，还在：回答丢了、请求被并进别的机器那条、那条被退回，重送时再排一次 |
| `local_landing_refused`、`forged_landing_counts` | 本机中心自己落地、手写落地说明行（中心里有这一版）时本机算落了，服务器不收（M6） |
| `mail_aborted_not_run`、`mail_aborted_ran`、`mail_db_lost_not_rerun` | 取了信之后被杀、`state.db` 丢了记录：报成中断，不再跑（M7） |

## 前提

- 服务器交出去的东西交之前已经落盘，服务器崩溃等于停一会儿。内核按请求号记回答 7 天（`requests`），模型不建，当成早就过期：证出来的不靠它，第 16、17 条要过了 7 天才会发生。
- 只有中心里有的版本才算落地（kiface-b）：落地说明行指的版本中心里没有的，放进 `claims`，模型里这样的提交就是 `git` 提交。本机记录的版本不变。
- 同一个改动在本机一条在排（`free`）；内核原位换版本是另一个请求（第 3 条），模型里换成“旧的 `gone` + 新的排在后面”。
- 服务器主干可以被 git 退回到任意更早的地方（`rewind`），丢掉的是旧主干有、新主干没有的提交（`rewound_tips` 指到的）。`aigit upstream reset` 把本机主干、拉回来的和见过的服务器主干一起设成服务器主干；直接 `git reset` 只动本机主干。
- 推主干送的是整个本机主干；服务器合并冲突就是这一步没走。
- 信用 `(信箱, 号)` 认，号不重用；服务器换了身份（S8）不建，在模型里就是换了一个信箱。

## 没建的

- **取消**：本机取消、转给服务器取消、晚了报警，`superseded` 记录和它的 600 秒宽限（`up/requests/settle.rs`）。取消、撤回、退回不是 `reject`：取消要按请求号找到服务器上那条、还在排才取消，晚了以服务器主干为准；模型里只有服务器那边的条目被新版顶替（`gone`）时本机收尾成 `canceled`。
- **原位换版本**：本机原位换版本时的请求号、服务器上的新旧两条，只按“旧的 `gone`、新的另排”建。
- **`recover_waiting` 只建了一半**：`state.db` 整行丢了时按本机还在排的条目重建成 `sending`（`recover`），重建时读本机中心的其他字段不建。
- **`bootstrap_open`**、**`noop`**（空改动）、**`pre_land` 的并发**（几个 hook 进程同时问同一条）：模型里 `preLand` 是一步。
- **会话**：`stale_session` 按代数拒收旧连接的写请求；旧连接派生的子进程晚到落库。模型里每一问是一步，没有晚到的旧消息；实现靠会话代数和 `superseded` 宽限期挡住，模型没证这两样。
- **撤回、回滚的发起**：服务器撤回（`revert`）建了，回滚到某个版本（rollback）不建；本机看到撤回后的收尾建了（S7）。
- **活性只证了信**：`mail_settles`。请求的活性没证，卡在：服务器要不要落、要不要退回是对手说了算（模型里没有服务器公平地处理队列的前提）；`settling` 要本机中心跟上服务器主干，本机主干带着没推上去的提交时跟不上（`follow` 要求包含）；`rewound`、`apart` 要人处理。`s7_ends_and_retries` 跑出一条能结束的路。
- 事件读到哪（第 6 条）：模型里不读事件，往下拿的都从服务器现在的状态拿。

## 改了的

上一轮的请求号表、`Cfg.codeSeen`、`known`、`enqueued_once`（本机请求最多进服务器队列一次）去掉了：实现现在靠请求号认（内核永久记在 `queue.request_id` 上），模型照这样认；`enqueued_once` 没有内核 7 天的回答记录就不成立（`lost_answer_merged_requeued`），换成 `one_queued`。“实现里没有能在网络里放很久的旧消息”这句不对：旧连接的写请求、旧连接派生的子进程都可能晚到，实现用会话代数和宽限期挡，模型不建（上面“会话”）。
