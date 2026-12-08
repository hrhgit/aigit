# `dsh`（DeepSeek Harness）适配记录

## 子 agent

以下为 **0.2.2-rc.1 已安装源码**。headless 实测停在 `MISSING_CREDENTIAL`，没有真实子会话样本。

1. 本地子 agent 经过 `tools/pre-execute` 和 `tools/post-execute`。看 `exec.agent.session`，`header.origin === 'subagent'` 才是子 agent。`session.id` 跨工具稳定；`runId` 只标记一次运行。
2. `dsh-subagent` 的 `childSessionMeta` 写 `parentSession` 和 `delegationDepth`。前者是直接上级的 session id，不是根 id；深度 1 是主 agent 派的。
3. `dsh-agent-loop` 在 `agent/turn-stopping` 后检查输入，bridge 可对该子 agent `steer`。异常的 `turn/end` 和父侧 `subagent/end` 均是事后通知，不可原地续行。外部 provider 不一定有本地子 agent 或工具 hook。
4. bridge 在子工具结果的 `additionalContexts` 后追加，归执行工具的 agent，不调用上级的 `inject`。
5. 主 agent 与后台子任务可独立停止。停止原因正常且活动子 agent、作业数都为零才算 settled；查询失败为未知。`notifySettlement` 默认给闲置父 agent 发 followup，忙时 steer；`delivery:caller` 不另发通知。
6. `dsh-tool-subagent` 的 `cwd` 参数可单独指定初始目录，缺省继承。bridge 按子 session 查 `workingDirectory`，退回该 session 的目录，不拿主 agent 的目录冒充。

桥接（`hosts/dsh/src/`）仅在 `session.header.origin === 'subagent'` 时附带 `subagent`（`id`、`kind`，`delegationDepth === 1` 时只带 `parent_is_root: true`，其余有 `parentSession` 时带 `parent`，查不到则都不带）；本地子 agent 的 `agent/turn-stopping` 作为子 agent 结束转发并在收到 `Continue` 时对该子 agent `steer`，异常 `turn/end` 与未重复的父侧 `subagent/end` 仅做事后通知、不续行。

本文档面向后续编写 `aigit-plus/aigit-agent/src/decide.rs` 与维护 `dsh` 适配的开发者，记录 `dsh 0.2.2-rc.1`（本机 `/usr/local/bin/dsh` → `/usr/local/node/lib/node_modules/@deepseek-ai/dsh`）的生命周期机制、桥接协议、约定映射与遗留问题。

---

## 这家的 hook

`dsh` 没有像 Claude Code 那样直接在配置文件里挂外部 shell 命令的 hook 表；它的扩展机制是基于 `@deepseek-ai/cordis`（`~4.1.0`）的**进程内插件（Profile Plugin Bundle）**。因此 `hosts/dsh/` 用 TypeScript 写了一个零第三方运行时依赖的 Cordis 插件包 `aigit-dsh`，在 `dsh` 进程内接住各生命周期事件，再以 JSON 通过 `stdin`/`stdout` 调用 `aigit-agent hook dsh <hook 名>`。

### 1. `dsh` 自身的事件与能力

