# 叫醒闲着的会话

agent 一轮做完停下来之后，hook 不会再被叫到。之后新来的要它办的事（别的插件经
`tell --todo` 交的话、事件刷新出来的和主干冲突或落地没落成），如果什么都不做，
只能留到人下次发话时才送出去。

叫醒（`wake`）补上这个空档：agent 闲着的时候，有了要它办的事，插件从外面给它开一轮，
把话交过去。交的内容、挑哪些话、交完怎么记，都和回合结束完全一致。

## 什么时候叫、交什么

- **只在闲着时叫。** 状态用 `IdleState::Idle { since, confirmed }` 表示
  **闲着（已确认／未确认）**。主 agent 回合结束满足五条才记为闲着：
  1. 分类为 `TurnDisposition::Complete`（已确认闲着，`confirmed: true`）或
     `TurnDisposition::Unverified`（未确认闲着，`confirmed: false`）；
     `WaitingBackground` 与 `Failed` 保持 `Busy`。
  2. 没有因为续行（`continued: true`）跳过仍未送出的待办（防循环叫醒）。
  3. 回合结束 `publish` 成功。
  4. 插件回复 `Reply::Nothing`（没让它接着做）。
  5. 会话未结束。
- **已确认与未确认的区别**：只有 `wake_checks_idle`（外部宿主为 `wake.checks_idle`）为真的宿主（叫醒时会核对对方确实
  闲着，或把消息排到本轮结束后，如 Claude Code、Codex、dsh）才在“未确认的闲着”时叫醒；
  可能插进忙会话的宿主（如 `agy`）只在“已确认的闲着”时叫。
- **何时不再闲着**：之后只要再跑进入 `session::enter` 的任意 hook（除短路普通 `BeforeTool`
  与 `foregroundHold = 0` 外的全部时刻，含子 agent）或会话结束，立刻翻回 `Busy`。
  - **为什么忙时不叫**：从外面给忙会话发消息会在工具调用间插话，打乱上下文。
    忙时来的话照原规则改到挂着的文件时说，或等回合结束交。
- **两个触发点**：`aigit agent tell` 记下或确认一句话之后（`--clear`、`--checking` 不触发）；
  `on-event` 给有关目录落盘更新后，仅对满足空闲条件且有未完成待办（`!note.finished()`）
  或 `wake_dirty` 的目录触发（并发上限 8，单目录失败不阻断其它目录；重发已处理批次
  `all_seen` 直接跳过）。
- **交什么（同回合结束）**：先在有事件记号时刷新一次；只挑主 agent 名下和无归属的、
  未说过的待办；前提未确认的话不交；附注不交；没话就不发请求也不改空闲状态。
- **开关**：git 配置 `aigit-agent.wake`（默认 `true`），设 `false` 可关掉。
- **宿主接口**：内置四家均已接入，明细见 [hosts/README.md](hosts/README.md)；它们提供
  `wake_address` / `wake_address_with_prev`（按目录保存，换会话或结束时清零）和 `wake`
  （接收会话号、工作目录、口令、地址与正文）。外部宿主子插件在会话绑定中声明 `wake` 能力与
  `wake_witness.address`，由底座核对本地登记与程序文件身份后调 `<program> wake`
  （仅传 `version`/`id`/`session`/`dir`/`address`/`text`，不传内部口令或数据目录，
  也不改投其他宿主或查 `PATH`），完整协议见 [host-wire.md](host-wire.md)。

## 叫醒成功与失败

- **在途去重与新鲜度**：放开目录锁调宿主 `wake` 前，给挑中的待办挂短暂在途锁
  （`waking_until`，30 秒），防止并发 hook 重送；重锁记结果前核对会话代际 `session_gen`、
  会话号、`session.ended.is_none()`、待办指纹与租约，以及单调 `hook_seq`。
- **成功（`Delivered`）**：清在途锁，交出去的话标为完成，撤掉 `wake_failed` 警报，仅在
  `hook_seq` 未前进时翻回 `Busy`，记下 `woken = {at, ok: true, why: ""}`。
- **明确失败（`Failed`）与 4 轮上限**：清在途锁，保留待办（`wake_unconfirmed: false`）与空闲状态（可重试），记下
  `woken = {at, ok: false, why}`（在 `aigit agent status` 可见）。外部宿主在调用前即被拒（未登记、程序路径或
  `file_stamp` 已变更、检测到 `AIGIT_AGENT_HOST_CALL` 同层递归、请求超过 4 MiB 上限）时不启动适配器，直接归
  `Failed`；适配器正常退出（退出码 `0`）并返回合法 v1 JSON 对象 `outcome: "failed"` 时亦归 `Failed`
  （`message` 为空时由底座补非空原因）。并发重标导致连续 4 轮（`MAX_WAKE_PASSES`）仍未收敛时，清掉
  `wake_dirty` 并挂 `wake_failed` 警报。叫醒失败不影响 `tell`/`on-event` 退出码。
