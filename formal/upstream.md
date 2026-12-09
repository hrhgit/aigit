# 多机同步的模型（`AigitFormal/Upstream/`，对的是 `docs/plus/upstream/`）

照插件现在的做法（`aigit-plus/aigit-upstream`，upreq、upwire 之后）建模，模型怎么记的写在 `Model.lean` 开头，类型在 `Types.lean`。服务器上：主干、队列表（每条记创建它的请求、所有拿到它的请求 `who`、撤回了的 `wd`，即内核的 `asked`，永久留着）、内核 7 天的回答记录、git 退回丢掉的提交（`rewound_tips`）、每台机器的会话代数、路上的写、警报 `apart:<m>` 和 `client_apart:<m>`、每台机器的信箱（带代号）。机器上：本机中心（主干、排队条目、下一个号）；`state.db` 只有两张交接表 `want_cancel`、`denials`，加警报和还没报的信；一个引用 `refs/aigit/upstream/main`（`smain`）；内存里在跑的信。

客户端不再为每个请求记一行：每次同步都读两边内核现在的状态来对（`up/requests/reconcile.rs`），请求号是本机条目算出来的（`⟨m, e⟩`）。对的三段各是一个独立动作：`phA`（列服务器上还活跃的、取消该取消的）、`phB`（服务器不认得的送出去）、`phC`（服务器办完的收尾、写 `denials`），能任意交错、丢回答、在中间被杀。`pre-land` 的 `stage: "land"` 只读 `denials`；`stage: "cancel"` 有 `denials` 就放行，否则 `hello` 后按请求号在服务器上撤回。来往都是机器发起的一问一答，回答可以丢（`got`）；服务器先查会话再写，查和写是两步（`checkFly`、`commitFly`）。`Cfg` 打开设计允许出的错（`localLand`、`forge`、`dbLoss`、`kill`、`srvLoss`），或放回一种做法作对照（`noBase`、`noTips`、`noSession`、`firstOnly` 只按第一个请求号认、`refFirst` 先移引用后写警报，以及 upfence、upwire3、upreq2 之前的 `noFence`、`noLock`、`resendDenied`、`sessLt`、`envCancel`）。取消、晚写、会话和拒绝单独写在 [`upstream-cancel.md`](upstream-cancel.md)。

## 这一轮改的

| 改的部分 | 照的实现 | 模型里 |
|---|---|---|
| 客户端无状态 | `reconcile.rs` 三段；`outcome.rs` `cancel_on_server`、`settle_action`；`local/mod.rs` `prune_denials` | 删了每请求的行、`superseded`、宽限期；`want`、`den` 两张表；`phA`/`phB`/`phC` |
| `dbLoss` | `state.db` 断电丢最后几次写 | 只丢 `want_cancel`、`denials` 的行和信的记录（`lose`、`loseMail`） |
| 内核 `asked` | `request/asked.rs` `check_cancel`、`mark_withdrawn`、`list_by_prefix`；`commit_cancel_request` | `who`/`wd`；`withdraw` 只撤这一个请求，全撤完且没开始才取消；`entryOf` 先按 `who` 找、再查 7 天记录；`active` 是在排、没撤回 |
| `client_alarms` | `server/mod.rs` `report_client_alarms`、`sync_client_apart_alarm`；`hello` 带警报 | `reportAlarms` 是一次写（走会话检查）；`apart`、`capart` 分开记 |
| 单引用 | `up/mod.rs` `fetch_main` 先写 `rewound` 再 `update-ref`；`main()` 有 `rewound` 时不推，本机是引用祖先时清掉；`reset.rs` 清分叉警报 | `fetchMain m crash`、`rew`、`pushMain`、`reset` |
| 信箱代号 | `down/mail.rs` `stale_mailbox` → `drop_stale_box_results` | `MailSt.gen`/`cgen`、`newBox`、`stale` |

## 定理