| `dsh` 事件 | 挂接位置 / 调度模型 | 触发时机 | 事件输入 | 插件可做的动作（返回值 / 副作用） | 来源确认方式 |
|---|---|---|---|---|---|
| `agent/created` | `ctx.on('agent/created', fn)`（`serial`，逐个 `await`） | 新建或恢复会话的 `Agent` 实例刚就绪时 | `{ agent, source: 'startup' \| 'resume' \| 'clear' \| 'compact', signal }` | 无返回值；可调 `agent.inject(msg)` 把消息放进 `inbox.nextStep`（不唤醒闲置循环，随下一步一起被模型读到） | 查 `@deepseek-ai/dsh-agent` 的 `README.zh.md` 与 `runtime-types.d.ts` 确认（文档注明 `'clear'` 和 `'compact'` 目前尚无发射方） |
| `agent/pre-step` | `ctx.on('agent/pre-step', (payload, next) => ...)`（洋葱瀑布流） | 每一轮中每次调用模型前（含 `step === 1` 首步与工具返回后的 `step >= 2` 续步） | `{ agent, messages, turn, step, signal, modelSelection }` | `decision = await next()` 返回 `{ kind: 'enter', messages, modelSelection? }` 或 `{ kind: 'close' }`；可追加/改写 `decision.messages` 送进本步上下文，或直接返回 `{ kind: 'close' }` 结束本轮 | 查 `dsh-agent` 类型定义与 `dsh-agent-loop/lib/index.js` 源码确认；旧版 `ref/adapters/dsh/src/index.ts` 也挂此事件 |
| `tools/pre-execute` | `ctx.on('tools/pre-execute', (exec, next) => ...)`（洋葱瀑布流） | 模型发出工具调用、实际执行工具前 | `exec = { name, callId, arguments, agent, signal, sessionState }` | 返回 `{ kind: 'deny', reason }` 可拦截本次工具调用并把 `reason` 作为错误回给模型；放行时可调 `exec.agent.inject(msg)` 附带下一步上下文，再返回 `next()`（或改写 `updatedInput`） | 查 `@deepseek-ai/dsh-tools` 的 `README.zh.md` 与 `events.d.ts` 确认 |
| `tools/post-execute` | `ctx.on('tools/post-execute', (exec, result, next) => ...)`（洋葱瀑布流） | 工具执行完毕后（无论成功还是 `result.isError === true` 都会触发） | `exec` 同上；`result = { isError, value, meta, llmContent, display }` | `downstream = await next()` 默认返回 `{ kind: 'accept', additionalContexts }`（或 `{ kind: 'block', reason }`）；往 `additionalContexts` 追加 `UserMessage` 会紧挨在 `tool_result` 后交给模型 | 查 `dsh-tools` `events.d.ts`、`contracts.d.ts` 及各 `dsh-tool-*` 源码确认（修掉了旧版插件在 `result.isError` 时直接跳过不报的问题） |
| `agent/turn-stopping` | `ctx.on('agent/turn-stopping', fn)`（`serial`，逐个 `await`） | 模型不再调工具、一轮即将正常收尾（含 `completed` 与 `max-tokens`）前 | `{ agent, turn, signal }` | 无返回值；若在回调内调用 `agent.steer(msg)`，消息进入 `inbox.steer`，`ReactLoopAgent` 会留在当前 `turn` 内继续跑下一 `step` | 查 `dsh-agent-loop/lib/index.js` 确认 |
| `session/event` | `ctx.on('session/event', (session, event) => ...)`（并行通知） | 会话日志追加任意事件时：`working-directory/change`、`compaction/end`、`turn/start`、`turn/end` 等 | `session` 对象与 `{ seq, timestamp, type, data }` | 纯观察接口，无返回值。其中 `compaction/end`（`data.error === undefined`）弥补了 `agent/created` 尚未发射 `'compact'` 的缺口；`turn/end`（`data = { turn, reason }`）在出错、用户 `Ctrl-C` 取消或 `blocked` 等跳过 `agent/turn-stopping` 的异常收尾时仍会触发 | 查 `@deepseek-ai/dsh-session`、`dsh-compaction-basic`、`dsh-working-directory`、`dsh-agent-loop` 源码确认 |
| `subagent/start` / `subagent/end` | `agent.ctx.on(...)`（会话作用域事件） | 父会话派生子 agent 开始/结束时 | `{ runId, id, agentType, description, parentTurn, local }` | 供插件统计当前会话尚未结束的后台子 agent 数量 | 查 `@deepseek-ai/dsh-subagent` 源码与类型定义确认 |

此外，`dsh` 还有 `agent/status`、`agent/disposed`、`tools/change`、`session/created`、`session/opened`、`compaction/compact` 等事件，与 `aigit-agent` 的 moments 无关，插件不转发；`session/disposed` 本轮单独映射为 `SessionEnd`。源码中该事件也可能伴随回滚或移除会话，因此它表示宿主 session 对象已 dispose，不保证一定是用户正常退出。

