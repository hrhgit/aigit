# 多机同步：取消、晚写和会话（upfence、upwire3、upreq2 之后）

[`upstream.md`](upstream.md) 的一部分，讲 `pre-land` 放行了取消的请求会不会被落地（`no_unwanted_landing`）。模型照 upfence（`59416c13f`、`6e18bfb0b`、`2a5fa82d0`）、upwire3（`d369d1db3`）、upreq2（`458d94d10`）落地后的代码；每个旧做法留一个 `Cfg` 开关作对照，默认值是现在的代码。

## 这一轮改的

| 改的部分 | 照的实现 | 模型里 | 放回旧做法 |
|---|---|---|---|
| 内核 `withdrawn_requests` | `request/asked.rs` `mark_withdrawn_unqueued`、`is_withdrawn_unqueued`，`lookup` 答 `withdrawn`；`request/mod.rs` `commit_cancel_request` 取 `(None, Some(request))` | `St.wdn`；按请求号取消、查不到时记下（`cancelW`）；`enqR` 对记下的请求答 `withdrawn`；阶段 B 收到 `withdrawn` 结束本机条目 | `noFence` |
| 服务器写锁 | `server/mod.rs` `handle_in_session` 拿 `<m>.write.lock` 后 `check_session` 再写；`hello` 拿锁做 `sync_client_apart_alarm`、`next_session` | `checkFly` 查完就写，一步 | `noLock`：查、写两步（`checkFly`、`commitFly`） |
| 阶段 B 看拒绝 | `up/requests/reconcile.rs` 有 `denial_for` 的不再送 | `phB`、`sendLate` 要求没有拒绝 | `resendDenied` |
| 会话检查 `≠`（upwire3） | `server/session.rs` `check_session`：`epoch == cur` 才过，没有记录也拒 | `refused`：`ep` 为 0 或不等于当前 | `sessLt`：只拒更旧的（`<`） |
| 先写拒绝再本机取消（upreq2） | `up/requests/mod.rs` `cancel_local_entry`：`set_canceled_denial` 后经本机链接 `op: cancel`；`land.rs` 取消阶段见 `Canceled` 放行，落地阶段挂起 | `endL` 写 `canceled`；本机取消是之后的 `askCancel`（`preLand` 记成不放行，代码是挂起，两样都不落） | `envCancel`：同步带 `AIGIT_UPSTREAM_ALLOW_CANCEL` 的进程当场取消 |
| `serve` 查过之后被杀 | 锁随 `serve` 进程释放，它起的 `aigit request` 子进程之后照写 | `killServe`：过了检查的 `enqueue` 变成孤儿，之后任何时候 `commitFly` | `kill`（对手的能力） |
| `server.db` 丢 | `server_state.rs` `next_session` 没有记录时从 1 开始 | `srvLoss`：会话清零、两种警报清掉 | `srvLoss`（对手的能力） |
| `pre-land` 并发 | 取消阶段先不加锁读 `denials`、再拿 `pass.lock` | 每个阶段是一步，和三段任意交错；`askRace`：读时没有拒绝，同步写了拒绝后照样去服务器取消 | 无 |
| 同步先 `hello` | 每次同步、每次经服务器的取消先 `hello` | `phB`、`pushMain` 也换会话（`ep` 加一） | 无 |

阶段 B 对 `want_cancel` 的处理照 `send_one`：清掉 `want_cancel`，再 `cancel_local_entry`（模型里是 `endL`）。

## 定理

| 文件 | 定理 | 意思 | 前提 |
|---|---|---|---|
| `Unwanted.lean` | `no_unwanted_landing` | 本机条目被取消或不放行，或记了拒绝的请求，在服务器上只在它撤回了的条目里在排 | `Fenced`：`firstOnly`、`noFence`、`noLock`、`resendDenied`、`kill`、`srvLoss`、`noSession` 都关；`envCancel`、`sessLt`、`dbLoss`、`localLand`、`forge` 开关都行 |
| | `landed_only_withdrawn` | 同上，落地（`land`）只落在排的条目，这个请求在上面只是撤回了的 | 同上 |
| `UnwantedDeny.lean` | `withdrawn_never_requester` | 进了 `withdrawn_requests` 的请求永远不是哪条的请求者：孤儿写、没锁的晚写、丢库后的写都进不了队 | 只要 `firstOnly` 关 |
| | `ended_keep` | `Ended`（在 `withdrawn_requests` 里或是某条的请求者，在排或已落的条目上都撤回了）每一步都保持 | `firstOnly` 关 |
| | `canceled_denial_ended` | `canceled` 拒绝只写给服务器已结束的请求（`Ended`），或服务器从没收到的（`Unseen`：阶段 B 只在本机办的取消），这时路上它的写都已过期 | `Fenced` |
| | `cancel_redone` | `Ended` 的请求丢了拒绝、本机还在等：下一次阶段 C（有条目）或阶段 B（没有，版本没落）重新结束或写拒绝 | `firstOnly` 关 |
| `AlarmKept.lean` | `push_alarm_stales_writes` | 推被拒、报出 `apart:<m>` 的那一步换了会话，路上机器 `m` 的写（含清警报的 `client_alarms`）都过期，查时被拒 | `Fenced` |
| `Withdraw.lean` | `refused_ne_iff`、`refused_lt_iff` | `≠` 只放过编号等于当前会话的写；`<` 放过不比它小的 | `noSession` 关 |

