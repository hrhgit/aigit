# Claude Code 适配记录

## 子 agent

1. **实测 2.1.335**：`Agent` 自己的前后 hook 属于调用方。子 agent 的 `PreToolUse`、`PostToolUse` 带同一个 `agent_id`，与 `SubagentStart/Stop` 相同；主调用无此字段。
2. **实测**：三级共用 `session_id`。直接上级不在工具载荷里。根 transcript 去掉 `.jsonl`，其下 `subagents/agent-<id>.meta.json` 在工具调用时可读。`spawnDepth:1` 是主 agent 派的；深度 2 的 `parentAgentId` 是中间那一级。读不到不能按一级算。
3. **实测**：对第一次 `SubagentStop` 回 `{"decision":"block","reason":"写 continued.txt"}`，原 id 再次调工具；第二次停止带 `stop_hook_active:true`。
4. **实测**：只对子 `PostToolUse` 回 `additionalContext`。子 agent 在自己的报告里提到了这段话；看见不等于会照办。
5. **实测**：后台子 agent 写文件前，主 agent 已触发 `Stop`；子 agent 结束后主 agent 又收到 `UserPromptSubmit`。`settled` 看 `background_tasks`，非空为假，缺失为未知，不看 `stop_hook_active`。
6. **实测**：默认同目录；`isolation:worktree` 时子工具和 `SubagentStop.cwd` 都是 `.claude/worktrees/agent-<id>`，主 agent 的 hook 仍在原仓库。

本记录对应 `aigit-plus/aigit-agent/src/hosts/claude.rs` 与 `aigit-plus/aigit-agent/hosts/claude/`。主要依据 Claude Code 官方文档（`code.claude.com/docs/en/`，含 `hooks`、`tools-reference`、`cross-session-messaging`、`channels`、`channels-reference`、`plugins/*`、`desktop`、`desktop-wsl`、`vs-code`、`jetbrains`、`worktrees`、`agent-sdk/typescript`），结合本机安装的 `claude 2.1.335` 离线命令实测，以及旧版适配代码 `/dev/shm/aigit-agent/ref/crates/aigit-client/src/adapters/`（`hosts/claude.rs`、`spec.rs`、`tests/`）核对整理。

---

## 1. 这家的 hook

### 触发与通信方式（文档确认）

- 命令型 hook（`type: "command"`）通过 stdin 接收一个 JSON 对象，通过 stdout 与退出码返回控制指令。
- 退出码 `0` 且 stdout 为单个合法 JSON 对象（前后仅允许空白）时，Claude Code 解析其中的控制字段；stdout 为空且退出码 `0` 表示不做干涉。退出码 `2` 在可拦截事件上表示硬拦截（stderr 作为原因），其余非零退出码默认作非阻塞错误处理（除非配置 `onFailure: "block"`，或 Windows 无 Git Bash 时的 shell 形态 `PreToolUse`）。
- 单个 hook 返回的 `additionalContext`、`systemMessage` 等字符串有 **10,000 字符上限**（不可调高）；超长会落到会话目录文件并只给模型前 2,000 字符预览，且不会提示模型去读该文件。
- 公共输入字段：`session_id`、`transcript_path`、`cwd`、`hook_event_name`，以及按事件可选的 `prompt_id`、`scratchpad_dir`、`permission_mode`、`effort`、`agent_id`、`agent_type`。当 Claude 进入 git worktree 或 `cd` 时，`cwd` 会跟着变，而 `${CLAUDE_PROJECT_DIR}` 留在初始项目根。
- **重要细节（文档确认）**：来自配置与插件的 `PreToolUse`、`PostToolUse`、`PostToolUseFailure` 也会在 **子 agent（subagent）** 调工具时触发，此时 payload 带 `agent_id` 和 `agent_type`，`session_id` 仍为父会话 ID。

### 与我们有关的事件（文档确认 + 旧版对比）