**与旧版代码的差异核对**：
- 旧版测试（`ref/adapters/dsh/plugin.test.ts`）假定 `bash` 的 `{ kind: 'foreground', exitCode }` 在 `result.meta` 里；实查 `dsh 0.2.2-rc.1` 的 `@deepseek-ai/dsh-tool-bash` 与 `dsh-tool-pwsh` 源码，该结构实际在 `result.value` 中，`result.meta` 只有 `{ cwd }`，且命令退出码非 0 时 `result.isError` 仍为 `false`。新版同时读取 `result.value` 和兼容旧测试的 `result.meta`。
- `dsh` 另有一套持久 shell 工具（`@deepseek-ai/dsh-tool-bash-persistent` / `pwsh-persistent`，工具名同样叫 `bash` / `pwsh`），其 `result.value` 是纯文本并在末尾附 `[Command finished with exit code N]` 等标记。新版在 TS 侧截取末尾 256 字符放入 `tool_result.status_tail`，在 Rust 侧解析成 `tool.ok`。

### 2. `hosts/dsh/` 与 `aigit-agent hook dsh <hook>` 的 JSON 协议

TS 插件以工作目录 `cwd`（若存在）启动子进程 `aigit-agent hook dsh <hook>`（普通事件默认超时 10s，`turn-end` 因可能等待落地默认超时 30s），在 `stdin` 写入单行 JSON：

- 公共字段：`hook`（CLI 同名）、`dsh_event`（原始 `dsh` 事件名）、`session_id`、`cwd`、`origin`（若有）。
- `session-start`：附带 `source`（`"startup"` | `"resume"` | `"compact"` | `"clear"`）。
- `turn-start` / `before-model`：附带 `turn`（正整数）、`step`（`turn-start` 为 `1`，`before-model` 为 `>= 2`）。
- `before-tool`：附带 `tool_name`、`call_id`、`tool_input`（原始参数对象）。
- `after-tool`：同 `before-tool`，另附精简后的 `tool_result`（含 `is_error`、结构化摘要 `value` / `meta` 或持久终端尾部 `status_tail`，不搬运大段文件内容或标准输出）。
- `turn-end`：附带 `turn`、`stop_reason`（`"completed"`、`"max-tokens"`、`"aborted"` 或 `turn/end` 的 `{ kind, ... }` 对象）、`active_jobs`（当前会话处于 `running`/`stopping` 的后台任务数）、`active_subagents`（运行中的子 agent 数）、`continued`（本轮是否已因 `Reply::Continue` 调过 `agent.steer`）。

`aigit-agent` 退出码为 `0`，在 `stdout` 输出：
- `Reply::Nothing` 或当前时刻带不回的回答：空输出（`Output::quiet()`）。
- `Reply::Context { text }`：`{"action":"context","text":"..."}`。
- `Reply::Continue { reason }`：`{"action":"continue","reason":"..."}`。

消息注入统一构造 `{ id: UUID, role: 'user', content: [{ type: 'text', text }], source: { kind: 'aigit' } }`。

---

## 对上约定

### 1. `Moment` 与 `Reply` 对应表

| `Moment` | CLI `<hook>` 名 | 挂接的 `dsh` 事件 | 可带回的 `Reply`（`can_reply`） | 插件在 `dsh` 内如何落地该 `Reply` |
|---|---|---|---|---|
| `SessionStart` | `session-start` | `agent/created`、无错的 `session/event` (`compaction/end`) | `Nothing`、`Context` | 调 `agent.inject(msg)` 放入 `inbox.nextStep`，随首步请求一并送入模型 |
| `SessionEnd` | `session-end` | `session/disposed` | `Nothing` | 只记录结束/释放事件，不支持回话 |
| `TurnStart` | `turn-start` | `agent/pre-step`（`step == 1` 且本步确有输入消息） | `Nothing`、`Context` | 追加到 `PreStepDecision.messages` 末尾 |
| `BeforeModel` | `before-model` | `agent/pre-step`（`step >= 2`） | `Nothing`、`Context` | 追加到 `PreStepDecision.messages` 末尾 |
| `BeforeTool` | `before-tool` | `tools/pre-execute` | `Nothing`、`Context` | 一律放行（`next()`）；`Context` 先调 `exec.agent.inject(msg)` |
| `AfterTool` | `after-tool` | `tools/post-execute` | `Nothing`、`Context` | 追加到 `PostExecuteDecision.additionalContexts` |
| `TurnEnd` | `turn-end` | `agent/turn-stopping`；若异常中断跳过前者，则由 `session/event` (`turn/end`) 补报 | `Nothing`；仅 `agent/turn-stopping` 可 `Continue` | `Continue` 在 `agent/turn-stopping` 中调 `agent.steer(msg)` 阻止本轮收尾并进入下一 `step`；事后 `turn/end` 只能观察 |

