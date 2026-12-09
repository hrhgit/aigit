# 叫醒闲着的会话

agent 一轮做完停下来之后，hook 不会再被叫到。之后新来的要它办的事（别的插件经 `tell --todo` 交的话、事件刷新出来的和主干冲突或落地没落成），如果什么都不做，只能留到人下次给它发话时才送出去。

叫醒补上这个空档：agent 闲着的时候，有了要它办的事，插件从外面给它开一轮，把话交过去。这等于把回合结束时那次交话推迟到话来的时候——交的内容、挑哪些话、交完怎么记，都和回合结束一模一样，只是换了一个入口。

## 什么时候叫、交什么

- **只在闲着时叫。** 主 agent 的回合结束满足五条才算闲着：宿主没说这一轮出了错、被打断或还有后台的活（`settled` 不是 `false`）；没有因为续行（`continued: true`）跳过仍未送出的要它办的事（免得兄弟目录推进主干又立即把它叫醒循环）；回合结束记版本（`publish`）成功；插件回的是 `Nothing`（没让它接着做）；会话没结束。宿主说不清（`settled` 未知）时记成“不确定的闲着”，只有自己的 `wake` 会核对对方确实闲着（或者把话留到这一轮做完）的宿主（`wake_checks_idle`）才在这时叫；会插进忙着的会话的宿主（如 agy）只在宿主明确说完了（`settled == true`）之后叫。之后这个目录只要再跑进入 `seen()` 的任意 hook（即除短路普通 `BeforeTool` 与 `foregroundHold = 0` 外的全部时刻，包括子 agent 的；详见下文局限）或者会话结束，就不再算闲着。
  - **为什么忙时不叫。** 对正在干活的会话从外面发消息，会在工具调用之间插进去，agent 会丢下手上的任务转去办，上下文也乱了，违反“不插话”的规则。忙时来的话照原规则走：改到挂着的文件时说，或者等这一轮做完再交。
- **两个触发点：** `aigit agent tell` 记下或确认了一句话之后（`--clear` 和 `--checking` 不触发）；`on-event` 给有关目录落盘更新之后，仅对**满足空闲条件且确实挂着未完成待办（`!w.finished()`）或 `wake_dirty`**的目录触发叫醒（0 待办空闲目录不进叫醒流程，并发上限 8 且受总时限约束，单目录失败不阻断其他目录；内核重发已处理过的同一批事件 `all_seen` 时直接跳过，不重写 `stirred`、不做无新事件 `fsync`）。
- **交什么（同回合结束）：**
  - 目录有事件记号时先刷新一次，让和主干的冲突、落地没落成变成要说的话；
  - 只挑主 agent 名下和还没归属的、一次都没说过的要它办的事；
  - 前提还没确认的话（见 `premise.md`）不交，等说话的插件确认时 `tell` 会再叫一次；
  - 知道就行的附注不交；
  - 没有要交的就不发请求，也不改空闲状态。
- **开关：** git 配置 `aigit-agent.wake`（默认 `true`），设为 `false` 可以关掉。
- **宿主支持：** 通过统一的宿主 `wake` 接口实现；还没接的宿主直接跳过，话照旧留到下一轮。目前四家都接上了：`agy` 走本机 language server 的 HTTP 接口（端口首次查到后缓存在 `session.wake_to`，口令见下文）；Codex 在有持久化 `sessions/` 且线程活着时用 `codex queue` 交过去（`--ephemeral` 明确报叫不醒，见 `hosts/codex.md`）；dsh 由桥接在本机随机端口收请求、会话 `idle` 时调 `followup`（见 `hosts/dsh/wake.md`）；Claude Code 用 hook 环境里的跨会话收件套接字和口令，先直接按文件名查 `${CLAUDE_CONFIG_DIR:-~/.claude}/sessions/<stem>.json`，未命中再无数量上限扫描 `*.json` 核对会话号和 `idle` 状态再发（见 `hosts/claude.md`）。
  - 宿主接口两个方法：`wake_address` / `wake_address_with_prev` 在主 agent 的 hook 里读出以后叫醒要用的地址（套接字、宿主家目录、缓存端口之类，插件只存不解释，按目录记最新的一个，换会话和会话结束时清掉）；`wake` 收到会话号、目录、口令（有才给）、记下的地址和要交的话，自己去开一轮。用不着口令或地址的宿主不看它们。

## 叫醒成功与失败