| 事件名 | 什么时候被叫 | 关键输入字段 | 能回什么（与我们有关） | 来源 |
|---|---|---|---|---|
| `SessionStart` | 新会话、恢复（`resume`）、`/clear`、压缩后（`compact`）、分叉（`fork`） | `source`、可选 `model`/`agent_type`/`session_title` | `hookSpecificOutput: { hookEventName: "SessionStart", additionalContext }`（退出 0，或纯文本 stdout） | 官方文档 `hooks#sessionstart` |
| `UserPromptSubmit` | 用户提交 prompt，或定时任务/后台子 agent 回报/跨会话消息开启新回合前 | `prompt`、`permission_mode`、可选 `session_title` | `hookSpecificOutput: { hookEventName: "UserPromptSubmit", additionalContext }`；另有 `decision: "block"` + `reason`（`reason` 给用户看、不进模型上下文） | 官方文档 `hooks#userpromptsubmit` |
| `PreToolUse` | 工具执行前（`EndConversation` 除外） | `tool_name`、`tool_input`、`tool_use_id`、MCP 另有 `mcp_server` | `hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason }`；也支持 `additionalContext`（不带 `permissionDecision` 时走正常权限流，文字附在工具结果旁） | 官方文档 `hooks#pretooluse`；旧版 `ref/spec.rs` 也用过 `additionalContext` |
| `PostToolUse` | 工具执行**成功**后（仅托管配置可能在部分失败后也触发，此时 `tool_response` 为错误字符串） | `tool_name`、`tool_input`、`tool_response`、`tool_use_id`、可选 `duration_ms` | `hookSpecificOutput: { hookEventName: "PostToolUse", additionalContext }`；也支持顶层 `decision: "block"` + `reason` 与 `updatedToolOutput` | 官方文档 `hooks#posttooluse`；前台 Bash 无 `exit_code` 的成功判定延续自旧版 `ref/hosts/claude.rs` 并由 `agent-sdk/typescript#bash` 确认 |
| `PostToolUseFailure` | 已开始执行的工具**失败**后（含非零退出码 Bash/PowerShell、报错、MCP 错误结果；不含权限拒绝和参数校验拒绝） | `tool_name`、`tool_input`、`tool_use_id`、`error`、`is_interrupt`、可选 `duration_ms` | `hookSpecificOutput: { hookEventName: "PostToolUseFailure", additionalContext }` | 官方文档 `hooks#posttoolusefailure`（旧版未接此事件） |
| `Stop` | 主 agent 正常结束一轮回复时；**用户手动打断不触发**，**API 报错改触发 `StopFailure`** | `stop_hook_active`、`last_assistant_message`、`background_tasks`、`session_crons` | 顶层 `{"decision": "block", "reason": "..."}` 阻止结束并继续；新版也支持 `hookSpecificOutput: { hookEventName: "Stop", additionalContext }`（非报错语气，但同样强制续行）。连续拦截 8 次有内置上限（`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`） | 官方文档 `hooks#stop`（`background_tasks` 与 `additionalContext` 为新版文档确认；旧版未检查 `background_tasks`） |
| `StopFailure` | 回合因 API 错误结束时替代 `Stop` | `stop_hook_active` 等 Stop 字段 | hook 输出不能控制会话；本轮仅记录为不可续行的 `TurnEnd` | 官方文档 `hooks#stopfailure` |
| `SessionEnd` | 会话退出时 | `session_id`、`reason` 等 | 不能拦截或向模型回话；本轮只观察 | 官方文档 `hooks#sessionend` |

### 其他未接入或不做决策控制的事件（文档确认）

- `PostToolBatch`：一批并行工具全部解析完、下一次调模型之前触发一次，支持 `additionalContext` 和 `decision: "block"`；但首轮调模型前不触发。
- `SubagentStart` / `SubagentStop`：子 agent 启动与结束（不是主回合结束）。
- `PreCompact` / `PostCompact`：上下文压缩前后；由于压缩完成后会触发 `SessionStart`（`source: "compact"`），无需额外接这两个事件。
- `Notification`、`PermissionRequest`、`PermissionDenied`、`Setup`、`InstructionsLoaded`、`UserPromptExpansion`、`PreSkillShellCommand`、`MessageDisplay`、`TaskCreated`、`TaskCompleted`、`TeammateIdle`、`ConfigChange`、`CwdChanged`、`DirectoryAdded`、`FileChanged`、`WorktreeCreate`、`WorktreeRemove`、`PreModelSwitch`、`PostModelSwitch`、`Elicitation`、`ElicitationResult`：均与当前 `contract.rs` 约定无关。

### 工具与输入/输出结构核对

