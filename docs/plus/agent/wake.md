# 叫醒闲着的会话

agent 一轮做完停下来之后，hook 不会再被叫到。之后新来的要它办的事（别的插件经
`tell --todo` 交的话、事件刷新出来的和主干冲突或落地没落成），如果什么都不做，
只能留到人下次发话时才送出去。

叫醒（`wake`）补上这个空档：agent 闲着的时候，有了要它办的事，插件从外面给它开一轮，
把话交过去。交的内容、挑哪些话、交完怎么记，都和回合结束完全一致。

## 什么时候叫、交什么

- **只在闲着时叫。** 状态用 `IdleState::Idle { since, confirmed }` 表示
  **闲着（已确认／未确认）**。主 agent 回合结束满足五条才记为闲着：
  1. 分类为 `TurnDisposition::Complete`（已确认闲着，`confirmed: true`），或
     `Unverified`、`WaitingBackground`（未确认闲着，`confirmed: false`）；`Failed` 保持 `Busy`。
     后台任务和模型工作分开看：后台还在跑只保留占位，模型停了就能收待办、能被叫醒。
  2. 没有因为续行（`continued: true`）跳过仍未送出的待办（防循环叫醒）。
  3. 回合结束 `publish` 成功。
  4. 插件回复 `Reply::Nothing`（没让它接着做）。
  5. 会话未结束。
- **已确认与未确认的区别**：只有 `wake_checks_idle`（外部宿主为 `wake.checks_idle`）为真的宿主（叫醒时会核对对方确实
  闲着，或把消息排到本轮结束后，如 Claude Code、Codex、dsh）才在“未确认的闲着”时叫醒；
  可能插进忙会话的宿主（如 `agy`）只在“已确认的闲着”且该主会话名下没有未结束的子 agent 时叫。
- **何时不再闲着**：之后只要主会话再跑进入 `session::enter` 的任意 hook（除短路普通 `BeforeTool`
  与 `foregroundHold = 0` 外的全部时刻）或会话结束，立刻翻回 `Busy`。子 agent 的 hook 与收尾
  不改主会话的空闲标记（防止主会话停下后子 agent 收尾把它误标成忙）；对 `wake_checks_idle`
  为假的宿主，只要名下还有未结束的子 agent 仍不会叫醒，等子 agent 收尾后再允许叫。
  - **为什么忙时不叫**：从外面给忙会话发消息会在工具调用间插话，打乱上下文。
    忙时来的话照原规则读到或改到挂着的文件时说，或等回合结束交。
- **两个触发点**：`aigit agent tell` 记下或确认一句话之后（`--clear`、`--checking` 不触发）；
  `on-event` 给有关目录落盘更新后，仅对满足空闲条件且有未完成待办（`!note.finished()`）
  或 `wake_dirty` 的目录触发（并发上限 8，单目录失败不阻断其它目录；重发已处理批次
  `all_seen` 直接跳过）。
- **交什么（同回合结束）**：先在有事件记号时刷新一次；只挑主 agent 名下和无归属的、
  未说过的待办；前提未确认的话不交；附注不交；没话就不发请求也不改空闲状态。
- **开关**：git 配置 `aigit-agent.wake`（默认 `true`），设 `false` 可关掉。
- **宿主接口**：随包四家与用户另行登记的外部宿主统一走宿主适配器协议，`aigit-agent` 不再内置叫醒实现
  （明细见 [hosts/README.md](hosts/README.md) 与 [host-wire.md](host-wire.md)）。适配器在正向 hook 的
  会话绑定中声明 `wake` 能力并通过 `wake_witness` 上报地址（`claude`/`codex`/`dsh` 内联 `address`，
  `agy` 用 `deferred` 配合按需 `wake_address` 查询缓存端口，按宿主和会话号分别保存 `wake_to`，各自结束时清零）。
  触发叫醒时，`aigit-agent` 核对协议版本与缓存登记（随包宿主回退同目录程序）后调用 `<program> wake`（仅传
  `version`/`id`/`session`/`dir`/`address`/`text`，不传内部口令或数据目录，也不改投其他宿主或查 `PATH`）。

