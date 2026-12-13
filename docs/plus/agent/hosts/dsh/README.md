# `dsh`（DeepSeek Harness）适配记录

本文记录 `aigit-agent` 对 `dsh 0.2.2-rc.1` 的桥接协议与实现细节（插件包名已统一为
`aigit-agent`，目录 `aigit-plus/aigit-agent/hosts/dsh/`）。四家统一对照（回话能力、
前端支持、安装与子 agent 汇总）见 [../README.md](../README.md)，叫醒协议见 [wake.md](wake.md)。

## 子 agent 源码事实

1. **身份与血缘**：本地子 agent 经过 `tools/pre-execute` 和 `tools/post-execute`，按
   `session.header.origin === 'subagent'` 识别。`header.parentSession` 是直接上级，
   `delegationDepth === 1` 为主 agent 派发，桥接传 `parent_is_root: true` 并省略 `parent`。
   确认直属主会话的编号后，桥接另传 `subagent.root_session`。`session_id` 仍记录子任务号。
   适配器将主会话号交给底座核对归属。更深层级只传直接上级 `parent`。缺少深度时可核实一层
   活动父会话，证据不足或冲突则保留未知。子任务的 `session/disposed` 不重新激活它或结束主会话。
2. **结束与续行**：本地子 agent 的 `agent/turn-stopping` 在无活动后台任务时标为结束并登记
   去重，收到 `Continue` 对该子 agent 调 `steer`；异常 `turn/end` 与未重复的父侧
   `subagent/end` 仅做事后通知、不可续行。
3. **上下文与工作目录**：子工具结果追加到该子 agent 的 `additionalContexts`，不调上级
   `inject`；`cwd` 按子 session 查 `workingDirectory`，不冒充主 agent 目录。

## 1. 进程内桥接与 JSON 协议

`dsh` 扩展基于 `@deepseek-ai/cordis` 进程内插件包（Profile Bundle）。`hosts/dsh/` 是零
第三方运行时依赖的 TypeScript 插件（编译产物 `lib/` 入库并由测试核对一致），接住以下
Cordis 事件并通过 stdin/stdout JSON 调用 `aigit-agent hook dsh <hook>`：

- `agent/created` / 无错 `compaction/end` → `session-start`（`Reply::Context` 调 `agent.inject`）
- `session/disposed` → `session-end`（仅观察）
- `agent/pre-step`（`step == 1` → `turn-start`，`step >= 2` → `before-model`；`Context` 追加到 `messages`）
- `tools/pre-execute` → `before-tool`（按与 `aigit-agent hosts --emit-matchers` 对齐的
  `FOREGROUND_HOLD_TOOLS`、`WHOLE_FILE_WRITE_TOOLS`（`write`）和 `run_in_background === true`
  转发，其余跳过不起子进程；收到 `{"action":"deny","reason":...}` 时返回 `{ kind: 'deny', reason }`
  拦下未读整文件覆写，含 `write` 与 `apply_patch` 的 `*** Add File:`）
- `tools/post-execute` → `after-tool`（不绑 `exec.signal`；`Context` 追加到 `additionalContexts`）
- `agent/turn-stopping` / 未经前者上报的 `turn/end` / 未去重的 `subagent/end` → `turn-end`
  （不绑 `AbortSignal`，超时统一 **630 秒**；仅 `agent/turn-stopping` 可 `Continue` 调 `agent.steer`）

普通事件超时 10 秒；超时时 Unix 用进程组、Windows 用 `taskkill /T /F` 杀整棵子进程树。
同会话的 `before-tool`、`after-tool`、`pre-step`、`turn-end` 与 `session-end` 串行执行。
`stdout` 协议：`Nothing` 为空，`Context` 为 `{"action":"context","text":"..."}`，
`Deny` 为 `{"action":"deny","reason":"..."}`，`Continue` 为 `{"action":"continue","reason":"..."}`。

## 2. 字段解析规则

- **`TurnEnd` 与 `TurnDisposition`**：
  - `stop_reason` 为 `"completed"`、`active_jobs == 0`、`active_subagents == 0` 且无 `error` → `Complete`；
  - `has_background_work == true` 或任一活动计数 > 0 → `WaitingBackground`；
  - `"aborted"` / `"error"` / `"blocked"` / `"max-tokens"` / `"interrupted"` / `"forked"`、
    `aborted == true` 或非空 `error` → `Failed`；
  - 原因不认识或任一活动计数缺失且无未完成证据 → `Unverified`（未加载 `jobs` 服务时传 `0`，
    查询抛异常时传 `null`）。
  - `continued` 由桥接按会话跟踪 `continuedTurn`，`turn/end` 时清零。
- **`writes`**：
  - `write`/`edit` 取 `file_path`（兼容 `path`）；`str_replace_editor` 除 `view` 外取 `path`；
  - `apply_patch` 按与 Codex 共用的解析器取 `Add`/`Update`/`Delete`/`Move to`（空补丁为 `Some(vec![])`）；
  - 已知只读工具（`read`、`read_image`、`glob`、`grep`、`working_directory`、`todo_write`、
    `ask_user_question`、`present`、`skill`、`web_*`、`job_*`、`terminal_read/list` 等）为 `Some(vec![])`；
  - `bash`/`pwsh`/`terminal_send`/`run_code`/`subagent*`/`workflow`/`ralph`/未知工具为 `None`。
- **`reads` 与 `looks`**：`read` 和 `str_replace_editor(view)` 无范围参数时记入 `reads`，
  带范围参数只记入 `looks`；`glob`/`grep` 带 `path` 记入 `looks`。
- **`command`、`background` 与 `ok`**：
  - `BeforeTool`：`ok` 恒为 `None`；**仅 `run_in_background == true` 时 `background = true`**
    （`subagent*` 不在工具前预标后台）。
  - `AfterTool`：`is_error == true` 判 `(Some(false), false)`；一次性 `bash`/`pwsh` 读
    `value.kind`（兼容旧 `meta`）：`background`/`promoted` 为 `(None, true)`，`foreground`
    按 `exitCode == 0` 且无异常判；持久 shell 从末尾 256 字符 `status_tail` 识别退出码；
    `apply_patch` 另查 `operations[*].status == "completed"` 与 `!cancelled`；
    `subagent*` 的 `value.kind == "activation"` 为 `(Some(true), true)`。

## 3. 叫醒与前端支持

- 空闲叫醒由桥接内置的本机 TCP 入口（带随机口令）提供，详见 [wake.md](wake.md)。
- 前端按 `dsh` profile 安装（`headless`、`web`、`acp`、`sdk`；`desktop` 为保留 profile
  需由桌面应用管理），完整对照见 [../README.md](../README.md)。

## 4. 已知局限

- 保留的 `desktop` profile 不能用外部 `dsh plugin` CLI 直接操作。
- 持久 shell 与交互 PTY 无法稳定判定退出码时 `tool.ok` 保持 `None`。
- PTC `run_code` 内直接调 Node `fs` 及 `apply_patch` 中途失败由后续工作区快照兜底。
- `session/disposed` 可能伴随回滚或移除，仅作观察；GUI 与独立 IDE 未做真机实测。