- **在途去重与新鲜度：** 放开目录锁调用宿主 `wake` 前，给挑中的待办挂上短暂的在途租约（`waking_until`），防止并发 hook 重复送出同一条话；重锁记结果时核对会话号、`session.ended.is_none()`（叫醒 I/O 期间若收到 `SessionEnd`，只清租约，不标待办完成也不写 `woken`）与单调 `hook_seq`（避免同秒内新回合被误清 `idle`）。
- **成功：** 清掉在途租约，交出去的话照回合结束那样记成完成，撤掉 `wake_failed` 警报，仅在 `hook_seq` 未前进时清掉空闲标记（紧接着再来的话不会重复叫醒），状态里记下 `woken = {at, ok: true, why: ""}`。
- **失败与 4 轮上限：** 清掉在途租约，话原样留着，空闲标记保留（之后再来的话还会再试），状态里记下 `woken = {at, ok: false, why}`，在 `aigit agent status` 里看得到。如果并发刷新/重标导致连续 4 轮（`MAX_WAKE_PASSES`）都未能收敛，清掉 `wake_dirty`（不把脏标记滞留盘上）并记一条 `wake_failed` 警报（下次 hook 或叫醒成功自动撤掉）。叫醒失败不影响 `tell` 和 `on-event` 的输出和退出码，话照旧留到下一轮。

## 口令与启动 `agy`

`agy` 进程在本机开了一个 HTTP 服务：插件在 `SessionStart`/`TurnEnd` 时优先从 `artifactDirectoryPath`/`transcriptPath` 推导出 `<app_data_dir>`（找不到时回退到 `$HOME/.gemini/antigravity-cli`），扫 `<app_data_dir>/log/` 下按修改时间从新到旧最多 50 个日志（目录基名为 `antigravity-cli` 时只看 `cli-*.log`，其余目录看 `*.log`，每文件限读头部 128 KiB 找 HTTP 端口、大日志补读尾部 1 MiB 找会话号，单次总扫描预算 8 MiB，忽略 HTTPS 端口），**首次找到端口后记进 `session.wake_to`**（JSON `{app_dir, port}`）。后续叫醒直接用缓存端口；连接失败时再重新扫日志取新端口。发消息需要带 CSRF 口令。

因为 `agy` 既不会把随机生成的口令交给 hook（实测 wave4 全部 69 份真实载荷均不含口令或端口），也不会把口令写进 `cli-*.log`，插件自己给每个仓库保管一个口令（存在 `.git/aigit/agent/wake-token`，所有工作目录共用，首次取用时生成 32 字节随机十六进制，Unix 上权限为 `600`）：

```sh
aigit agent wake-token         # 输出一行口令
aigit agent wake-token --json  # {"ok":true,"token":"..."}
```

启动 `agy` 时把这个口令传进环境变量：

```sh
ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token) agy
```

没带这个环境变量启动的会话也能正常用 hook，只是闲着时发话会被 `401` 拒绝（或者仓库还没生成口令文件时直接记失败，不偷偷新建），话照旧留到下一轮。

- **口令作用域差异**：`ANTIGRAVITY_SERVER_CSRF_TOKEN` 是按 `agy` 进程传入的，而 `.git/aigit/agent/wake-token` 是按仓库保存的。同一个 `agy` 进程先后操作多个独立仓库时，只有传了对应仓库口令的那个仓库能通过校验，其余仓库会收到 HTTP `401` 并退回下一轮送达（插件侧无法从外部反查进程的 CSRF 口令，跨仓如需都可叫醒，需分别在对应仓库口令下启动或手动对齐两仓的 `wake-token`）。

## 局限

- **没有常驻程序：** 带前提的话等待确认到期时，如果之后没有新的 `tell` 或事件进来，不会主动定时叫醒，话照旧留在下一轮或到期后的下一次触发里说。
- **普通 `BeforeTool` 热路径短路：** 为保住工具调用前 1–2 ms 零锁开销，普通非占位 `BeforeTool`（及 `foregroundHold = 0`）不进 `seen()`、不重置 `idle`，直到 `AfterTool` 才翻回 `Busy`；`claude`/`dsh` 借 `wake_checks_idle` 实查进程空闲状态、`agy` 借 `PreInvocation` 先翻 `Busy` 缓解这一窗口。
- **和人同时发话撞上：** 如果用户在插件发请求的那一瞬间刚好也给 `agy` 发了消息，叫醒的那句话可能会插进人刚开的这一轮里。
- **依赖 `agy` 没公开的本机接口：** 发消息走的是本机 language server 的 `SendUserCascadeMessage`（`DELIVERY_STRATEGY_WHEN_IDLE`）和日志里的随机 HTTP 端口。`agy` 升级后接口或日志格式可能变化；变了就是叫不醒，状态里会记下失败原因，行为退回原来的做法（话留到下一轮），不丢话也不影响正常干活。
