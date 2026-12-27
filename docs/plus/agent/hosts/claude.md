# Claude Code 适配记录

本文记录 `aigit-agent` 对 Claude Code（基线 `claude 2.1.335`，插件包名 `aigit-agent`，
市场名 `aigit`）的协议细节。四家统一对照（回话能力、前端支持、安装与子 agent 汇总）
见 [README.md](README.md)。

随包的 `aigit-agent-claude` 处理原生事件、装卸与叫醒。市场中的 hook 执行
`<已登记的绝对路径> hook <事件>`，需要底座决策时使用 [v1 协议](../host-wire.md)。
运行 `aigit setup --host claude --check` 核对登记与安装，详见[安装说明](../../../../aigit-plus/aigit-agent/hosts/claude/README.md)。

## 子 agent 实测事实

1. **身份识别**：`Agent` 自身的前后 hook 属于调用方；子 agent 的工具调用和
   `SubagentStop` 带同一 `agent_id`，主 agent 无此字段。
2. **多级血缘**：主 agent、子 agent、子 agent 的子 agent 共用 `session_id`。直接上级
   从根 transcript 同名目录下的 `subagents/agent-<id>.meta.json` 读取：`spawnDepth: 1`
   归主 agent，更深层级读 `parentAgentId`；读不到则记为血缘未知，不按一级算。
3. **续行与上下文**：`SubagentStop` 回 `{"decision":"block","reason":...}` 可让子 agent
   续跑，二次停止带 `stop_hook_active: true`。子 `PostToolUse` 回的 `additionalContext`
   进入该子 agent 自身上下文。
4. **隔离工作目录**：`isolation: worktree` 时，子 agent 的工具和 `SubagentStop.cwd`
   指向 `.claude/worktrees/agent-<id>`，主 agent 留在原工作目录。

## 1. 原生 hook 与协议要点

- 命令型 hook 通过 stdin 收 JSON、stdout 回单行 JSON（退出码 `0`）；空 stdout 表示静默。
- 单个 hook 的 `additionalContext` 上限为 **10,000 字符**。
- 登记 10 个 hook：`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、
  `PostToolUseFailure`、`PostToolBatch`、`SubagentStop`、`Stop`、`StopFailure`、`SessionEnd`。
- **`PostToolBatch` 归入 `Moment::BeforeModel`**：用于每批并行工具完成后立即回收权限被拒
  残留的前台/试探占位并由底座直接从 `.git` 刷新 HEAD；核心靠
  `can_reply` 区分能否回话（Claude 在 `BeforeModel` 对非 `Nothing` 一律返回 `false`）。
- **未登记事件**：`SubagentStart`（按需读旁文件）、`PreCompact`/`PostCompact`（压缩后会
  发 `SessionStart(source: "compact")`）及其他无关事件均不登记。
- **渲染格式**：
  - `SessionStart` / `UserPromptSubmit` / `PreToolUse` / `PostToolUse` / `PostToolUseFailure`
    带回 `Reply::Context` 时输出 `{"hookSpecificOutput":{"hookEventName":...,"additionalContext":...}}`；
    `PreToolUse` 拦下未读整文件覆写（`Reply::Deny`）时输出
    `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":...}}`。
  - `Stop` / `SubagentStop`（超时 630 秒）带回 `Reply::Continue` 时输出
    `{"decision":"block","reason":...}`；`StopFailure` 与 `SessionEnd` 只观察不回话。

## 2. 字段解析规则

- **前台与后台占位工具（`ToolHoldSpec`）**：
  - 后台启动：`Monitor` 或 `tool_input.run_in_background == true`；
  - 前台占位：`Bash`、`PowerShell`、`MultiEdit`、`REPL`；
  - 整文件覆写检查：`Write`（不占 `hold`，仅在目标文件已存在且挂着未读 `caught-up` 时拦下）；
  - `BeforeTool` 仍只给前台占位工具建立 `hold`；宿主报告的写入路径由公共底座统一查找来源，并按回复能力送出附注。其余无写入路径的工具快速短路返回。
