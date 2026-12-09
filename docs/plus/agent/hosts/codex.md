# Codex 适配记录

本文记录 `aigit-agent` 对 Codex（实测基线 `codex-cli 0.173.0`，插件包名 `aigit-agent`，
市场名 `aigit`）的协议细节。四家统一对照（回话能力、前端支持、安装与子 agent 汇总）
见 [README.md](README.md)。

## 子 agent 实测事实

1. **身份识别**：子线程的工具 hook 与 `SubagentStop` 带同一 `agent_id`，主线程无此字段。
2. **多级血缘**：多级嵌套共用根 `session_id`。直接上级读子线程 transcript 首行
   `session_meta.payload.source.subagent.thread_spawn.parent_thread_id`（`SubagentStop`
   需读 `agent_transcript_path`；`--ephemeral` 可能无文件）。
3. **续行与上下文**：`SubagentStop` 回 `{"decision":"block","reason":...}` 可让子线程
   继续执行；子 `PostToolUse` 的 `additionalContext` 进入该子线程自身上下文。

## 1. 插件包、信任机制与原生 hook

- **插件布局**：`.codex-plugin/plugin.json`（清单）、`.agents/plugins/marketplace.json`
  （本地市场 `aigit`）、`hooks/hooks.json`（登记 8 个事件：`SessionStart`、`UserPromptSubmit`、
  `PreToolUse`、`PostToolUse`、`SubagentStop`、`Stop`、`Interrupt`、`SessionEnd`）。
- **必须审阅信任**：本地插件 hook 初始为 `trustStatus: "untrusted"`，未信任会被静默跳过。
  交互模式在 TUI 运行 `/hooks`（或桌面端 Settings -> Hooks）信任，状态写入
  `$CODEX_HOME/config.toml` 的 `[hooks.state."aigit-agent@aigit:..."]`；非交互 `codex exec`
  可传 `--dangerously-bypass-hook-trust`。
- **未登记事件**：`PreModelRequest`（仅观测，不登记以免白起子进程）、`PostModelRequest`、
  `PermissionRequest`、`PreCompact`/`PostCompact`、`SubagentStart` 及未知事件返回 `Ok(None)`。
- **渲染格式**：
  - `SessionStart` / `UserPromptSubmit` / `PreToolUse` / `PostToolUse` 回 `Reply::Context`
    输出 `{"hookSpecificOutput":{"hookEventName":...,"additionalContext":...}}`；`PreToolUse`
    拦下未读整文件覆写（`Reply::Deny`）输出
    `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":...}}`。
  - `Stop` / `SubagentStop`（超时 630 秒）回 `Reply::Continue` 输出平铺
    `{"decision":"block","reason":...}`（`Stop` 拒绝 `hookSpecificOutput`）；
    `Interrupt` 与 `SessionEnd` 不可续行。

## 2. 字段解析规则

- **前台与后台占位工具（`ToolHoldSpec`）**：
  - 后台启动：`tool_input.run_in_background == true` 或 `tool_input.background == true`；
  - 前台占位：`Bash`、`bash`、`shell`、`shell_command`、`exec_command`、`local_shell`、
    `apply_patch`、`MultiEdit`；
  - 整文件覆写检查：`Write` 及 `apply_patch` 的 `*** Add File:`（`Add File` 会静默覆写已有文件，
    命中未读 `caught-up` 时在 `PreToolUse` 拦下且不占 `hold`；`Update File` 不拦）；
  - 其余普通工具在 `BeforeTool` 经轻量 serde 窥探短路返回。
- **`writes`**：
  - `apply_patch`：从 `tool_input.input`/`patch`/`command` 或纯字符串解析 `Add`/`Update`/
    `Delete`/`Move to`（移动两端都收）；解析不出路径返回 `None`。
  - `Edit`、`Write`、`MultiEdit`、`NotebookEdit`：取 `file_path`/`notebook_path`/`path`
    （`MultiEdit` 另扫 `edits`）；缺失返回 `None`。
  - Shell 类工具与未知/MCP 工具返回 `None`；已知只读工具（`read_file`、`list_dir`、
    `grep_files`、`find_files`、`view_image`、`web_search`、`update_plan`、
    `request_user_input` 及 Claude 兼容只读名）返回 `Some(vec![])`。
- **`reads` 与 `looks`**：`read_file`/`Read` 无范围/缩进切片参数时记入 `reads`
  （`ok == Some(true)` 才静默清 `caught-up`），其余只记入 `looks`；`list_dir`/`grep_files`/
  `find_files`/`Grep`/`Glob`/`LS` 带路径时记入 `looks`。
- **`command`、`background` 与 `ok`**：
  - Shell 类工具支持字符串/argv 数组 `command` 与 `exec_command` 的 `cmd`。
  - `PostToolUse` 已标后台（含 `process_id` 且无 `exit_code`、非空 `backgroundTaskId` 等）
    时 `ok = None`；否则优先看 `interrupted` 与 `exit_code`，其次顶层 `success`/`is_error`
    和结构化 `status`；纯字符串 `tool_response` 无顶层状态时填 `None`（不猜退出码）。
- **`TurnEnd` 与 `TurnDisposition`**：
  - `Interrupt`、错误或打断字段 → `Failed`；
  - `fully_idle: false` / `fullyIdle: false`、后台标志为真、非空 `background_tasks` 或
    正数活动计数 → `WaitingBackground`；
  - 载荷提供明确空闲证据（空 `background_tasks`、`fully_idle: true`、
    `has_background_tasks: false`）且无相反证据 → `Complete`；
  - 标准 Codex `Stop` schema 无后台清单，归为 `Unverified`；`SubagentStop` 同样按上述
    规则解析（无明确空闲清单时归 `Unverified`，不再错误固定为 `Unknown`）。
  - `continued` 取 `stop_hook_active`（默认 `false`）。

## 3. 叫醒（`wake`）

已在 `codex-cli 0.173.0` 实测接入（见 [../wake.md](../wake.md)）：

- `wake_address` 从 `transcript_path` 反推 `$CODEX_HOME`；`--ephemeral` 拿不到持久化目录时
  明确返回叫不醒，不退回全局环境。
- 排队前用共享锁探测 `$CODEX_HOME/thread-writer-locks/<session_id>.lock`：仅 `WouldBlock`
  （活着的 TUI 持锁）才发 `codex queue --thread <id> --message <text>`；若有可连的
  `app-server-control.sock`，额外加 `--remote unix://`。
- 命令设 10 秒超时，通过 `aigit_plugin_kit::platform::run_with_timeout` 让子进程自成进程组
  （Unix 进程组 / Windows Job Object），超时时**整棵进程树一起杀掉**。
- 标准 `Stop` 为 `Unverified`，核心记为**未确认的闲着**（`IdleState::Idle { since, confirmed: false }`）；
  没有确认过的后台占位时回合结束照常落当前版本，且因 Codex 标明 `wake_checks_idle`（`codex queue` 不打断进行中的回合），
  此时照常叫醒。

## 4. 已知局限

- 插件 hook 装后默认 `untrusted`，需人工 `/hooks` 信任或 `--dangerously-bypass-hook-trust`。
- 纯字符串 `PostToolUse` 导致 `tool.ok == None` 时，无法触发“检查通过当场落”，仍照常在提交、信号 4/5 和回合结束落地。
- `codex queue` 属实验命令且 TUI 轮询约有 5 秒延迟；桌面端与 VS Code 扩展未在本机 GUI 实测。
  完整前端支持见 [README.md](README.md)。