- **写文件内置工具**（文档 `tools-reference`、`hooks#pretooluse-input`、`agent-sdk/typescript` + 旧版 `ref/hosts/claude.rs`）：
  - `Edit`、`Write`、`MultiEdit`（旧版工具名，保留兼容）：路径在 `tool_input.file_path`（Claude Code 会先展开 `~` 和相对路径；Windows 下可能是反斜杠）。
  - `NotebookEdit`：路径在 `tool_input.notebook_path`（兜底读 `file_path`）。
- **Shell 与命令类工具**（文档 `hooks#bash`、`hooks#powershell`、`agent-sdk/typescript#monitor`）：
  - `Bash`、`PowerShell`：命令在 `tool_input.command`，支持 `tool_input.run_in_background`；成功后 `tool_response` 为对象（含 `stdout`、`stderr`、`interrupted`，通常**没有 `exit_code`**；转后台后有 `backgroundTaskId`，超时自动转后台还有 `timedOutAfterMs`，用户手动转后台有 `backgroundedByUser`）。
  - `Monitor`：持续后台监视工具，运行命令时在 `tool_input.command`（WebSocket 监视时无 `command`），返回即处于后台运行状态。
- **只读内置工具**（文档 `tools-reference` 逐项核对）：`Read`、`Glob`、`Grep`、`LS`（旧版）、`WebFetch`、`WebSearch`、`LSP`、`AskUserQuestion`、`TodoRead`/`TodoWrite`、`TaskCreate`/`TaskGet`/`TaskList`/`TaskUpdate`/`TaskStop`/`TaskOutput`、`EnterPlanMode`/`ExitPlanMode`、`ToolSearch`、`WaitForMcpServers`、`ListMcpResourcesTool`/`ReadMcpResourceTool`、`ListAgents`/`SendMessage`、`CronCreate`/`CronDelete`/`CronList`/`ScheduleWakeup`、`PushNotification`/`ReportFindings`/`SendFeedback`/`EndConversation` 等均不写工作区文件。
- **会间接改文件或未知的工具**：`Agent`（及旧别名 `Task`）、`Workflow`、`REPL`（Code Mode）、`Skill`、`EnterWorktree`/`ExitWorktree`、所有 `mcp__*` 工具与未来未知工具。

---

## 2. 对上约定

### `Moment` 映射

| `Moment` | Claude Code hook | 说明 |
|---|---|---|
| `SessionStart` | `SessionStart` | 覆盖 `startup`、`resume`、`clear`、`compact`、`fork` |
| `SessionEnd` | `SessionEnd` | 只观察会话退出，不支持回复 |
| `TurnStart` | `UserPromptSubmit` | 用户提问及宿主自动开启的回合 |
| `BeforeModel` | 未映射 | 不接 `PostToolBatch`（见下方“未接说明”），`can_reply` 除 `Nothing` 外全 `false` |
| `BeforeTool` | `PreToolUse` | 核心在这个时刻不说话、不拦，直接放行；适配器能带回 `additionalContext` |
| `AfterTool` | `PostToolUse` 与 `PostToolUseFailure` | 成功与失败都能通知核心记版本、判验证成败、送上下文；`render` 依据 `event.hook_name` 回填对应的 `hookEventName` |
| `TurnEnd` | `Stop` 与 `StopFailure` | `Stop` 可续行；`StopFailure` 只观测，不可续行 |

