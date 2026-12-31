# Antigravity（`agy`）适配记录

本文记录 `aigit-agent` 对 Google Antigravity（实测基线 `agy 1.5.25`，兼容 `1.5.21`–`1.5.25`）
的协议细节。`agy` 已迁出为独立宿主适配器程序 `aigit-agent-agy`（宿主名 `agy`，经 `host-wire` v1 与 `aigit-agent` 通信，见 [adapters/agy/README.md](../../../../aigit-plus/aigit-agent/adapters/agy/README.md) 与 [hosts/agy/README.md](../../../../aigit-plus/aigit-agent/hosts/agy/README.md)）。四家统一对照见 [README.md](README.md)。

## 子 agent 实测事实

1. **身份识别**：子 agent 的工具 hook 带独立 `conversationId`，与 `rootConversationId` 不同；
   主 agent 两者相等（`1.5.23` 修复过自定义 `hooks.json` 漏传 `rootConversationId`）。
2. **多级血缘**：子 agent 的子 agent 根 id 仍是主 agent，工具载荷不含直接上级；从
   `artifactDirectoryPath/.system_generated/messages` 中派发消息的
   `sourceMetadata.tool.conversationId`（工具为 `invoke_subagent`、`swarm` 或 `run_workflow`）
   反查直接上级（普通 `send_message` 不算上级关系）。
3. **结束与续行**：子 agent 的 `Stop` 回 `decision: continue` 与 `reason` 后继续执行。
   按四家统一规则，`background != Some(true)`（`fullyIdle: true`、缺失或失败）即算子 agent
   结束；仅 `fullyIdle: false` 视为等待中的中间停顿。
4. **回话时机**：`PostToolUse` 只有整段覆盖的 `overwriteResult`，无法无损追加，
   因此 `AfterTool` 不回 `Context`，话留到下一次 `PreInvocation`（`BeforeModel`）注入。
5. **工作目录**：主 agent、子 agent 及子 agent 的子 agent 默认共享同一工作目录；
   `swarm` 传 `workspace: "share"` / `"branch"` 时各自拥有独立工作目录。

## 后台命令实测事实

照 `agy 1.5.25`–`1.5.27` 的 hook 记录（`AIGIT_AGENT_LOG`）核实：

1. **转后台那一刻没有 `PostToolUse`**：`run_command` 跑满 `WaitMsBeforeAsync` 转成后台任务时，
   宿主只接着发 `PreInvocation`（之后可能是 `Stop`，`fullyIdle: false`）；工具调用在 hook 里
   一直未闭合，插件据此升格为后台占位，这就是“转到后台”的报告。
2. **结束时补一次 `PostToolUse`**：任务跑完，宿主补发这次调用自己的 `PostToolUse`（同一
   `toolCall.id` 与 `stepIdx`），`result` 头部带 `Duration:` 和 `Command exited with code N`，
   输出太长时前面多一段截断说明。内容和对话里 `Task id "…" finished with result` 消息一样；
   那条消息本身不出现在任何 hook 输入里。插件把这次 `PostToolUse` 当作结束的报告：
   退出码 0 算通过，别的算失败。
3. **其余结束信号**：`manage_task` 的 `status` 报 `DONE`/`CANCELLED` 等、`kill` 成功、
   `list` 报没有后台任务（译成 `Moment::TaskUpdate`），以及回合结束 `Stop` 报 `fullyIdle: true`。

## 1. 原生 hook 与协议要点

`hooks.json` 放在插件包根目录（顶层组名 `"aigit"`），登记 5 种事件，每类事件只保留一个生效入口（模板为 `aigit-agent-agy hook <事件>`，装入时替换为已登记的绝对路径）：

| 事件 | 触发时机 | 特有字段 | 返回 JSON（退出码恒 `0`） |
|---|---|---|---|
| `SessionStart` | 新会话首次调模型前 | 公共字段 | `{"injectSteps":[...]}` 或 `{}` |
| `PreInvocation` | 每次调模型前 | `invocationNum`、`initialNumSteps` | `{"injectSteps":[{"systemMessage":{"systemMessage":text}}]}` 或 `{}` |
| `PreToolUse` | 工具执行前（按 `matcher` 过滤） | `toolCall: {id, name, args}`、`stepIdx` | **必填 `decision`**，放行回 `{"decision":"allow"}`，让它改用排队命令时回 `{"decision":"deny","reason":...}` |
| `PostToolUse` | 工具执行后（`matcher: "*"`） | `toolCall`、`stepIdx`、`error`、`result`（`1.5.23+`） | `{}`（不用 `overwriteResult`） |
| `Stop` | 前台执行循环退出（超时 630 秒） | `executionNum`、`terminationReason`、`error`、`fullyIdle`、`continuationActive` | `{"decision":"continue","reason":...}` 或 `{}` |

- **为何放行回 `"allow"` 而非 `"ask"`**：官方 `docs/hooks.md` 明确 `"allow"` 仅代表当前 hook
  放行并交由后续 hook 或默认策略决定（不会绕过权限弹窗）；`"auto_approve"` 才会自动批准。
- **退出码与错误占位**：旧版（`< 1.5.25`）`PreToolUse` 输出空串会拦截工具；
  `Host::render_hook` 统一确保 `PreToolUse` 恒输出 `{"decision":"allow"}`，其余事件恒输出 `{}`。
- **未登记事件**：`PostInvocation` 与未知事件返回 `Ok(None)`；`agy` 无原生 `SessionEnd`
  和 `TurnStart`。

## 2. 字段解析规则