- **外部宿主未确认（`Unconfirmed`）**：外部适配器一旦进入调用，只要返回 `"uncertain"`，或发生 5 秒超时（杀整个进程组）、
  非零/异常退出（即使标准输出已打印 JSON）、返回空输出/残缺 JSON/多值/非 JSON 对象（含位置数组）/缺必填字段/
  `version` 或 `id` 不匹配/未知 `outcome`（以及通过 `file_stamp` 后极少数 `spawn` 失败，因底层 `invoke` 不区分启动前错误，保守归此类），
  均按 `Unconfirmed` 处理——清在途锁、**留住待办**并置 `wake_unconfirmed: true` 与 `due_next_turn: true`，
  `hook_seq` 未前进时翻回 `Busy` 并记 `woken.ok = false`（理由非空）。系统不会盲目再次启动适配器（即使并发
  `wake_dirty` 或之后重新空闲也不再自动叫醒该待办），也不会改投其他宿主或转给其他会话（在途换会话/结束时旧结果按
  `session_gen` 丢弃）；该待办留待原会话下一次正常 hook（如 `TurnStart`/`BeforeModel` 带 `context`，或
  `TurnEnd` 带 `continue`）送出并经回执确认。
- **内置四家路径对照**：
  - `agy`、`dsh`（本机 TCP）：完整写出请求后读回复超时（3 秒）按 `Uncertain` 处理——将本次挑中的待办标为完成并
    （`hook_seq` 未前进时）翻回 `Busy`、记 `woken.ok = false`，防重复执行（并发新到待办保留）；连接前失败、显式拒收、
    对端关闭（EOF）或无法解析响应按 `Failed` 处理。
  - `claude`（本机 Unix socket 单向写入）：核对会话空闲失败或写入出错按 `Failed` 处理，写完即 `Delivered`。
  - `codex`（子进程 `codex queue`，10 秒超时杀进程树）：退出码 `0` 为 `Delivered`，锁校验失败、找不到命令、超时或非零退出均按 `Failed` 保留待办与空闲态（不置 `wake_unconfirmed`）。

## 口令（`token`）与启动 `agy`

`agy` 在本机起 HTTP 服务：插件优先从 `artifactDirectoryPath` / `transcriptPath`
推导 `<app_data_dir>`（推不出退回 `$HOME/.gemini/antigravity-cli`），扫 `<app_data_dir>/log/`
最新 50 个日志（目录基名为 `antigravity-cli` 时只看 `cli-*.log`，其余扫 `*.log`；
每文件读头 128 KiB 找 HTTP 端口、大日志补读尾 1 MiB 找会话号，总预算 8 MiB，忽略 HTTPS），
首次找到后缓存在 `session.wake_to`，连不上再重扫。发消息需带 CSRF 口令。

插件按仓库保管口令（`.git/aigit/agent/wake-token`，32 字节随机十六进制，Unix 权限 `600`）：

```sh
aigit agent wake-token         # 输出一行口令
aigit agent wake-token --json  # {"ok":true,"token":"..."}
ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token) agy
```

没带该环境变量启动也能正常用 hook，只是闲着时叫醒会被 `401` 拒绝（仓库尚未生成口令文件
时直接记失败，不偷偷新建），话留到下一轮。同一 `agy` 进程跨多个独立仓库时，只有传入对应
仓库口令的那个仓库能通过校验。

## 局限

- **无常驻程序**：前提等待到期后若无新 `tell` 或事件，不定时叫醒，话留到下次触发。
- **排队超时不叫醒闲着会话**：`queue_alarms` 改为在读时现算（无 `queue_alarm` 事件），`aigit-agent` 在 hook 刷新时读 `aigit status --json` 挂附注，不再单独叫醒空闲会话（会话下次动时看到，`aigit status` 与网页照常显示）。
- **普通 `BeforeTool` 热路径短路**：为保 1–2 ms 零锁开销，普通非占位 `BeforeTool`
  （及 `foregroundHold = 0`）不进 `session::enter`、不翻 `Busy`，直到 `AfterTool` 才翻回；
  `claude`/`dsh` 借 `wake_checks_idle` 核对空闲，`agy` 借 `PreInvocation` 先翻 `Busy`。
- **与人同时发话竞争**：用户在叫醒瞬间同时发消息时，叫醒的话可能插进刚开的这一轮。
- **`agy` 未公开接口**：走本机 `SendUserCascadeMessage`（`DELIVERY_STRATEGY_WHEN_IDLE`）
  与日志随机端口；宿主升级若改协议，只降级为下一轮送达，不丢话。