未接 `PostToolBatch` 到 `BeforeModel` 的原因：Claude Code 在 `PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`SessionStart`、`UserPromptSubmit` 上都已经能带回 `additionalContext`，不缺送话时机；多挂 `PostToolBatch` 会在每批工具后额外起一次进程，且对旧版 Claude Code 兼容性未知。

### `can_reply` 与 `render` 能力表

| `Moment` | `Reply::Nothing` | `Reply::Context` | `Reply::Continue` |
|---|---|---|---|
| `SessionStart` | 可（静默） | 可（`SessionStart` `additionalContext`） | 不可 |
| `SessionEnd` | 可（静默） | 不可 | 不可 |
| `TurnStart` | 可（静默） | 可（`UserPromptSubmit` `additionalContext`） | 不可 |
| `BeforeModel` | 可（静默） | 不可 | 不可 |
| `BeforeTool` | 可（静默） | 可（`PreToolUse` `additionalContext`） | 不可 |
| `AfterTool` | 可（静默） | 可（`PostToolUse` / `PostToolUseFailure` `additionalContext`） | 不可 |
| `TurnEnd` | 可（静默） | 不可 | 可（`{"decision":"block","reason":...}`） |

补充说明：
- 所有可带回的回复均以退出码 `0` 输出单行 JSON 到 stdout，stderr 为空；带不回的组合和 `Reply::Nothing` 一律 `Output::quiet()`。
- 不用 `PreToolUse` 的 `permissionDecision: "deny"`，也不用 `UserPromptSubmit` 的 `decision: "block"`：aigit 不拦 agent 的工具调用和用户的 prompt。
- `Stop` 虽然新版允许 `hookSpecificOutput.additionalContext`，但那同样会强制续行而不是被动附注，因此 `TurnEnd` 对 `Reply::Context` 返回 `false`，只用 `Reply::Continue` 表达续行，并输出通用性最好的 `{"decision":"block","reason":...}`。

### 关键字段的判断规则

- **`writes`**：
  - `Edit` / `Write` / `MultiEdit`：取 `tool_input.file_path` -> `Some(vec![path])`；若字段缺失或为空，返回 `None`（绝不误报 `Some(vec![])`）。
  - `NotebookEdit`：取 `tool_input.notebook_path`（兜底 `file_path`）-> `Some(vec![path])`，缺失返回 `None`。
  - 已核对的内置只读工具列表 -> `Some(vec![])`。
  - `Bash` / `PowerShell` / `Monitor` / `Agent` / `Task` / `Workflow` / `REPL` / `Skill` / `EnterWorktree` / `ExitWorktree` / `mcp__*` / 未知工具 -> 一律 `None`。虽然新版 `Bash` 在部分模式下有 `tool_response.bashEditDiff`，但官方文档明确称其为 beta、尽力而为、可能遗漏或混入并发修改，因此不采用。
- **`command`**：`Bash`、`PowerShell`、`Monitor` 取 `tool_input.command`；其他工具填 `None`。
- **`background`**：
  - `PreToolUse`：`tool_input.run_in_background == true` 或工具为 `Monitor`。
  - `PostToolUse`：上述条件，或 `tool_response.backgroundTaskId` 非空，或 `tool_response.backgroundedByUser == true`，或 `tool_response.timedOutAfterMs` 非空，或 `tool_response.status` 为 `"async_launched"` / `"remote_launched"`（覆盖后台 `Agent` 与 `Workflow`）。
  - `PostToolUseFailure`：一律 `false`（已失败，没有在后台继续跑）。
- **`ok`**：
  - `PreToolUse`：`None`。
  - `PostToolUseFailure`：`Some(false)`。
  - `PostToolUse`：
    1. 若 `background == true` -> `None`（只是启动到后台，命令/子 agent 还没出结果，绝不能当验证通过）。
    2. 若无 `tool_response` 或为 `null` -> `None`。
    3. 若 `tool_response` 为对象：先看 `interrupted == true` / `is_error == true` / `isError == true` -> `Some(false)`；再看显式数值 `exit_code` 或 `metadata.exit_code` -> `Some(code == 0)`；对 `Bash` / `PowerShell` 无 `exit_code` 时，延续旧版 `missing_exit_means_success` 逻辑：仅当 `stdout` 是字符串且 `interrupted == false` 时判 `Some(true)`，否则 `None`；其余工具的常规对象响应按 `PostToolUse` 成功语义判 `Some(true)`。
    4. 若 `tool_response` 为字符串：内置工具成功时都是对象，字符串表示托管 hook 收到的失败文本 -> `Some(false)`；非内置（MCP）工具返回纯文本 -> `Some(true)`。
- **`turn_end.continued`**：`Stop` 输入的 `stop_hook_active`（缺失按 `false`）。
- **`turn_end.settled`**：`Stop` 的 `background_tasks` 数组非空时为 `Some(false)`、空数组时为 `Some(true)`；缺失或为 `null` 时为 `None`。`StopFailure` 为 `Some(false)`，因为该 hook 表示 API 错误结束。`session_crons`（定时任务）不阻塞 settled 判断。

---

## 3. 闲着时怎么叫醒（仅调研记录，未实现）

按官方文档查到 Claude Code 自身有两条能在会话开着、agent 闲着时把话送进去并开新一轮的入口：

### 入口一：会话间消息（Cross-Session Messaging）— 最贴合

- **文档**：`https://code.claude.com/docs/en/cross-session-messaging`、`env-vars`（要求 v2.1.224+，Windows v2.1.234+，认证令牌 v2.1.228+）。
- **如何发现与连接**：
  - 每个启用跨会话消息的会话在启动时、**早于任何 hook（包括 `SessionStart`）** 绑定一个专属本地收件箱：macOS/Linux/WSL2 为 Unix 域套接字（如 `/tmp/cc-socks-<uid>/...`），原生 Windows 为命名管道。
  - Claude Code 自动把路径和每次会话独立的令牌导出给所有 hook 与 Bash 子进程：`CLAUDE_CODE_MESSAGING_SOCKET`、`CLAUDE_CODE_MESSAGING_TOKEN`。`aigit-agent` 可以在 `SessionStart`（或其他 hook）时顺手记下该会话的 socket 路径与 token。
  - 建连后首行可发送认证行 `{"type":"auth","token":"<token>"}`（原生 Windows 必选，Unix 可选但在 macOS 进程已退出或容器 PID 1 场景下用于证明“本会话子进程”身份）。建连后需在 30 秒内发完完整一行。