**带不回的组合说明**：
- 没有拦截工具调用的回复：桥接在 `tools/pre-execute` 里总是放行。
- `Continue` 只在带 `turn_end.can_continue` 的正常 `agent/turn-stopping` 为 `true`。异常结束的 `turn/end` 同样映射 `TurnEnd`，但 `can_continue` 为 `false`。
- `Context` 在 `TurnEnd` 设为 `false`：回合结束时若不需要叫醒 agent 接着干活（那该用 `Continue`），往已收尾的空闲会话 `inbox.nextStep` 塞静态文本会放到用户很久以后的下一轮才被读到，届时冲突与主干状态可能早已变化；返回 `false`：附注本来就不在回合结束时说，只在它改到有关的文件时说（见 `../README.md` 的“送话”）。

### 2. `settled`、`continued` 与工具字段的判断规则

- **`turn_end.settled`**：
  - `stop_reason` / `{ "kind": ... }` 为 `"completed"`，`active_jobs == 0`、`active_subagents == 0` 且无非空 `error` 时为 `Some(true)`。
  - `stop_reason` 为 `"aborted"`、`"error"`、`"blocked"`、`"max-tokens"`、`"interrupted"`、`"forked"`，`aborted == true`、`has_background_work == true`、任一活动计数大于零或出现非空 `error` 时为 `Some(false)`。
  - 原因不认识或缺少结束原因 / 任一活动状态计数，且没有明确未完成证据时为 `None`。`active_jobs` 通过 `ctx.get('jobs').list(sessionId)` 统计归属当前会话且状态为 `running` / `stopping` 的任务，`active_subagents` 由 `subagent/start`、`subagent/end` 与 `ctx.get('agents')` 统计。查询失败时传 `null`。
- **`turn_end.continued`**：TS 插件按会话维护 `continuedTurn`。当某轮 `turn` 在 `agent/turn-stopping` 收到 `Reply::Continue` 并调用 `agent.steer` 后，记下 `continuedTurn = turn`；同一轮稍后再次走到 `agent/turn-stopping` 时上报 `continued: true`，直到该轮真正发出 `turn/end` 时清零。
- **`tool.writes`**（保留宿主给出的原始相对或绝对路径）：
  - `write`、`edit`：取 `file_path`（兼容 `path`）→ `Some(vec![path])`。
  - `str_replace_editor`：`command == "view"` → `Some(vec![])`；`command` 为 `"create"` | `"str_replace"` | `"insert"` → `Some(vec![path])`。
  - `apply_patch`：按 `@deepseek-ai/dsh-fs-patch` 语法解析 `input`（兼容 `patch`）中顶格的 `*** Add File: `、`*** Update File: `、`*** Delete File: ` 与 `*** Move to: `（移动前后的两个路径都收录并去重；以 `+`、`-`、空格开头的补丁内容行不会误匹配；空补丁返回 `Some(vec![])`）。
  - 已知只读 / 元数据工具（`read`、`read_image`、`glob`、`grep`、`working_directory`、`todo_write`、`ask_user_question`、`present`、`skill`、`web_search`、`web_fetch`、`job_*`、`terminal_read`、`terminal_list`、`*_goal`、`schedule_*`、`session_*`、`cordis_inspect_*`、`load_workspace_dependencies`、`list_agents`、`list_subagent_models`、`team_task_*`）：`Some(vec![])`。
  - Shell 工具（`bash`、`pwsh`、`terminal_send`）、PTC 代码执行（`run_code`）、子任务委派（`subagent*`、`workflow`、`ralph`）、`create_worktree`、`plugin_manager` 以及未知 / MCP 工具：`None`。