- **`session` 与 `cwd`**：原生事件保留 `conversationId`。交给 `aigit-agent` 时，子任务用 `rootConversationId` 标识所属会话，自己的 `conversationId` 保留在 `subagent.id`。跨目录警告和锁外查询按所属会话核对，消息仍交给原子任务。`cwd` 优先取非空 `cwd`，
  缺省回退 `workspacePaths[0]`。
- **`writes`**：
  - 写文件工具（`write_file`、`edit_file`、`write_to_file`、`multi_edit_file`、
    `replace_file_content`、`multi_replace_file_content`、`delete_file`）：
    取 `Path`/`TargetFile`/`file_path`/`path`（`multi_edit_file` 另扫 `Edits`/`edits`）；
    抽不到路径时返回 `None` 退回整目录扫描。
  - 只读工具（`read_file`、`view_file`、`view_file_outline`、`view_code_item`、`list_dir`、
    `find_by_name`、`grep_search`、`code_search`、`search_web`、`read_url_content`、
    `ask_question`、`update_steps`、`define_subagent`、`schedule`、列表/状态类 `manage_*` 等）：
    返回 `Some(vec![])`。
  - `run_command`、MCP、`invoke_subagent`/`run_workflow`/`swarm` 与未知工具：返回 `None`。
- **`reads` 与 `looks`**：`read_file`/`view_file` 在 `PostToolUse` 先看 `result` 首行：
  `Partial read...` 永不计入 `reads`，`File is empty` 或覆盖全文的 `Showing lines 1-N of N`
  计入 `reads`，无标准头则按是否带范围参数判；其余读/列/搜索工具记入 `looks`。
- **`command`、`background`、`task_id` 与 `ok`**：
  - `run_command` 从 `CommandLine`（回退 `command`）取 `command`。
  - 命中[直接测试和编译](README.md#直接测试和编译)时，现有 `decision` 接口用 `deny` 和 `reason` 给出同目录重跑命令。原生 Windows 的 shell 语法无法确认，另设 `Cwd` 指向其他目录或 `IsDaemon=true` 也放行。
  - `PreToolUse` 中可异步工具（`run_command`、`schedule`、`invoke_subagent`、`run_workflow`、
    `swarm(action == "add")`）报 `background = None`，跨过 `PreInvocation` 未闭合即升格为
    后台占位；`run_command` 与 `schedule` 填 `task_id = <conversationId>/task-<stepIdx>`，
    供 `manage_task` 译成的 `Moment::TaskUpdate` 精确释放。
  - `PreToolUse` 过滤 `matcher` 由 `aigit_host_agy::pre_tool_matcher()` 与 `ToolHoldSpec` 对齐
    （含整文件覆写工具 `write_file`、`write_to_file`；`write_file` 带 `Append: true` 不算整文件覆写）。
    整文件覆写不拦，盖掉了没读过的内容时在下一次 `PreInvocation` 说。
  - `PostToolUse` 先看 `error`（非空即 `ok = Some(false), background = Some(false)`）；
    `run_command` 仅从 `result` 头部扫描退出码与 `Duration:`，不读命令输出正文；
    无退出码时 `ok = None`。
- **`TurnEnd` 与 `TurnDisposition`**：
  - `terminationReason == "NO_TOOL_CALL"`、`error` 为空且 `fullyIdle == true` → `Complete`；
  - `fullyIdle == false`（如等待后台命令或子 agent 时的中间 `Stop`）→ `WaitingBackground`；
  - 非空 `error` 或非 `NO_TOOL_CALL` 原因 → `Failed`；
  - 字段缺失且无未完成证据 → `Unverified`。
  - `continued` 取 `continuationActive`（默认 `false`）。

## 3. 空闲叫醒与日志端口扫描

启动 `agy` 时传入 `ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token)`。
插件优先从 `artifactDirectoryPath` / `transcriptPath` 推导 `<app_data_dir>`
（找不到回退 `$HOME/.gemini/antigravity-cli`），扫 `<app_data_dir>/log/` 最新 50 个日志
（仅当目录基名为 `antigravity-cli` 时过滤 `cli-*.log`，其余目录扫 `*.log`），
找到 HTTP 端口后缓存到 `session.wake_to`，经 `SendUserCascadeMessage` 叫醒。

- **回退边界**：仅当缓存端口连接阶段失败时重扫日志换端口；请求完整写出后不再回退重扫。
- **回复分类**：
  - 完整合法的 HTTP/1.x `200`（按 `Content-Length`、`Transfer-Encoding: chunked` 或连接关闭读完响应体；
    `application/json` 响应体须为合法 JSON 对象）归 `Delivered`。
  - 缺口令、找端口失败、连接失败、写出失败，或完整合法的 HTTP/1.x `4xx`/`5xx` 明确拒绝归 `Failed`
    （保留空闲态与待办，允许后续 `tell` 重试）。
  - 完整写出请求后读回复超时（3 秒）、对端关闭连接、发生其他读错、返回半截或畸形状态行/响应头/响应体/JSON，
    或返回非 `200`/`4xx`/`5xx` 状态，归 `Unconfirmed`：保留待办并置 `wake_unconfirmed`、
    `due_next_turn`、翻回 `Busy`（记 `woken.ok = false`），后续 `tell` 与并发 `wake_dirty`
    均不再自动重发，留待下一次正常 hook（如 `PreInvocation` 或 `Stop`）送出。

详见 [../wake.md](../wake.md) 与 [README.md](README.md)。

## 4. 已知局限

- 旧版 `agy < 1.5.23` 缺 `PostToolUse.result`，单次工具转后台与退出码退化为 `None`。
- `PostToolUse` 无法追加上下文，`Reply::Context` 延迟到下一次 `PreInvocation`。
- 云端 `--remote-agent` 不携带本机插件与本机 `PATH` 程序。前端总表见 [README.md](README.md)。