- **闲着时的效果**：官方文档明确写出“When the receiving session is idle, Claude Code starts a new turn with the message”；如果正在干活，则在工具调用间隙投递。到达的消息走 `UserPromptSubmit` hook，但不会被当成用户命令执行（如 `/compact` 仅作纯文本），也不能代用户批准权限。
- **准入控制（`crossSessionInbound`）**：
  - `accept`：直接投递；`hold`：暂挂；`refuse`：丢弃。
  - 未配置时按权限模式分两类：若接收方在 `bypassPermissions` 下，而外部进程未能通过同级进程证据或 `CLAUDE_CODE_MESSAGING_TOKEN` 被识别为本会话子进程，消息会被 `hold`（默认 5 分钟过期；桌面端和 VS Code 无审批弹窗，只能等超时或切模式）。用 `SessionStart` 记录下来的 `CLAUDE_CODE_MESSAGING_TOKEN` 在认证行发送，可按“本会话子进程”路径投递。
  - 注意：`claude --bare` 模式不绑定收件箱 socket；容器与宿主机之间、WSL2 与 Windows 宿主之间不能跨边界直连。
- **关键缺口**：官方文档公开了 `CLAUDE_CODE_MESSAGING_SOCKET`、`CLAUDE_CODE_MESSAGING_TOKEN` 和首行 `{"type":"auth","token":"..."}` 握手，但**没有正式文档化第二行消息体的稳定 JSON 格式**（只能依赖未公开的线协议或等官方开放），实现前须针对目标版本实测确认。
- **各前端可用性**：
  - 交互式 CLI/TUI：可用（且默认 `hold` 时能弹审批框）。
  - 非交互 `claude -p`：常规模式绑定 socket 可用（建议 `crossSessionInbound: "accept"`），`--bare` 不可用。
  - JetBrains IDE：跑的是 CLI，与终端一致，可用。
  - VS Code 扩展：文档明确提到接收端属于跨会话消息覆盖范围，但无法弹审批框（若触发默认 `hold` 会暂挂至 `dialogExpiry` 超时）。
  - 桌面端（Code 本地会话）：同 VS Code，受跨会话消息与 `crossSessionInbound` 控制且无法弹审批框（另注：桌面端自带的“Work across sessions”仅在桌面端会话之间可见，不互通 CLI/VS Code）。

### 入口二：插件自带的 Channel（Channels）— 目前不适合