- **`writes`**：
  - `Edit`、`Write`、`MultiEdit` 取 `tool_input.file_path`（`MultiEdit` 另扫 `edits`）；
    `NotebookEdit` 取 `notebook_path`（兜底 `file_path`）；抽不到路径返回 `None`。
  - 已核对的内置只读工具（`Read`、`NotebookRead`、`Glob`、`Grep`、`LS`、`WebFetch`、
    `WebSearch`、`LSP`、`AskUserQuestion`、`Todo*`、`Task*`、`*PlanMode`、`ToolSearch`、
    `ListAgents`/`SendMessage`、`Cron*` 等）返回 `Some(vec![])`。
  - `Bash`/`PowerShell`/`Monitor`/`Agent`/`Task`/`Workflow`/`REPL`/`Skill`/MCP/未知工具
    一律返回 `None`（不采用 beta 级的 `bashEditDiff`）。
- **`reads` 与 `looks`**：`Read` 无范围/分页参数或 `tool_response.file` 覆盖全文时记入
  `reads`（成功时静默清 `caught-up`），否则只记入 `looks`；`NotebookRead` 及带 `path` 的
  `Grep`/`Glob`/`LS` 记入 `looks`。
- **`command`、`background` 与 `ok`**：
  - `Bash`/`PowerShell`/`Monitor` 取 `tool_input.command`。
  - `PostToolUse` 带 `backgroundTaskId`、`backgroundedByUser: true`、`timedOutAfterMs`
    或 `status` 为 `"async_launched"`/`"remote_launched"` 时标 `background = true` 且 `ok = None`。
  - `PostToolUseFailure` 恒为 `ok = Some(false), background = Some(false)`。
  - `PostToolUse` 优先看 `interrupted`/`is_error`/`isError` 和显式 `exit_code`；
    前台 `Bash`/`PowerShell` 无 `exit_code` 时，仅当 `stdout` 为字符串且 `interrupted == false`
    判 `Some(true)`；内置工具返回纯字符串错误时判 `Some(false)`。
- **`TurnEnd` 与 `TurnDisposition`**：
  - `StopFailure` 或带错误/打断/异常 `stop_reason` → `Failed`；
  - `background_tasks` 非空 → `WaitingBackground`；
  - `background_tasks` 为空数组且无错误（`session_crons` 定时任务不阻塞）→ `Complete`；
  - 缺失或 `null`（旧版载荷）→ `Unverified`。
  - `continued` 取 `stop_hook_active`（默认 `false`）。

## 3. 叫醒（`wake`）

已接入（仅 Unix，见 [../wake.md](../wake.md)）：

- 主 agent hook 时从环境读 `CLAUDE_CODE_MESSAGING_SOCKET`、`CLAUDE_CODE_MESSAGING_TOKEN`
  与可选 `CLAUDE_CONFIG_DIR`，存入目录状态文件（权限 `0600`），换会话时清零。
- 叫醒前先按套接字文件名直查 `${CLAUDE_CONFIG_DIR:-~/.claude}/sessions/<stem>.json`，
  未命中再按 mtime 从新到旧全扫 `*.json`（单文件限 64 KiB），核对 `sessionId` 一致且
  `status == "idle"`。
- 核对通过后走 `aigit_plugin_kit::platform::connect_unix_timeout` 带超时直连（3 秒连接与
  读写超时，**不再为超时另起分离后台线程**），发 `auth` + `user` 两行 JSON 后关闭。
- 用户照常启动 `claude` 即可，不用配 `wake-token`。失败、非 Unix 平台、`--bare` 或
  `crossSessionInbound` 拒绝时自动退回下一轮送达。

## 4. 已知局限

- 旧版 `Stop` 缺 `background_tasks` 时为 `Unverified`，记为未确认空闲且不主动释放已有后台占位；
  没有确认过的后台占位时回合结束照常落地，有就等它放掉（新回合结束报空清单或 `backgroundHold` 到期）。
- 跨会话第二行消息格式未公开，且消息进入模型前会被宿主包上来源提示框。
- 原生 Windows 命名管道暂未接入；Desktop WSL 与云会话不加载本机插件。
- Windows 上的 Claude 打开 `\\wsl.localhost\…` 里的仓库时，Windows 版 `aigit-agent-claude` 用不了：
  WSL 共享目录不支持文件锁，每个 hook 都报 `os error 1`，什么也记不下。2026-12-27 在临时仓库试过，
  让 hook 经 `wsl.exe` 调用 WSL 里的同名程序，并把载荷里的 Windows 路径换成 Linux 路径，
  记录、版本和落地都正常，每个 hook 约 0.3 秒。事件是按真实格式手工喂的，还没用真会话验证，也没做进宿主包。
  完整前端支持见 [README.md](README.md)。