- **`tool.command`**：`bash` 与 `pwsh` 取 `command`；`terminal_send` 在 `submit != false` 时取 `text`；其余为 `None`。
- **`tool.background` 与 `tool.ok`**：
  - `BeforeTool`：`ok` 恒为 `None`；`run_in_background == true` 或 `subagent*` 工具时 `background = true`。
  - `AfterTool`：
    - `is_error == true`（或下游 `post-execute` 返回 `block`）→ `ok = Some(false), background = false`。
    - 一次性 `bash` / `pwsh`：`value.kind == "background"` → `(Some(true), true)`；`value.kind == "promoted"`（前台超时转后台）→ `(None, true)`；`value.kind == "foreground"` → 检查 `exitCode == 0` 且未 `timedOut` / `aborted` / `stopped` / 沙箱拒绝，`background = false`。
    - 持久 `bash` / `pwsh`：根据 `status_tail` 识别 `[Command finished with exit code 0]` / `[shell exited: code 0]` 为 `Some(true)`，非零退出码 / 信号杀死 / 超时 OOM 为 `Some(false)`，交互等待输入无结束标记为 `None`。
    - `terminal_send`：若 `sessionStatus.kind == "exited"` 则按 `exitCode == 0 && signal == null` 判 `Some(bool)`，否则交互未结束填 `None`。
    - `apply_patch`：进入 `phase == "commit"` 后额外核对 `!cancelled` 且全部 `operations[*].status == "completed"`，避免把半途失败的补丁误判成 `Some(true)`。
    - `subagent*`：`value.kind == "activation"` → `(Some(true), true)`。

---

## 闲着时怎么叫醒

仅调研记录，未实现：

1. **进程内入口（同进程 Cordis 插件）**：
   `@deepseek-ai/dsh-agent` 在 `ctx.agents` 服务上直接提供 `ctx.agents.get(sessionId)?.followup(message)`（空闲时立刻开启新一轮 `turn`，运行中则排入下一轮队列）和 `ctx.agents.resume(sessionId, ...)`。如果未来允许 `hosts/dsh/` 在进程内监听本地文件或通知管道，在任何前端里都能直接叫醒当前进程里的空闲会话。
2. **进程外入口（按前端区分）**：
   - **命令行 `headless`（`dsh --profile headless`）**：单次命令跑完一轮即退出进程，不存在常驻空闲态；但只要会话已落盘且当前没有活跃写锁、也未绑定 Web 专属 `agentPreset`，外部可直接运行 `dsh --profile headless --session-id <session_id> "<提示词>"` 续跑一轮。
   - **Web 端（`dsh web`）与桌面端（Electron Desktop）**：`dsh` CLI **没有**向运行中实例发消息的子命令。宿主内部通过 `@deepseek-ai/dsh-api-session-controller` 暴露了基于 HTTP / WebSocket 的 Typert Remote RPC 方法 `session/prompt`（定时任务 `@deepseek-ai/dsh-schedule` 在进程内调的也是类似入口），但连接受每次启动随机生成的访问令牌 / 签名 Cookie 保护（子进程环境变量 `DSH_WEB_URL` 已刻意剥离 token），外部独立进程在拿不到凭据时无法直接投递。
   - **SDK（`dsh --profile sdk` / `sdk-minimal`）与 ACP（`dsh --profile acp`）**：由父进程（调用方程序或 IDE）独占子进程的 `stdin`/`stdout` JSON-RPC 管道（分别调 `session/query` 与 `session/prompt`）；旁路进程无法往父子进程私有的匿名管道里插话。

---

## 前端