| 文件 | 定理 | 意思 | 前提 |
|---|---|---|---|
| `Landed.lean` | `landings_only_by_server`、`landings_server`、`server_main_landings`、`landed_by_server`、`local_main_landings`、`local_main_ff` | (a) 落地只由服务器做；(b) 只有 `reset` 和 `git reset` 拿掉本机主干的提交 | `landed_by_server` 要 `localLand`、`forge` 关 |
| `Mail.lean`、`MailLive.lean` | `mail_at_most_once`、`mail_aborted_started`、`mail_finished_ran`、`mail_done_ran` | (c) 信最多跑一次，报成中断/跑完的确实开始/跑完过 | 无 |
| | `mail_not_lost` | (c) 当前信箱（`cur`）里的信不无声地丢 | 只在一个信箱里，见下 |
| | `mail_aborted_stays`、`mail_settles` | (c) 报成中断的留着；服务不被杀、信箱不换时信会走完 | 信箱不换 |
| `Request.lean` | `request_kept` | (d) 本机请求不消失、不换改动和版本 | 无 |
| `ReachesStep.lean` | `request_reaches` | (d) 阶段 B 送出、收到回答：服务器按请求号找得到一条在排、同改动同版本的；或被判太旧、`denials` 记 `older` | `firstOnly` 关 |
| | `rejected_by_server` | (d) `denials` 里的 `rejected` 对的是服务器退回的、本请求拿到的、同版本的条目 | `firstOnly` 关 |
| `Rewind.lean` | `no_push_dropped`、`dropped_stays_out`、`push_keeps_base` | (e) 单引用下退回丢掉的提交回不到服务器主干，推不撤掉别人拉回去的 | `noTips` / `noBase` 关 |
| | `alarm_before_ref`、`rewound_no_push` | (e) 先写警报后移引用，中间被杀也不会引用动了警报没写；有警报不推 | `refFirst` 关 |
| `Once.lean` | `one_queued`、`lands_once` | (f) 每个改动最多一条在排；每条最多落一次 | 无 |
| | `db_loss_queued_once` | (f) `state.db` 怎么丢、阶段 B 重送几次，一个请求最多是一条的请求者，最多一次落地是它要的 | `firstOnly` 关 |
| `Withdraw.lean` | `withdraw_keeps_others`、`cancel_keeps_others`、`withdraw_last_cancels` | (g) 撤回只撤自己，别的没撤的请求者还在、条目状态不变；最后一个撤才取消 | `cancel_keeps_others` 要 `firstOnly` 关 |
| | `cancel_ends_request` | (g) 服务器答“取消办完”后，这个请求哪里都不再活跃 | `firstOnly` 关 |
| | `stale_alarm_clear_refused` | (g) 等到同机更新的 `hello` 之后的写（含清警报的 `client_alarms`）被会话检查拒掉 | `noSession` 关 |
| `LiveRound.lean` | `request_settles`、`final_agrees` | (h) 活性，见下；结束时说的和服务器对得上 | `firstOnly` 关；`final_agrees` 另要 `localLand`、`forge` 关 |
| `Unwanted*.lean`、`AlarmKept.lean` | `no_unwanted_landing`、`withdrawn_never_requester`、`canceled_denial_ended`、`cancel_redone`、`push_alarm_stales_writes` | (h) `pre-land` 放行了取消或不放行的请求不被落地；进了 `withdrawn_requests` 的永远进不了队；新报的 `apart` 不被路上的旧写抹掉 | 见 [`upstream-cancel.md`](upstream-cancel.md) |

`no_unwanted_landing` 上一轮的两个反例（第 21、22 条）在 upfence 之后不再成立，现在只在对照开关下跑；`serve` 查过之后被杀、`server.db` 丢了时它不成立（第 24、25 条）。

## 请求的活性（`request_settles`）

任何可达状态里，机器 `m` 的本机条目 `e` 还在等、这台机器同步过（`Synced`：本机主干只有服务器主干有的提交）时，跑一轮 `round m e = [phA, phB, fetchMain, follow, phC, preLand]`（每问都收到回答），条目就结束了（`Final`：不再等）；或者请求在服务器上一条还在排、没撤回的条目里，这时服务器不管怎么判它（`Decides`：落地、退回、没东西可落），再跑一轮就结束。第二轮靠：判过的条目不会回到队里（`settled_run`），请求一直是这条的请求者（`who_run`），一个请求最多是一条的请求者（`InvW.one`）。`Synced` 回不来时（推被拒）条目一直等（`unsynced_stuck`），`aigit upstream reset` 后结束（`unsynced_reset_ends`）。

