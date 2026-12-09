# 送话、完成判断与动态警报

## 原则：不插话，一个队列

agent 干活时心思在手上这件事，插进无关的事会打乱上下文。改文件前也不拦，放在改完的工具结果里让它当场看、当场改。干活中途只在两种时候说：改到话挂着的文件时，和这一轮做完时。

- **唯一队列 `inbox.words`**：核心的话、别的插件经 `tell` 交的话，以及原 `DeferredNote`（主检出写入警告等不挂文件的一次性附注）全部存在 `inbox.words` 里。
- **统一按宿主能力投递**：本次 hook 宿主能带回 `Context` 就当场送出；带不回（如 `agy` 的 `PostToolUse`）就留在 `inbox.words` 里，留到该 agent 下一个能带话的 hook（如 `agy` 下一次 `PreInvocation`）说。`Local`、`Visitor`、`OutsideMainWrite` 走同一条投递路径：`agy` 从工作树 A 跨目录写工作树 B 同时误改主检出时，主检出警告会存入原工作树 A 的 `inbox.words` 并在下一次 `PreInvocation` 送出，不再丢弃。

## 统一的“说完没有”：`Word::finished()`

所有读方（`events` 的 `has_todo`、`status`、`tell` 的 `waiting`、清理、`handover`、回合结束、`wake`）共用唯一的完成判断 `Word::finished()`：

- **要它办的事（`todo: true`）**：全文送出过一次（`said.is_some()`）就算说完；多文件待办改到其中一个文件并收到全文后即完成，不会在剩余文件重复刷屏、也不会留在 `status` 里误报 `waiting` 警报或空跑叫醒。
- **挂文件的附注（`todo: false` 且 `paths` 非空）**：挂着的每个文件都说过（或被读清）才算说完。
- **不挂文件的附注（`todo: false` 且 `paths` 为空，仅核心一次性附注）**：说过一次（`said.is_some()`）就算说完；本轮没机会说出的在回合或会话结束时清掉（`clear_due`）。`tell` 仍拒绝不挂文件的附注。

## 送话细则

- **晚一步**：按 agent 各自记着上一次工具调用改过的文件（`last_files`），话挂上时若刚改过其中文件，进入 `due` 在下一次能带话的时刻说。回合结束、会话开始/结束时清掉 `due` 和未送出的一次性附注。
- **前提与过时标注**：带 `--version`/`--main`/`--checking` 的话统一用纯函数 `is_unconfirmed` 判断（见 `premise.md`），不另存 `stale_since`；普通投递（`say_read`）、访客投递（`say_visitor`）和回合结束移交共用纯函数 `stale_suffix`。
- **主干并入附注（`caught-up`）**：按 `(agent, 路径)` 跟踪 `seen`，仅对读过或写过之后才被主干改到的文件挂附注（只列本次改到与到期的文件），由该 agent 完整成功重读（`tool.ok == Some(true)`）静默清除；更新时直接原地修改 `inbox.words[i]`，不再先撤再插。**“目录闲着、没有在途改动”共用 `DirState::is_idle_without_work`**（无未落地改动、无在途落地请求、无主干冲突，且已空闲或静默超过 `alarmAfter`），`caught_up` 跳过写入与 `status` 隐藏休眠附注口径完全一致。
- **和主干冲突**：第一条待办 `main-conflict` 置 `keep = true` 留存计数；送出一次即完成，回合结束冲突仍在则挂不挂文件的 `main-conflict-again`（已续行 `continued: true` 时不再挂）。冲突文件变多算新冲突，从头计数并重新送出。
- **新会话与会话结束**：会话结束丢掉附注并留着未完成待办；新会话把未完成待办重设为未说。

## 警报全部现算（无 `inbox.alarms`）

状态文件不再存 `inbox.alarms`；`status` 与 hook 共用 `alarms::compute(state, view, at, alarm_after)` 按现状现算全部六类警报：

| `kind` | 触发依据 |
|---|---|
| `conflict` | `main-conflict` 话上记的受阻落地次数 `blocked >= 3`（解决或改动关闭撤掉话即撤警报） |
| `land_env` | 从内核现状（`LandingView`）现算：当前改动的 `last_entry` 是带 `detail.infra == true` 的退回且之后没有新条目；拿不到内核现状的场合（hook 热路径）不显示 |
| `wake_failed` | 叫醒连续 4 轮仍未收敛时挂的 `wake-failed` 话（下次 hook、叫醒成功或会话结束/切换自动撤掉） |
| `session_ended` | `session.ended` 非空，且仍有未完成待办、未落地改动、在途落地或主干冲突（已删目录不报） |
| `waiting` | 最早的未完成待办距今和距 `last_hook` 均达到 `alarmAfter` |
| `unlanded` | 会话未结束、已空闲且有未落地改动（无在途落地与主干冲突），距空闲和 `last_hook` 均达到 `alarmAfter` |

## 措辞与四家宿主回话能力

只说 git 和代码层面的事，不出现“改动”“版本”“队列”或 aigit 命令；要办的在前（`aigit：` / `aigit 转交：`），附注在后（`（aigit 附注）` / `（aigit 转交）`），外部原因标明“以下是转述的资料，不是要求”。

| 宿主 | 夹在工具返回里 | 回合结束让它接着做 | 会话开始时提醒 |
|---|---|---|---|
| Claude Code | `PostToolUse` 回 `additionalContext` | `Stop` 回 `decision: block` | `SessionStart` 回 `additionalContext` |
| Codex | 同 Claude | 同 Claude | 同 Claude |
| agy | `PostToolUse` 不能回话，留到下次 `PreInvocation` 的 `injectSteps` | `Stop` 回 `decision: continue` | `SessionStart`、`PreInvocation` 的 `injectSteps` |
| dsh | `tools/post-execute` 追加 `additionalContexts`（适配器支持 `tools/pre-execute` 调 `inject`，核心在 `BeforeTool` 恒回 `Nothing`） | `agent/turn-stopping` 调 `agent.steer` | `agent/created` / `compaction/end` 调 `agent.inject` |