`dsh` 把各前端做成共用同一套 `profile-boot` + Cordis + `dsh-agent-loop` + `dsh-tools` 内核的不同 **profile**。`aigit-dsh` 作为根作用域（`scopeOf(ctx) === undefined`）bundle 装入某个 profile 后，会接收该 profile 下所有会话与所有 preset（`standard`、`ptc`、`minimal`、`cordis`）的事件：

- **命令行（`dsh` / `dsh --profile headless`）**：**生效**。执行 `dsh plugin --profile headless add ./aigit-plus/aigit-agent/hosts/dsh` 即可装上生效。
- **Web 界面（`dsh web` / `dsh --profile web`）**：**生效**。执行 `dsh plugin --profile web add ./aigit-plus/aigit-agent/hosts/dsh` 生效，且支持 `dsh-hmr` 热更新。
- **TUI**：**`dsh 0.2.2-rc.1` 未内置该前端**。随包分发的官方 profile 模板只有 `web`、`headless`、`acp`、`sdk`、`sdk-minimal`；`dsh --help` 里的 `dsh tui` 只是自定义 profile 名字举例，`@deepseek-ai/dsh-api-remotes` 文档中也把 TUI 称为“未来的 TUI”。若用户自建名为 `tui` 的自定义 profile，同样可用 `dsh plugin --profile tui add ...` 装上。
- **桌面端（Electron Desktop，`desktop` profile）**：**内核机制一致、装上即生效，但安装入口受限**。`dsh` CLI 将 `desktop` 设为保留 profile 名（外部执行 `dsh plugin --profile desktop ...` 会报错拒绝：`managed exclusively by the Electron application`）。需通过桌面端界面内的插件管理、桌面端自带的运行时环境安装，或在全局 `$DSH_HOME/cordis.patch.yml` 中统一引入。
- **IDE**：**通过 ACP / SDK 接入时生效；独立官方插件包没查到**。编辑器若通过 `dsh --profile acp`（Agent Client Protocol v1）或 `dsh --profile sdk` 接入，装入对应 profile 后完整生效（`aigit-dsh` 不向宿主 `process.stdout` 打印任何内容，不会破坏 stdio JSON-RPC）。至于是否有单独打包分发的官方 VS Code / JetBrains 扩展、以及它是否使用私有 `DSH_HOME`：**没查到**。

---

## 没解决的

1. **桌面 profile 的安装入口受限（已查清）**：插件按 profile 隔离安装，外部 CLI 不能操作保留的 `desktop` profile。README 说明了 `headless`、`web`、`acp`、`sdk` 的安装方法，以及桌面端内的启用途径。
2. **持久 shell 与交互式 PTY 不总有单条命令退出码（保留）**：宿主无法区分仍在运行、等待输入或已经退出的每种情况时，`tool.ok` 置 `None`。
3. **PTC `run_code` 直接文件操作不可静态预知（保留）**：通过 `tools.*` 的操作仍有工具 hook；脚本直接调用 Node `fs` 时 `tool.writes` 为 `None`，由后续工作区扫描兜底。
4. **`apply_patch` 提交中途失败可能部分写盘（保留）**：当前仍报告补丁声明的目标路径并将 `tool.ok` 设为 `Some(false)`；实际落地时需按工作区快照确认真实变化。
5. **闲置会话没有免凭据的通用外部 CLI 唤醒命令（保留）**：Web / Desktop Remote RPC 需要进程内令牌，SDK / ACP 走父进程独占 stdio；本轮只调研，未加常驻监听桥接。
6. **桌面端 GUI 与独立 IDE 扩展缺少本机实物验证（保留）**：当前依据 dsh 源码与 ACP 接口记录前端差异，未安装 Electron 客户端或运行真实 agent 会话。
7. **同一 `TurnEnd` 的回复能力差异（已解决）**：`Host::can_reply` 接收 `&HookEvent`；`agent/turn-stopping` 可续行，事后 `turn/end` 不可续行。
8. **子 agent 工具调用身份（已解决）**：新增 `HookEvent.subagent`；dsh bridge 从 session header 的 `origin`、`agentPreset` 和 session id 提供子 agent 信息。
9. **SessionEnd 事件（已接入，语义有边界）**：bridge 转发 `session/disposed`，adapter 记录 `SessionEnd`。该事件会用于 session 释放，也可能伴随回滚或移除，不能单独等同于用户正常关闭会话。