## 反例

保留的，开关仍对着一个真实的取舍（`Counter.lean`、`CounterCancel.lean`，都用 `decide` 跑）：

| 定理 | 跑出的 |
|---|---|
| `s5_undone_without_base` / `s5_kept_by_base` | `noBase`：不带基时退掉的提交被推回去（S5） |
| `unseen_undone_without_tips` / `unseen_kept_by_tips` | `noTips`：没拉到就被退掉的提交，靠 `rewound_tips` 拒收 |
| `ref_first_brings_back` / `alarm_first_kept` | `refFirst` + `noTips`：先移引用、中间被杀，警报没写，推回了退掉的提交；先写警报就不推 |
| `stale_write_refused` / `stale_write_lands_without_session` | `noSession`：没有会话时取消之后的晚写进队落地 |
| `local_landing_refused`、`forged_landing_counts` | `localLand`、`forge`（M6、M7） |
| `lost_answer_merged_requeued` / `…_in_7_days` / `…_found` | `firstOnly`：第 17 条；只按第一个请求号认，过 7 天再排一次；按 `asked` 认得出 |
| `mail_aborted_not_run`、`mail_aborted_ran`、`mail_db_lost_not_rerun` | 被杀、`dbLoss`：报中断，不跑第二次 |
| `mail_new_box_drops_results` | 信箱换了：跑完的信不再报，见下 |
| `s7_ends_and_retries`、`rewound_revert_kept_by_check` | 落了又撤回结成不放行；撤回被退掉时等着，`reset` 后已落地（第 18 条，无开关） |
| `cancel_late_told`、`merged_cancel_keeps_other`、`merged_all_withdraw_cancels` | 晚了报 `late`；合单取消只撤自己，全撤才取消 |
| `late_write_*`、`older_*`、`alarm_clear_*`、`orphan_*`、`unlocked_*`、`wanted_cancel_*`、`stale_alarm_*`、`deny_cancel_*`、`env_cancel_run` | 第 21–26 条和 upfence、upwire3、upreq2 两边，见 [`upstream-cancel.md`](upstream-cancel.md) |

删掉的（机制已经没了），一条一行：

| 删的 | 原来跑出的 | 现在由谁排除 |
|---|---|---|
| `s1_old_takes_rejected` / `s1_fixed`（`oldAsk`） | 按改动最后一条请求认，新请求拿到旧的退回 | 不再按改动认，只按请求号：`request_reaches`、`db_loss_queued_once` |
| `rewind_undone_by_old_seen` / `rewind_kept_by_seen`、`git_reset_undone_by_old_seen` / `git_reset_kept_by_seen`（`oldSeen`） | 第 14 条：`seen` 不跟上时第二次退回被撤掉 | `seen` 删了，只剩一个引用：`no_push_dropped`、`dropped_stays_out`、`alarm_before_ref` |
| `s7_stuck_without_settle`、`s7_rewound_ends`（`noSettle`） | 落了又撤回、不收尾时一直等 | 收尾是阶段 C：`request_settles` |
| `db_loss_old_queued_twice` / `db_loss_recognized` | 第 15 条：丢了 `sending` 后被退回的又排一次 | 没有行了，按 `asked` 认：`db_loss_queued_once` |
| `db_loss_queued_twice_overtaken`、`db_deleted_queued_twice_overtaken`、`…_in_7_days`、`…_by_id`（`newById`、`oldRebuildNew`） | 第 16 条：`new` 行只看最后一条请求 | 同上：`db_loss_queued_once` |
| `rewound_revert_told_reverted`（`settleCheck`） | 第 18 条：撤回被退掉后误判撤回 | 阶段 C 只在服务器主干上没有这一版时判撤回：`rewound_revert_kept_by_check`（没有一般定理） |
| `late_write_lands_without_grace` / `late_write_caught_by_grace`（宽限期） | 过了会话检查的晚写，宽限期内能抓到 | 宽限期删了；晚写由写锁和 `withdrawn_requests` 排除：`no_unwanted_landing`、`withdrawn_never_requester` |
| `merged_cancel_lands` / `merged_cancel_refused`（`oldMergedCancel`） | 第 19 条：取消合单条目谎报取消 | 撤回只撤自己：`withdraw_keeps_others`、`cancel_keeps_others` |
| `db_loss_new_cancel_lands` / `db_loss_rebuild_sending_cancels`（`oldRebuildNew`） | 第 20 条：删库后取消只在本机 | 没有行了，取消总按请求号问服务器：`cancel_ends_request` |
| `invC_reach` | `canceled` 的行，本机条目已结束 | 没有行了，不需要 |