- **文档**：`https://code.claude.com/docs/en/channels`、`channels-reference`、`platforms`。
- **机制**：插件在 `.mcp.json` / `plugin.json` 中内置 stdio MCP server，声明 `capabilities.experimental['claude/channel'] = {}`，通过 `notifications/claude/channel` 推送文本；空闲会话会立即唤醒开新一轮，模型收到 `<channel source="...">...</channel>`。
- **为何目前不适合**：
  1. 处于 **Research Preview**，标志与协议可能变动；
  2. **仅支持 CLI**（`platforms` 文档明确标注运行端仅限 CLI，桌面端与 VS Code 扩展不支持）；
  3. **强迫用户改启动方式**：必须显式带 `--channels plugin:<name>@<marketplace>`，且预览期不在 Anthropic 白名单里的自定义插件必须带 `--dangerously-load-development-channels`（会弹开发确认框，且 `-p` 模式下会被忽略），违背 `docs/plus/agent/README.md`“不要求用户换启动方式”的原则；
  4. 不支持 Bedrock / Vertex / Foundry，且 Team/Enterprise 需管理员配置 `channelsEnabled` 与 `allowedChannelPlugins`。

---

## 4. 前端支持情况

以下均来自 Claude Code 官方文档（`hooks`、`plugins/install`、`plugins/loading`、`desktop`、`desktop-wsl`、`vs-code`、`jetbrains`、`platforms`），未启动真实桌面端/IDE 进行实测：

| 前端 | 装插件 | hook 生效 | 备注 |
|---|---|---|---|
| 命令行 / TUI（交互式 `claude`） | 支持（`claude plugin` / `/plugin`） | 生效 | 完整支持，支持 `/reload-plugins` 热重载。 |
| 命令行非交互（`claude -p`） | 仅能通过外部 `claude plugin` 管理（无 `/plugin`） | 常规生效；`--bare` 不生效 | `--bare` 明确跳过用户/项目/插件 hook。 |
| 桌面端（Claude Desktop · Code 标签页） | 本地与 SSH 会话支持；WSL 与云会话不支持 | 本地与 SSH 生效；WSL 与云会话不生效 | 本地会话共用 `~/.claude/settings.json` 与仓库设置，在终端装好 user 作用域插件后桌面端本地会话自动可用；SSH 会话需装在远端主机；**WSL 会话明确不支持插件**；**云会话与 Cowork 不读本机 `user`/`local` 插件**；托管设备若设 `disableSideloadFlags` 可能隐藏部分插件；GUI 启动进程需能从 `PATH` 找到 `aigit-agent`。 |
| VS Code 扩展 | 支持（面板内 `/plugins` 或共用 CLI 安装结果） | 生效 | 与 CLI 共用 `~/.claude/settings.json` 与仓库配置；改动即时作用于当前窗口会话。同样需注意 GUI 环境的 `PATH`。 |
| JetBrains IDE 插件 | 走终端 CLI（`/plugin` 或 `claude plugin`） | 生效 | 官方插件本身是在 IDE 内置终端运行本机 `claude` CLI，与 CLI 完全一致。 |
| Web（`claude.ai/code`）/ 移动端 | 需经 claude.ai 账号同步，不用本机插件 | 云会话不生效；Remote Control 随本机宿主机 | 云端沙箱没有本机 `aigit-agent` 与本地仓库；Remote Control 连接本机会话时，hook 仍在本机执行。 |

---

## 5. 没解决的

1. **旧版 Claude Code 的 `Stop` 缺少 `background_tasks` 字段（还留着）**：无法从 payload 得知是否还有后台命令或后台子 agent 在跑。当前缺失或 `null` 映射为 `settled: null`，留给核心结合本回合工具事件和工作区变化判断。
2. **`session_crons` 的 settled 语义（已查清并采用）**：官方将 `background_tasks` 描述为 Stop 时仍运行的任务清单，`session_crons` 是已登记的计划任务。当前 settled 只依赖 `background_tasks`，忽略周期任务，避免定时任务长期阻止正常落地。
3. **同一 `TurnEnd` 的可续行差异（已解决）**：`Host::can_reply` 现接收 `&HookEvent`；`Stop` 设置 `can_continue: true`，`StopFailure` 设置 `false` 并作为观测事件登记。
4. **缺少 `SessionEnd` 时刻（已解决）**：新增 `Moment::SessionEnd`，Claude `SessionEnd` 已登记并只供观察。
5. **子 agent 工具调用身份（已解决）**：新增 `HookEvent.subagent`，Claude 从 `agent_id`、`agent_type` 解析。
6. **`CLAUDE_CODE_MESSAGING_SOCKET` 消息体格式（还留着）**：文档公开了 socket 与认证行，没有稳定公开第二行消息体协议。唤醒功能暂不实现，需要正式协议或针对目标版本的真会话验证。
7. **GUI 的 `PATH`（还留着）**：桌面端与 IDE 实际启动环境未在本机验证。README 给出系统 `PATH` 或 `settings.json` `env.PATH` 配置说明；Desktop WSL 会话不支持插件是已确认的平台限制。
8. **Windows 无 Git Bash 的 hook 失败处理（已处理，旧版兼容性待验证）**：`PreToolUse` 增加 `onFailure: "continue"`。该字段从 Claude Code 2.1.295 起支持，README 将完整 hook 配置建议版本更新到 2.1.295+。
9. **Stop 的非报错续行格式（已查清并采用）**：继续使用兼容性更广的 `decision: "block"` 与 `reason`。
10. **未运行真实模型会话（按约束保留）**：目标版本的实际 hook 载荷与 GUI 行为仍需有 Claude Code 会话时确认，本轮只做插件包离线校验和测试。