同一目录里的每个空闲主会话按自己的地址和待办分别判断。另一个会话开场、压缩或结束不会取消在途叫醒。宿主返回后再核对原会话、代际和待办。压缩不开新回合，所以压缩前空闲的会话压缩后仍算空闲，照样叫醒。

## 叫醒成功与失败

- **在途去重与新鲜度**：放开目录锁调宿主 `wake` 前，给挑中的待办挂短暂在途锁
  （`waking_until`，30 秒），防止并发 hook 重送；重锁记结果前核对会话代际 `session_gen`、
  会话号、`session.ended.is_none()`、待办指纹与租约，以及单调 `hook_seq`。
- **成功（`Delivered`）**：清在途锁，交出去的话标为完成，撤掉 `wake_failed` 警报，仅在
  `hook_seq` 未前进时翻回 `Busy`，记下 `woken = {at, ok: true, why: ""}`。
- **明确失败（`Failed`）与 4 轮上限**：清在途锁，保留待办（`wake_unconfirmed: false`）与空闲状态（可重试），记下
  `woken = {at, ok: false, why}`（在 `aigit agent status` 可见）。外部宿主在调用前即被拒（未登记、协议版本不兼容、
  检测到 `AIGIT_AGENT_HOST_CALL` 同层递归、请求超过 4 MiB 上限），或进程启动失败，均归
  `Failed`；适配器正常退出（退出码 `0`）并返回合法 v1 JSON 对象 `outcome: "failed"` 时亦归 `Failed`
  （`message` 为空时由 `aigit-agent` 补非空原因）。并发重标导致连续 4 轮（`MAX_WAKE_PASSES`）仍未收敛时，清掉
  `wake_dirty` 并挂 `wake_failed` 警报。叫醒失败不影响 `tell`/`on-event` 退出码。
- **未确认（`Unconfirmed`）**：外部适配器启动后，只要返回 `"uncertain"`，或发生 5 秒超时（杀整个进程组）、
  非零/异常退出（即使标准输出已打印 JSON）、返回空输出/残缺 JSON/多值/非 JSON 对象（含位置数组）/缺少或重复必填字段/
  `version` 或 `id` 不匹配/未知 `outcome`，
  均按 `Unconfirmed` 处理——清在途锁、**留住本次待办**并置 `wake_unconfirmed: true` 与 `due_next_turn: true`，
  同时**保持会话空闲态**（不误翻 `Busy`，新到的无关待办仍可正常叫醒，而本次未确认待办绝不自动重叫），记 `woken.ok = false`（理由非空）。
  系统不会改投其他宿主或转给其他会话（在途结束后按目录和会话代际丢弃旧结果）；该待办留待原会话下一次正常 hook
  （如 `TurnStart`/`BeforeModel` 带 `context`，或 `TurnEnd` 带 `continue`）送出并经回执确认。
- **随包四家路径对照**（均经 `<program> wake` 返回 v1 回执，由 `aigit-agent` 按 5 秒时限监管进程组）：
  - `aigit-agent-agy wake`（默认进程内只读仓库口令，覆写 `AIGIT_AGENT_BIN` 时经 `aigit-agent` 只读查询）与 `aigit-agent-dsh wake` 的本机 TCP 连接失败、写出失败或对端明确拒收时回报 `failed`（`aigit-agent` 记 `Failed`）。
    完整写出后，读回复超时（3 秒）、提前断开或回执解析失败均回报 `uncertain`（`aigit-agent` 记 `Unconfirmed`），保留待办等正常 hook 再交，禁止自动重叫。
  - `claude` 通过 `aigit-agent-claude wake` 核对空闲并写本机 Unix socket。核对失败或写入出错按 `Failed` 处理，写完即 `Delivered`。
  - `aigit-agent-codex wake` 调用 `codex queue`。退出码 `0` 为 `Delivered`，锁校验失败、启动失败或正常返回非零退出码为 `Failed`。超时、信号中断或无法取得退出状态时记 `Unconfirmed`。`aigit-agent` 按 5 秒时限清理整棵进程树。