---

## 第一轮改动与验证（合并前）

### 改动与新增文件

- 修改 `aigit-plus/aigit-agent/src/hosts/dsh.rs`：实现 `Dsh` 的 `Host` trait（`name`、`parse`、`can_reply`、`render`），覆盖初版六个 `Moment`、工具路径提取（`write`、`edit`、`str_replace_editor`、`apply_patch`、只读工具与 shell / 未知工具区分）、一次性与持久 `bash`/`pwsh` 结果判定及 `settled` / `continued` 计算，未新增任何 crate 依赖。
- 新增 `aigit-plus/aigit-agent/hosts/dsh/`：
  - `package.json`、`cordis.patch.yml`：`dsh` 原生 bundle 清单与 Cordis 插件挂载补丁。
  - `src/index.ts`、`tsconfig.json`、`lib/index.js`、`lib/index.d.ts`：Cordis 事件桥接实现与预编译 ESM 产物（避免 Node 24 拒绝在 `node_modules` 内直接剥离 TS 类型及 pnpm 11 拦截 `prepare` 脚本）。
  - `README.md`：安装、离线确认、卸载命令及各前端生效情况说明。
- 新增 `aigit-plus/aigit-agent/tests/dsh_{events,tools,reply,e2e}.rs`：覆盖全部 hook 样例的 `parse` 单元测试、`Moment × Reply` 全矩阵 `can_reply`/`render` 测试、`aigit-agent` 二进制端到端测试、真实 Node 运行 `hosts/dsh` 驱动 `aigit-agent` 的端到端测试，以及在临时 `HOME`/`DSH_HOME` 下调用 `dsh plugin add`、`--dump-config`、`--dump-config-schema`、`dsh plugin remove` 的离线插件包校验测试。
- 新增 `docs/plus/agent/hosts/dsh.md`：本记录文档。

### 验证命令与结果

均使用临时目录 `/dev/shm/aigit-agent-ws/tmp-dsh` 隔离 `HOME` / `DSH_HOME` / `TMPDIR`，未触碰真实用户配置，未发起任何模型调用：

1. TypeScript 严格类型检查与编译：
   `/dev/shm/aigit-agent-ws/tmp-dsh/tscheck/node_modules/.bin/tsc --noEmit -p aigit-plus/aigit-agent/hosts/dsh/tsconfig.json --typeRoots /usr/local/node/lib/node_modules/@deepseek-ai/dsh/node_modules/@types --types node` → 退出码 0，0 错误。
2. Rust 单元、端到端与离线插件包校验测试：
   `cargo test -p aigit-agent --test dsh` → 10 个测试全部通过（含 `e2e_aigit_agent_binary_logs_event_and_renders_reply`、`e2e_dsh_js_plugin_drives_aigit_agent_binary`、`verify_dsh_plugin_package_offline_with_temp_home`）。
3. Clippy 静态检查：
   `cargo clippy -p aigit-agent --all-targets -- -D warnings` → 退出码 0，0 警告。
4. 格式检查：
   `cargo fmt -p aigit-agent -- --check` → 退出码 0，无格式差异。

## 第二轮改动

- bridge 转发 `session/disposed`，adapter 记为 `SessionEnd`。端到端测试覆盖该生命周期事件，也验证子 agent session header 转换为 `HookEvent.subagent`。
- `agent/turn-stopping` 可以带回 `Continue`，事后的 `turn/end` 不可续行。后台任务或子 agent 查询失败、缺失时传 `null`，`settled` 只在原因完成且活动计数明确为零时才为 `Some(true)`；已知未完成时为 `Some(false)`，其余为 `None`。
- Codex 与 dsh 共用补丁路径解析。持久 shell、PTY、PTC 直接文件操作与补丁部分提交的剩余限制见本目录的 [适配对照](README.md)。