---

## 第一轮改动与验证（合并前）

### 改动与新增文件

- 修改 `aigit-plus/aigit-agent/src/hosts/claude.rs`：实现 `Claude` 的 `Host` trait（`parse`、`can_reply`、`render`）。未改 `Cargo.toml` 及任何共用或其他宿主文件。
- 新增 `aigit-plus/aigit-agent/hosts/claude/`：
  - `.claude-plugin/plugin.json`：插件清单（插件名 `aigit-agent`，避开 `claude-*` 保留前缀）。
  - `.claude-plugin/marketplace.json`：本地市场清单（`aigit-local`，`source: "./"`），使插件目录可直接通过 `claude plugin install aigit-agent --marketplace <路径>` 安装。
- `hooks/hooks.json`：第一轮登记 6 个 hook，包含 `SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`Stop`；第二轮再加入 `StopFailure` 和 `SessionEnd`。
  - `README.md`：安装、确认、卸载命令及各前端生效情况说明。
- 新增 `aigit-plus/aigit-agent/tests/claude_{events,tools,reply,e2e}.rs`：当前覆盖 hook 解析、工具写路径、只读工具、shell 前后台、失败与打断、旧版兼容、无关事件与错误输入，覆盖全部 `(Moment, Reply)` 的 `can_reply` 与 `render`，并通过真实二进制和临时 `HOME` 完成端到端及插件包安装校验。
- 新增 `docs/plus/agent/hosts/claude.md`：本记录。

### 验证命令与结果

在 `CARGO_TARGET_DIR=/dev/shm/aigit-agent-ws/target-claude`、`TMPDIR=/dev/shm/aigit-agent-ws/tmp-claude`、`CARGO_BUILD_JOBS=4` 下运行：

- `cargo test -p aigit-agent --test claude`：11 passed, 0 failed（含 `validate_and_smoke_install_plugin_package_in_temp_home`，内部在临时 `HOME` 执行 `claude plugin validate --strict`、`claude plugin install`、`claude plugin list --json`、`claude plugin uninstall`、`claude plugin marketplace remove`）。
- `cargo clippy -p aigit-agent --all-targets -- -D warnings`：通过，0 warning。
- `cargo fmt -p aigit-agent -- --check`：通过。
- 在临时 `HOME` 手动复核 `claude plugin validate --strict aigit-plus/aigit-agent/hosts/claude` 与 `claude plugin details aigit-agent@aigit-local`：校验通过，识别 8 个 hook、常驻上下文开销 `~0 tok`。

## 第二轮改动

- 新增 `SessionEnd` 观测与 `StopFailure` 不可续行的 `TurnEnd`。`Host::can_reply(&HookEvent, ...)` 现在只允许正常 `Stop` 带回 `Continue`。
- `HookEvent` 显式记录 `hook_name` 和子 agent 身份。Claude 从 `agent_id` 与 `agent_type` 提取子 agent，`AfterTool` 输出事件名改用规范化的 `hook_name`。
- 第二轮当时将缺失的 `background_tasks` 映射为 `false`；本轮改为 `None`，供核心结合工具事件和工作区变化判断。插件新增两个 hook，`PreToolUse` 设置 `onFailure: "continue"`，完整配置建议 Claude Code 2.1.295 或更高版本。
- 本轮共享字段和回复规则变更的理由见本目录的 [适配对照](README.md)。本轮验证统一记录在该工作区最终变更中。