## 口令（`token`）与启动 `agy`

`agy` 在本机起 HTTP 服务：插件优先从 `artifactDirectoryPath` / `transcriptPath`
推导 `<app_data_dir>`（推不出退回 `$HOME/.gemini/antigravity-cli`），扫 `<app_data_dir>/log/`
最新 50 个日志（目录基名为 `antigravity-cli` 时只看 `cli-*.log`，其余扫 `*.log`；
每文件读头 128 KiB 找 HTTP 端口、大日志补读尾 1 MiB 找会话号，总预算 8 MiB，忽略 HTTPS），
首次找到后缓存在 `session.wake_to`，连不上再重扫。发消息需带 CSRF 口令。

`aigit-agent` 按仓库保管口令（`.git/aigit/agent/wake-token`，32 字节随机十六进制，Unix 权限 `600`）。默认命令首次调用时创建口令，以后返回同一个值。

```sh
aigit agent wake-token         # 输出一行口令
aigit agent wake-token --json  # {"ok":true,"token":"..."}
ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token) agy
```

`aigit-agent wake-token --if-exists [--json]` 只读已有口令，跳过创建锁。缺少口令时退出码为 `0`，
文本模式输出空行，JSON 模式输出 `{"ok":true,"token":null}`。读取出错或找不到仓库时返回非零退出码。

`aigit-agent-agy wake` 默认在进程内按请求目录只读已有口令（忽略调用环境中会改变仓库定位的 `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR`，不额外拉起 `aigit-agent` 子进程）。仅当测试或环境显式设置 `AIGIT_AGENT_BIN`（须绝对路径）时，才在请求目录拉起该 `aigit-agent` 执行 `wake-token --if-exists --json`（查询限时 1 秒，计入整次叫醒的 5 秒时限）。缺少口令、查询失败或超时都在发送前返回 `failed`。查询结果仅用于本机 HTTP 请求头，回执和状态里只记录诊断信息。

启动 `agy` 时省略 `ANTIGRAVITY_SERVER_CSRF_TOKEN` 也能正常用 hook，只是闲着时叫醒会被 `401` 拒绝（仓库尚未生成口令文件
时直接记失败，不偷偷新建），话留到下一轮。同一 `agy` 进程跨多个独立仓库时，只有传入对应
仓库口令的那个仓库能通过校验。

## 局限

- **定时核对**：装了[后台底座](../../plugins/daemon.md)时每分钟重查到期的前提和租约。没装时，话留到下一次 `tell` 或事件。已结束的派工会话由任务卡接续。
- **排队超时不叫醒闲着会话**：`queue_alarms` 改为在读时现算（无 `queue_alarm` 事件），`aigit-agent` 在 hook 刷新时读 `aigit status --json` 挂附注，不再单独叫醒空闲会话（会话下次动时看到，`aigit status` 与网页照常显示）。
- **普通 `BeforeTool` 热路径短路**：为保 1–2 ms 零锁开销，普通非占位 `BeforeTool`
  （及 `foregroundHold = 0`）不进 `session::enter`、不翻 `Busy`，直到 `AfterTool` 才翻回；
  `claude`/`dsh` 借 `wake_checks_idle` 核对空闲，`agy` 借 `PreInvocation` 先翻 `Busy`。
- **与人同时发话竞争**：用户在叫醒瞬间同时发消息时，叫醒的话可能插进刚开的这一轮。
- **`agy` 未公开接口**：走本机 `SendUserCascadeMessage`（`DELIVERY_STRATEGY_WHEN_IDLE`）
  与日志随机端口；宿主升级若改协议，只降级为下一轮送达，不丢话。