证法（`UnwantedSafe.lean`）：`Marked`（本机条目取消、不放行，或有拒绝）的请求都 `Safe`：不在排（撤回的除外），且回不了队，因为它在 `withdrawn_requests` 里（内核拒），或已是某条的请求者（再送拿回那条），或路上它的写都比机器的会话旧（检查拒，`Stale`）。`safe_keep`：标过的请求，哪一步都不让它进队（阶段 B 不送有拒绝或已结束的；写锁下没有过了检查等着写的）。`marked_step`：每一步新标的请求都 `Safe`：经服务器取消的按 `cancel_ends_request` 的道理；阶段 B 本机取消或写 `older` 时它的 `hello` 让路上的写都过期；阶段 C 只对已出队或撤回了的写拒绝或结束；`pre-land` 只凭已有的拒绝放行或不放行。

## 各前提去掉会怎样（`CounterCancel.lean`，`decide`）

| 去掉的 | 反例 |
|---|---|
| `kill`（`serve` 查过之后被杀） | `orphan_lands_after_denial`、`orphan_lands_after_denied_cancel`、`orphan_lands_after_wanted_cancel`（第 24 条）；经服务器的取消挡得住：`orphan_write_fenced` |
| `noLock` | `unlocked_lands_after_denied_cancel`（同第 24 条）；`late_write_lands_unseen`、`late_write_caught_by_sync` 另要 `noFence`，只开 `noLock` 内核挡住：`late_write_fenced` |
| `noFence` | `orphan_write_lands_without_fence`、`stale_write_lands_without_session`（另要 `noSession`） |
| `resendDenied` | `older_resent_lands_denied` |
| `noSession` | `wanted_cancel_lands_without_session` |
| `srvLoss` | `wanted_cancel_lands_after_loss`（`≠`、`<` 都落，第 25 条） |

## 原来的反例

都还在，改成在对照开关下跑（这些开关是负责人要留的对照）：

| 反例 | 现在要的开关 | 现在的代码由谁排除 |
|---|---|---|
| `late_write_lands_unseen`、`late_write_caught_by_sync` | `noLock` + `noFence` | `no_unwanted_landing`；同一串动作在现在的代码下：`late_write_locked` |
| `older_resent_lands_denied` | `resendDenied` | `no_unwanted_landing`；`older_not_resent` |
| `alarm_clear_wipes_new_alarm` | `noLock` | `push_alarm_stales_writes`、`stale_alarm_clear_refused`；`alarm_clear_kept_by_lock` |
| `stale_alarm_after_loss_lt` | `sessLt` + `srvLoss` | 没有排除：`≠` 挡住这一个（`stale_alarm_after_loss_ne`），撞号的照样过（第 25 条） |
| `stale_write_lands_without_session` | `noSession` + `noFence`（原来只要 `noSession`） | `stale_write_refused`；只开 `noSession` 内核挡住：`stale_write_fenced_without_session` |

upreq2 两边：`deny_cancel_run`（阶段 A 经服务器取消、写 `canceled`，`pre-land` 凭它放行本机取消）、`env_cancel_run`（`envCancel`：当场取消）、`deny_cancel_lost_redone`（拒绝丢了，下一次同步从服务器的回答再写）、`deny_cancel_lost_unseen`（阶段 B 只在本机办的取消，拒绝丢了没人重写，请求被送出落地，第 26 条；`envCancel` 下条目已取消）。

## 前提

- 写锁下 `serve` 不在查过之后、写之前被杀（`kill` 关）；被杀时见第 24 条。
- `server.db` 不丢（`srvLoss` 关）；丢了见第 25 条。
- 拒绝只在断电时丢（`dbLoss`），断电同时结束读到它的 `pre-land`，所以“读到拒绝、拒绝丢了、再按读到的放行”不会发生；模型里放行取消和读拒绝是一步。

## 没建的

- 会话的 `instance_id`：`next_session` 记下它，`check_session` 只比代数。
- 阶段 B 见到拒绝时的收尾：代码对 `Rejected` 做 `retry`、对 `Canceled` 重跑 `cancel_local_entry`；模型里阶段 B 见到拒绝就跳过，靠 `cancel_redone`、`request_settles` 里的 `preLand` 收尾。
- `cancel_local_entry` 里写拒绝和本机取消之间的进程被杀（不断电）：拒绝还在，下一次同步重做，模型里本机取消就是之后的 `askCancel`。
- 拒绝的理由（`Rejected(reason)` 的文字）：模型只分 `older`、`rejected`、`noop`、`reverted`、`canceled`。

## 改了的陈述

- `request_reaches` 加了前提：没有拒绝（`s.den m e = none`）、不在 `withdrawn_requests` 里：阶段 B 不送有拒绝的，内核拒记下的请求号。
- `cancel_tab`、`cancel_keeps_others` 也管 `askRace`。
- `stale_alarm_clear_refused` 陈述不变，现在 `≠`、`<` 都成立；`Withdraw.lean` 开头不再说 `no_unwanted_landing` 不成立。
- `TabStep.Moves` 第三条从“出了队的还在队外”改成“出了队的状态不变”；`tab_stepP` 带上进队请求的来处（`Src`），`tab_step` 是它的弱形式。
- `request_settles` 陈述不变：一轮里阶段 A、B、C 写了 `canceled` 拒绝时，同一轮的 `preLand` 让条目结束。
