# Claude Code 适配记录

本文记录 `aigit-agent` 对 Claude Code（基线 `claude 2.1.335`，插件包名 `aigit-agent`，
市场名 `aigit`）的协议细节。四家统一对照（回话能力、前端支持、安装与子 agent 汇总）
见 [README.md](README.md)。

随包的 `aigit-agent-claude` 处理原生事件、装卸与叫醒。市场中的 hook 执行
`<已登记的绝对路径> hook <事件>`，需要 `aigit-agent` 决策时使用 [v1 协议](../host-wire.md)。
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
  残留的前台/试探占位并由 `aigit-agent` 直接从 `.git` 刷新 HEAD；核心靠
  `can_reply` 区分能否回话（Claude 在 `BeforeModel` 对非 `Nothing` 一律返回 `false`）。
- **未登记事件**：`SubagentStart`（按需读旁文件）、`PreCompact`/`PostCompact`（压缩后会
  发 `SessionStart(source: "compact")`）及其他无关事件均不登记。
- **渲染格式**：
  - `PreToolUse` 的 `Bash` 命中[直接测试和编译](README.md#直接测试和编译)时，`hookSpecificOutput.updatedInput` 复制原输入，只替换 `command`，保留描述和其他工具参数。需要支持独立 `updatedInput` 的 Claude Code。PowerShell 的语法不同，直接放行。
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
  - `BeforeTool` 仍只给前台占位工具建立 `hold`；宿主报告的写入路径由 `aigit-agent` 统一查找来源，并按回复能力送出附注。其余无写入路径的工具快速短路返回。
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
  与可选 `CLAUDE_CONFIG_DIR`，存入目录状态文件（权限 `0600`），按 Claude 会话号独立保存，结束时清零。`SessionStart(source: compact)` 和恢复会话都沿用各自的登记。同目录文件共用，测试会互相影响，改动会一起落地。需要隔离时用 `aigit connect`。
- 叫醒前先按套接字文件名直查 `${CLAUDE_CONFIG_DIR:-~/.claude}/sessions/<stem>.json`，
  未命中再按 mtime 从新到旧全扫 `*.json`（单文件限 64 KiB），核对 `sessionId` 一致且
  `status == "idle"`。
- 核对通过后走 `aigit_plugin_kit::platform::connect_unix_timeout` 带超时直连（3 秒连接与
  读写超时，**不再为超时另起分离后台线程**），发 `auth` + `user` 两行 JSON 后关闭。
- 用户照常启动 `claude` 即可，不用配 `wake-token`。失败、非 Unix 平台、`--bare` 或
  `crossSessionInbound` 拒绝时自动退回下一轮送达。

## 4. Windows 版打开 WSL 里的仓库

Windows 版 Claude 打开 `\\wsl.localhost\<发行版>\…`（或 `\\wsl$\…`）时，hook 由 Windows 版 `aigit-agent-claude` 接到，
再转给这个发行版里登记的程序。共享目录不支持文件锁，Windows 程序直接操作它会报 `os error 1`，什么也记不下。

- **怎么转**：看载荷里的 `cwd`。在 WSL 共享目录下就运行 `wsl.exe -d <发行版> --cd <Linux 目录> --exec /bin/sh`，
  由它读仓库的 `aigit-agent.host.claude.path` 并执行 `<程序> hook <事件>`。回话和退出码原样返回，记录、落地都在 WSL 里完成。
  其他目录走原来的路径。
- **换路径**：只换 `Host::wsl_path_fields` 列出的字段（`cwd`、`transcript_path`、`file_path` 等），任意层级都换。
  共享目录前缀去掉，`C:\…` 换成 `/mnt/c/…`。命令、请求原话和文件内容不动。
- **不用转的先挡掉**：读文件等不需要回话的 `PreToolUse` 在 Windows 一侧直接结束。2026-12-27 实测约 17 毫秒，转进 WSL 的事件约 0.2 秒。
- **没接入的仓库**：发行版里的目录没有 aigit 中心时不出声。有中心但没登记 Claude 时报错，并给出登记命令。
- **两边都要装**：Windows 上装 aigit 和插件，WSL 里照常 `aigit setup`。
- **接没接上**：在 WSL 里运行 `aigit setup --host claude --check`。WSL 可能关掉了 Windows 盘挂载和 interop，
  Windows 程序又查不了共享目录里的仓库，所以只看有没有真的收到过。每次转接都在 `.git/aigit/agent/windows-claude` 留时间，
  收到过就报 `windows_claude_connected` 和最近一次是多久前，没收到过报 `windows_claude_not_seen` 和装法（都在 `notices` 里）。
  Windows 那边后来卸掉的，要从“多久前”看出来。WSL 里的 Claude 自己没接上时，汇总不带这条提示。
- **子 agent 的上下级**：要读 Windows 盘上的对话记录。WSL 关掉了自动挂载时读不到，按血缘未知处理。
- **核对过的**：2026-12-27 用桌面版（内置 `claude 2.1.358`）在临时仓库开真会话，`cwd` 是 `\\wsl.localhost\ubuntu-24.04\…`，
  请求原话、起止、回复和 `Bash` 改的文件都有记录并落地。那次没用到 `Edit`，`file_path` 的转换由测试覆盖。
- **还不支持**：闲着时叫醒（退回下一轮送达）、映射成盘符的共享目录、改过 `/mnt` 挂载位置的发行版，
  以及会话开在 Windows 目录却去改 WSL 里的文件。

## 5. 额度查询与停止原因

适配器在 `metadata` 中声明 `"quota":true` 与 `"stop_reason":true`，协议与字段约束见 [../quota.md](../quota.md)。

- **额度查询（`quota`）**：通过官方非交互流式接口运行本地命令 `/usage`（`claude --print --verbose --input-format=stream-json --output-format=stream-json --no-session-persistence --strict-mcp-config --settings={"disableAllHooks":true}`，按需附带 `--model=<模型>`），向 stdin 发送 `{"type":"user","message":{"role":"user","content":"/usage"}}`。该命令本地完成（`local_command: "usage"`、`duration_api_ms: 0`），不发起模型推理，不调用未公开内部接口。
  - 解析助手消息的实验性字段 `usage_report.rate_limits.limits[]`：按 `kind` 识别 5 小时（`session`/`five_hour` → `18000` 秒）与 7 天（`weekly_all`/`weekly_scoped`/`seven_day` → `604800` 秒）窗口，按 `scope.model` 对请求或当前默认模型过滤；多窗口同时耗尽时取最晚 `resets_at`；结合 `extra_usage` 区分可用（`extra_usage`）、已耗尽（`extra_usage_exhausted`）与无上限未知（`extra_usage_unknown`）。
  - 实验性字段缺失或条件不满足时降级为 `state: "unknown", complete: false`，给出固定原因码（`not_logged_in`、`api_key_no_plan_quota`、`usage_report_missing`、`rate_limits_missing`、`partial`、`no_known_windows`）。
- **停止原因（`stop-reason`）**：只读 `<CLAUDE_CONFIG_DIR>/projects/<项目>/<会话>.jsonl` 的主线程记录（忽略 `isSidechain` 子 agent 记录与纯 `tool_result`），按 `--turn`（`promptId`/`turnPromptId`/`uuid`/`user_message_uuid`）或 `--start`（±5 秒或落入轮次区间；多轮命中判歧义返 `unknown`）匹配单轮。
  - 无人值守启动保持 `--print --permission-mode=bypassPermissions`，不改输出格式：实测两种输出写入 `.jsonl` 的结构化记录一致；改成 `stream-json` 会让 `aigit-dispatch` 截断 300 字符的 `last_line` 看到原始 JSON，且 `stop-reason` 只传会话与轮次、不传派工日志路径。
  - 仅按结构化字段归类，不匹配报错文本：`rate_limit_event.rate_limit_info` 的 `status == "rejected"`（`errorCode == "credits_required"` → `billing`，其余 → `quota` 并带 `resetsAt`）；`assistant.error` / `apiError`（`authentication_failed`/`oauth_org_not_allowed`/`account_on_hold`/`cloud_credential_error`/`no_credential` → `auth`；`billing_error` → `billing`；`rate_limit` 仅在同轮有 `rate_limit_event` 拒绝或 `system/api_retry.usage_limit.resets_at` 时判 `quota`，单独 `rate_limit`/429 或 `overloaded` 判 `rate_limit`；`server_error` 结合 `api_retry` 的 `overloaded`/`no_response` 细分 `rate_limit`/`network`/`other`）；`result` 的 `startup_failure_reason`、`api_error_status`、`subtype`、`terminal_reason`。仅有中间重试、警告事件、后续恢复正常或纯文本报错均答 `unknown`。
- **实测与文档边界**：
  - **本机实测（Mac，`claude 2.1.357`，未登录、只读）**：`claude auth status --json` 约 215 ms 确认未登录；`aigit-agent-claude quota` 单次端到端约 2.5 s（暖态直调 `/usage` 约 640–700 ms），`duration_api_ms: 0`，返回 `state: "unknown", reason: "not_logged_in"`；隔离临时 `CLAUDE_CONFIG_DIR` 下实测无人值守 `--print` 落盘 `.jsonl` 的 `assistant.error = "authentication_failed"` / `apiError = "no_credential"`，`aigit-agent-claude stop-reason` 约 15 ms 返回 `reason: "auth"`。
  - **仅来自官方文档与脱敏单元测试（未实测在线订阅与耗尽）**：已登录 claude.ai 订阅的 `usage_report.rate_limits` 在线返回与网络耗时；`rate_limit_event`、`system/api_retry`（含 `usage_limit`/`no_response`/`overloaded`）、`billing_error` 及 `result` 错误字段的映射均依据 Claude Code 与 Agent SDK TypeScript 官方文档并以脱敏样例单测覆盖；历史 `.jsonl` 在真实耗尽时是否完整保留 `rate_limit_event` 与 `api_retry` 尚未经已登录订阅实测证实。

## 6. 已知局限

- 旧版 `Stop` 缺 `background_tasks` 时为 `Unverified`，记为未确认空闲且不主动释放已有后台占位；
  没有确认过的后台占位时回合结束照常落地，有就等它放掉（新回合结束报空清单或 `backgroundHold` 到期）。
- 跨会话第二行消息格式未公开，且消息进入模型前会被宿主包上来源提示框。
- 原生 Windows 命名管道暂未接入；Desktop WSL 与云会话不加载本机插件。

完整前端支持见 [README.md](README.md)。