## 信箱换了

服务器换了身份（`mail.db` 重建）时信箱是新的、代号变了（`newBox`）。客户端带着旧代号去取或报，服务器答 `stale_mailbox`，客户端丢掉为旧信箱记的一切（`drop_stale_box_results`），接着用新信箱。旧信箱里跑完、跑了一半的信不再报，也不会再跑（`mail_new_box_drops_results`）。这是设计：旧信箱和它的信跟着旧服务器一起没了，新服务器上没有这些信，没处可报。所以 `mail_not_lost` 只说当前信箱（`cur`，换箱时清空）里的信；`mail_aborted_stays`、`mail_settles` 前提里写明信箱不换。

## 前提

- 服务器交出去的东西交之前已经落盘，服务器崩溃等于停一会儿。7 天回答记录的过期是对手的动作（`expire`），路上还有这个请求的写时不过期。
- 只有中心里有的版本才算落地（kiface-b）。原位换版本是新条目（`replace`），换之前先问插件的取消（`ask_replace_holders`）。
- 服务器主干可以被 git 退回到任意更早处（`rewind`），也可以回滚（`rollback`）。推送的是整个本机主干；合并冲突就是这一步没走。
- 信用 `(信箱, 号)` 认，号不重用。

## 没建的

- **服务器换了身份时请求这边（S8）**：模型里服务器只有一个队列表；信这边建了（换信箱）。
- **`bootstrap_open`、往下拉别的机器的改动**：不建往下拉改动这一方向。
- **`pre-land` 一个阶段内部的交错**：每个阶段是一步，和同步、别的阶段任意交错；取消阶段读拒绝和去服务器之间的空当是 `askRace`，更细的没建。
- **`denials` 写下后的 `retry`**：实现写 `denials` 后立刻让内核重问 `pre-land`（`up/requests/mod.rs`）；模型里 `preLand` 是对手何时调都行的独立动作。
- **旧请求号（`legacy_request_id`）**：过渡代码，不建。
- 事件读到哪：模型里不读事件。

## 改了的

- `request_reaches` 的结论从“行变成 `sent i`”改成“服务器按请求号找得到一条在排的”（没有行了）；“这一版已落、去收尾”那一支移到前提（阶段 B 看到版本已落就不送）。
- `rejected_by_server` 的前提从行状态改成 `denials` 里的 `rejected`，结论加上本机条目同版本。
- `request_settles` 的 `Final` 只剩本机条目不再等（没有行了）；一轮是对的三段加拉、跟、`pre-land`；第二轮的前提从“行是 `sent i`”改成“服务器按请求号找到的、在排的那条”。
- `no_push_dropped`、`dropped_stays_out` 的陈述没变，模型里 `seen` 没了、只有一个引用，`fetchMain` 能在两次写之间被杀。
- `mail_not_lost` 从“发出的信”改成“当前信箱里的信”，`mail_aborted_stays`、`mail_settles` 加了“信箱不换”。
- `one_queued`、`lands_once` 不变；整张表一步怎么变归到 `TabStep.lean`（`tab_step`），`Rewind`、`Once`、`LiveRound` 共用。
