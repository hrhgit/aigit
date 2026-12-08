# aigit-agent · Codex 适配记录

## 子 agent

1. **实测 0.173.0**：子线程调 `Bash` 的 `PreToolUse/PostToolUse` 都有同一 `agent_id`；主线程没有。这个 id 在阻止结束后继续使用。
2. **实测、源码**：嵌套三级的 `session_id` 都是根 id。工具 hook 的 `transcript_path` 指向当前线程；`SubagentStop` 要用 `agent_transcript_path`，不是上级的 `transcript_path`。子 transcript 首行 `session_meta.payload.source.subagent.thread_spawn.parent_thread_id` 是直接上级。`--ephemeral` 可以没有文件。源码：标签 `rust-v0.173.0` 的 `core/src/hook_runtime.rs`、`session/session.rs`。
3. **实测**：`SubagentStop` 回 `{"decision":"block","reason":"写 continued.txt"}`，同一个子线程再执行 `Bash`、再停止。`SubagentStart` 不需登记。
4. **实测**：只在子 `PostToolUse` 返回带文件名的 `additionalContext`，该子线程创建了 `context.txt`。
5. **源码**：标准 `Stop` 不给活动计数，`settled` 未知。`agent/control_tests.rs` 的 `spawn_child_completion_notifies_parent_history` 确认完成通知送往上级。**没查清**：未等待时主 `Stop` 和通知的具体顺序、所有前端是否会另开一轮。
6. **实测**：普通派发和嵌套派发的工具 `cwd` 都是临时仓库。**没查清**：隔离 worktree 模式是否可用。

基线版本：本机实测 `codex-cli 0.173.0`（结合 OpenAI Codex 官方文档、`openai/codex` 公开仓库与旧版 `aigit-client` 适配代码）。

---

## 这家的 hook

### 全部事件清单

通过本机 `codex app-server generate-json-schema --experimental` 导出的 `HooksListResponse.json` 确认，`codex-cli 0.173.0` 共定义了 **14 个** hook 生命周期事件：

| 事件名（`hooks.json` / stdin `hook_event_name`） | 触发时机 | 输入要点 | 能回什么 | 来源 |
|---|---|---|---|---|
| `SessionStart` | 会话启动、恢复或压缩后重新开始（`source`: `startup` / `resume` / `clear` / `compact`） | `session_id`、`transcript_path`、`cwd`、`hook_event_name`、`model`、`source` | `hookSpecificOutput.additionalContext`（exit 0） | 公开文档 + `0.173.0` schema |
| `UserPromptSubmit` | 用户提交提示词、模型处理前 | 公共字段 + `turn_id`、`prompt` | `hookSpecificOutput.additionalContext`（exit 0）；也可阻止提交 | 公开文档 + 旧版 `spec.rs` |
| `PreToolUse` | 执行本地工具前（`Bash`、`apply_patch`、MCP 工具 `mcp__<server>__<tool>` 等） | 公共字段 + `turn_id`、`tool_name`、`tool_use_id`、`tool_input` | `hookSpecificOutput.permissionDecision`（`allow` / `deny` / `ask` / `defer`）、`permissionDecisionReason`、`updatedInput`（需配 `allow`）、`additionalContext`（exit 0）；或 exit 2 + stderr | 公开文档 + `0.173.0` `hooks/list` + 旧版 `spec.rs` |
| `PostToolUse` | 本地工具执行完成后 | 同 `PreToolUse` + `tool_response`（部分 schema/版本还带顶层 `success` / `is_error` / `duration_ms`） | `hookSpecificOutput.additionalContext`（exit 0）；支持 `decision: "block"` / `reason` 附带反馈（不能撤回已执行的副作用，也不能替换原始 `tool_response`） | 公开文档 + 旧版 `spec.rs` |
| `Stop` | 主回合正常结束时 | 公共字段 + `turn_id`、`permission_mode`、`stop_hook_active`、`last_assistant_message` | 平铺 JSON `{"decision":"block","reason":"..."}`（exit 0）要求接着做一轮；**不能**返回 `hookSpecificOutput`（会被严格 schema 拒绝） | 公开文档 + 旧版 `spec.rs` |
| `PreModelRequest` | 每次模型请求尝试（含重试）前 | 公共字段 + `turn_id`、`model` | **仅观测**（不能拦，也不能注入 `additionalContext`） | `0.173.0` schema + 公开文档 |
| `PostModelRequest` | 每次模型请求尝试完成后 | 公共字段 + 状态、错误、token 用量 | 仅观测 | `0.173.0` schema + 公开文档 |
| `PermissionRequest` | 即将向用户弹窗请求审批时 | 权限请求详情 | 程序化 `allow` / `deny` | `0.173.0` schema + 公开文档 |
| `PreCompact` / `PostCompact` | 上下文压缩前后 | 公共字段 | 用于快照/恢复上下文状态（是否支持统一 `additionalContext` 未在 `0.173.0` 真机验证） | `0.173.0` schema + 公开文档 |
| `SubagentStart` / `SubagentStop` | 子 agent 启动/结束 | 子 agent 上下文 | 观测/控制子 agent 生命周期 | `0.173.0` schema + 公开文档 |
| `Interrupt` | 用户手动打断当前回合（如 Esc）；不触发于子 agent | 公共字段 | 清理/日志（超时上限约 1–3 秒，不能续行） | `0.173.0` schema + 公开文档 |
| `SessionEnd` | 主会话关闭/归档/超时退出；不触发于子 agent | 公共字段 | 本轮只观测并记事件 | `0.173.0` schema + 公开文档 |

### 配置位置、默认开关与信任机制

- **默认开关**（本机 `codex features list` 实测确认）：
  - `hooks`：`stable`，默认 **`true`**（可在 `config.toml` 用 `[features] hooks = false` 关闭）。
  - `plugins`：`stable`，默认 **`true`**。
- **配置来源**（本机 `0.173.0` `HooksListResponse.json` `HookSource` 枚举确认）：系统级（`/etc/codex/hooks.json`）、用户级（`$CODEX_HOME/hooks.json`，默认 `~/.codex/hooks.json`）、受信任项目级（`.codex/hooks.json`）、MDM / 托管配置、以及**插件包（`source: "plugin"`，路径在插件内 `hooks/hooks.json`）**。
- **插件 hook 也要信任**（本机 `codex-cli 0.173.0` 离线实测确认）：
  - 用 `codex plugin marketplace add` + `codex plugin add` 安装后，经 `codex app-server` 的 `hooks/list` 查询，插件 hook 的元信息为 `source: "plugin"`、`isManaged: false`、**`trustStatus: "untrusted"`**。
  - Codex 对非托管 hook 采用基于内容哈希的信任机制：未信任的 hook 会被静默跳过。
  - **怎么信任**：
    1. 交互式 TUI 运行 `/hooks`（或桌面端 Settings -> Hooks）逐项审阅信任。
    2. 信任后 Codex 会把状态持久化到 `$CODEX_HOME/config.toml` 的 `[hooks.state."<key>"]`（`enabled = true`、`trusted_hash = "<sha256:...>"`）。本机离线实测证实：`<key>` 形如 `aigit-agent@aigit:hooks/hooks.json:pre_tool_use:0:0`，`hooks/list` 返回的 `currentHash` 由两段 `sha256:.../sha256:...` 组成，其中**第一段**写入 `trusted_hash` 后，`trustStatus` 即变为 `trusted`；插件升级改动 hook 定义后会变成 `modified`，需重新信任。
    3. 非交互 `codex exec` 还支持 `--dangerously-bypass-hook-trust` 临时跳过持久化信任检查（旧版 `adapters/codex_trust.rs` 也是靠写项目 `trust_level = "trusted"` 加该参数启动）。
- **插件格式**（本机 `codex-cli 0.173.0` 离线实测确认）：
  - 清单放在 `.codex-plugin/plugin.json`（含 `name`、`version`、`description`、`hooks`、`interface`），本地市场索引放在 `.agents/plugins/marketplace.json`（`source: {"source": "local", "path": "./"}`）。
  - 实测发现若只放根目录 `plugin.json` 而不放 `.codex-plugin/plugin.json`，`codex-cli 0.173.0` 虽能自动发现 `hooks/hooks.json`，但版本会退回 `"local"` 而非清单里的 `"0.1.0"`；因此插件包采用 `.codex-plugin/plugin.json`。
  - `hooks/hooks.json` 顶层用 `{"hooks": { "<EventName>": [ { "hooks": [ { "type": "command", "command": "..." } ] } ] }}`，省略 `matcher` 表示匹配全部工具/来源，本机 `hooks/list` 验证 0 warning / 0 error。
- **退出码与失败策略**（公开文档）：
  - 退出码 `0`：正常解析 stdout JSON（无输出即安静放行）。
  - 退出码 `2`：把 stderr 当成阻止/反馈原因（本适配器统一用退出码 `0` + 结构化 JSON，便于所有时刻一致处理）。
  - 其他退出码或超时：Codex 默认 fail-open（不阻塞 agent），但会在界面报错；`aigit-agent` 主程序出错时本身就安静退出 0。

---

## 对上约定

### `Moment` 映射与 `Reply` 能力矩阵

| `Moment` | Codex hook | `Nothing` | `Context` | `Continue` | 登记进插件包 |
|---|---|---|---|---|---|
| `SessionStart` | `SessionStart` | 支持（静默） | 支持（`hookSpecificOutput.additionalContext`） | 不支持 | 是 |
| `SessionEnd` | `SessionEnd` | 支持（静默） | 不支持 | 不支持 | 是 |
| `TurnStart` | `UserPromptSubmit` | 支持（静默） | 支持（`hookSpecificOutput.additionalContext`） | 不支持 | 是 |
| `BeforeModel` | `PreModelRequest` | 支持（静默） | 不支持（Codex 仅观测） | 不支持 | **否**（避免每次模型请求白起子进程） |
| `BeforeTool` | `PreToolUse` | 支持（静默） | 支持（`hookSpecificOutput.additionalContext`） | 不支持 | 是 |
| `AfterTool` | `PostToolUse` | 支持（静默） | 支持（`hookSpecificOutput.additionalContext`） | 不支持 | 是 |
| `TurnEnd` | `Stop` / `Interrupt` | 支持（静默） | 不支持（`Stop` 严格拒绝 `hookSpecificOutput`） | 仅 `Stop` 支持（平铺 `{"decision":"block","reason":...}`） | 是 |

- `SubagentStop` 记录为子 agent 结束。未使用的 `SubagentStart`、`PostModelRequest`、`PermissionRequest`、`PreCompact`、`PostCompact` 及未知事件返回 `Ok(None)`。`Interrupt` 作为 `TurnEnd` 记录，但不允许续行。
- 无法带回的 `(Moment, Reply)` 组合、`Reply::Nothing`，以及空文本/空原因，一律返回 `Output::quiet()`（stdout/stderr 为空，退出码 0）。

### 关键字段判断规则

- **`session` / `cwd`**：分别取 `session_id` 和 `cwd`（允许缺失或 null -> `None`；非字符串则报错；空串视作 `None`）。
- **`tool.writes`**：
  - `apply_patch`：依次从 `tool_input.input`、`tool_input.patch`、`tool_input.command`（兼容旧版 `adapters/hosts/codex.rs` 与不同版本 schema）或纯字符串 `tool_input` 里提取补丁文本，扫描 `*** Add File: `、`*** Update File: `、`*** Delete File: `、`*** Move to: ` 四类行（移动的两头都会收进去），去重保序。若解析不出任何路径（例如空 `{}`），返回 `None` 而不是 `Some(vec![])`，防止核心误以为没写文件而跳过整目录 `publish`。
  - `Edit`、`Write`、`MultiEdit`、`NotebookEdit`（照旧版 `hosts/codex.rs` 兼容）：从 `file_path`、`notebook_path`、`path`（以及 `MultiEdit` 的 `edits[].file_path` / `path`）提取路径；提取不到时同样返回 `None`。
  - Shell 工具（`Bash`、`bash`、`shell`、`shell_command`、`exec_command`、`local_shell`）：固定 `None`（任意命令都可能写文件）。
  - 已知只读工具（`read_file`、`list_dir`、`grep_files`、`find_files`、`view_image`、`web_search`、`update_plan`、`request_user_input`，以及 Claude 兼容名 `Read`、`Grep`、`Glob`、`LS`、`WebFetch`、`WebSearch`）：返回 `Some(vec![])`。
  - 其他未识别工具（包括 `mcp__*`、`write_stdin`）：返回 `None`。
- **`tool.command`**：仅在 shell 类工具上提取，支持 `tool_input.command`（字符串或 `["bash", "-lc", "..."]` 数组）和 `tool_input.cmd`（`exec_command`）。`apply_patch` 即使补丁放在 `tool_input.command` 里，也不填 `tool.command`。
- **`tool.ok`**（仅 `PostToolUse` 填写，`PreToolUse` 一律 `None`）：
  - 已标后台（`tool.background == true`）时一律填 `None`；
  - 否则优先看对象型 `tool_response` 中的 `interrupted == true`（`Some(false)`）和 `exit_code` / `metadata.exit_code`（`== 0`）；
  - 其次看顶层布尔 `success` / `is_error`；
  - 再看对象型 `tool_response` 中的 `is_error`/`isError`、`success`/`ok`、`status`（`completed`/`success`/`ok` vs `failed`/`error`/`denied`/`cancelled`/`canceled`）；
  - 当 `tool_response` 只是纯字符串且没有顶层状态，或没有结构化退出状态时，**填 `None`**（避免从命令输出文本猜退出码导致把失败的测试误判成验证通过）。
- **`tool.background`**：若 `tool_input.run_in_background == true` 或 `tool_input.background == true`，或在 `PostToolUse` 的对象型 `tool_response` 中出现 `background == true`、`running == true`、非空 `backgroundTaskId` / `background_task_id`，或有 `process_id` 且无 `exit_code`（`exec_command` 保持存活的后台 PTY），则为 `true`，否则 `false`。
- **`turn_end.continued`**：读取 `Stop` 载荷的 `stop_hook_active`（布尔，缺失默认为 `false`，类型不对报错）。
- **`turn_end.settled`**：`Interrupt`、载荷明确报告错误 / 打断、`fully_idle: false` / `fullyIdle: false`、后台标志为 `true`、非空 `background_tasks` 或正数 `active_jobs` / `active_subagents` 时为 `Some(false)`。若载荷提供空 `background_tasks`、`fully_idle: true` / `fullyIdle: true` 或 `has_background_tasks: false` / `has_background_work: false`，且没有相反证据，则为 `Some(true)`。标准 Codex `Stop` schema 不含这些空闲字段，普通 `Stop` 为 `None`。同一回合 `PostToolUse` 的 `tool.background` 可供核心与后续完成事件配对。

---

## 闲着时怎么叫醒

只查与记录，不实现。结合本机 `codex-cli 0.173.0` 的 `--help`、`features list`、app-server JSON Schema 及公开资料，Codex 有两条原生入口：

### 1. CLI：`codex queue`

本机 `codex queue --help` 确认的命令格式：

```sh
codex queue --thread <SESSION_UUID_OR_NAME> --message "<TEXT>" [--resume] [--remote <ADDR>]
```

- 不带 `--resume`：只把消息排进目标线程队列，等待线程下次加载/空闲时消费。
- 带 `--resume`：排队后尝试在本地 `app-server` 守护进程（或 `--remote` 指定的端点）上唤醒并恢复该线程，开新一轮消费消息；若恢复失败只报警告，命令仍返回成功。
- 底层对应 app-server RPC：`thread/queue/add`、`thread/queue/start`、`thread/resume`。
- **已知限制**：公开 issue 提到 Codex 对线程维护独占写锁（`thread-writer-locks/`）；若某个空闲 TUI 进程独占持有该线程锁，外部 `codex queue --resume` 可能因锁冲突告警而无法直接拉起新回合，直到该 TUI 退出或释放锁。

### 2. 本地 `app-server` 守护进程与 JSON-RPC 协议

本机 `codex-cli 0.173.0` 的 `features list` 和 `app-server` 子命令确认：

- `daemon_auto_start` 为 `stable` / 默认 **`true`**，`tui_app_server` 已移除并默认启用（`removed` / `true`），说明 0.173.0 的本地架构已围绕统一的本地 `app-server` 守护进程运作。
- 管理命令：`codex app-server daemon start|stop|restart|version`、`codex app-server proxy [--sock <PATH>]`；TUI 支持 `codex --remote <ws://...|unix://...>` 连接到指定 app-server。
- 协议原语（本机导出的 `ClientRequest.json` 与 `TurnSteerParams.json` 确认）：
  - **线程闲着时开新一轮**：`thread/resume` + `turn/start`（或 `thread/queue/add` + `thread/queue/start`）。
  - **线程正在跑回合时中途插话**：`turn/steer`（必需 `threadId`、`expectedTurnId`、`input`，可选 `additionalContext`），若 `expectedTurnId` 不匹配当前活跃回合会失败，因此只用于运行中转向，不用于闲着时叫醒。
  - 此外还有 `thread/inject_items`、`thread/backgroundTerminals/list` 等实验性 RPC。

### 各前端是否可用、要不要改启动方式

| 前端 | 能否用 `codex queue --resume` / `app-server` 叫醒 | 是否要改启动方式 | 说明 |
|---|---|---|---|
| 命令行非交互（`codex exec`） | 可以（对持久化会话） | 不必（但不能带 `--ephemeral`） | `codex exec` 跑完就退出，线程处于未加载状态，`codex queue --thread <id> --message ... --resume` 可通过本地守护进程唤醒续跑；带 `--ephemeral` 时线程不落盘则不可唤醒。 |
| 交互式 TUI（`codex`） | 部分受限（待真机实测） | 默认不需改（`daemon_auto_start = true`）；若要共享远端/指定守护进程可用 `--remote` | 虽然 `0.173.0` 已默认启用本地 daemon，但开着空闲的 TUI 若持有 `thread-writer-locks` 独占锁，外部 `codex queue --resume` 可能撞锁；未在本机启真会话实测。 |
| 桌面端（Codex Desktop App） | 理论上走同一本地 `app-server` 守护进程 | 默认不需改 | 桌面端基于 `codex app-server`；但是否与外部 `codex queue` 共享同一个本地 socket/daemon、以及开着窗口时是否存在 writer lock 冲突，**没查到确切结论**，需真机实测。 |
| IDE 扩展（VS Code `openai.chatgpt`） | 未确认 | 视扩展是否复用共享 daemon | 扩展启动或连接 `codex app-server`；如果扩展各自起了独立 `stdio://` 子进程而不是共享 daemon socket，外部 `codex queue` 只能操作落盘线程、可能和扩展内活跃会话冲突。**没查到确切文档**，需实测。 |

---

## 前端

关于命令行、TUI、桌面端、IDE 装插件和 hook 是否生效的调研结论：

- **命令行（`codex exec`）**：确认支持。读取同一 `$CODEX_HOME`（默认 `~/.codex`）下的已装插件和 hook 配置。需先信任 hook（或传入 `--dangerously-bypass-hook-trust`）。
- **TUI（`codex`）**：确认支持。与 `codex-cli` 同源，直接提供 `/hooks` 交互界面审阅信任插件 hook，以及插件列表与管理。
- **桌面端（Codex Desktop App）**：公开文档确认支持插件和生命周期 hook（通过 Settings -> Hooks 管理信任），且插件若包含本地 hook 仅限本地/手动安装（不能进云端通用公开目录）。需注意：桌面端打包的 `codex` 版本需支持插件 hook、hook 必须在本地完成信任（社区曾反馈桌面端开关未落盘 `trusted_hash`，可借助 TUI `/hooks` 补录）、`aigit-agent` 必须在桌面端进程的 `PATH` 上。**未在本机 GUI 实测。**
- **IDE 扩展（VS Code `openai.chatgpt`）**：公开文档与社区议题显示底层经 `codex app-server` 运行，支持读取 `~/.codex` 的插件与 `hooks.json`，但历史上多次出现内嵌 `codex` 版本滞后、未桥接 hook 信任状态、或子进程 `PATH` 缺少外部命令导致 exit 127 的问题。**未在本机 GUI 实测。**
- **其他 IDE（如 JetBrains 等）**：**没查到**官方插件与 hook 支持说明。

---

## 没解决的

1. **插件 hook 安装后默认 `untrusted`（还留着）**：实测 `codex-cli 0.173.0` 给本地插件的 hook 标记 `isManaged: false`、`trustStatus: "untrusted"`。README 明确要求用 `/hooks` 人工审阅信任，或在自动化命令使用 `--dangerously-bypass-hook-trust`；本适配不写真实用户信任配置。
2. **`PostToolUse` 载荷缺少结构化 `exit_code` 时 `tool.ok` 只能返回 `None`**：公开 issue（`openai/codex` #24907、#63283）显示部分版本的 Codex `PostToolUse` 只把 `tool_response` 当原始输出字符串传入，没有独立 `exit_code` 或 `PostToolUseFailure` 钩子。当前实现只在存在明确结构化字段（`success`、`is_error`、`tool_response.exit_code`、`metadata.exit_code`、`status`、`interrupted` 等）时填 `Some(bool)`，纯字符串一律填 `None`，避免把失败的验证命令误判成成功落地；代价是纯字符串场景下“验证通过立刻落地”信号会退回到提交/换目录/10 步/回合结束。
3. **`Stop` 看不出后台终端或子 agent 状态（还留着）**：标准 schema 没有后台任务清单，普通 `Stop` 的 `settled` 为 `None`。`Interrupt`、显式错误 / 打断字段和载荷中明确仍运行的任务为 `Some(false)`。当前 Codex schema 无法直接给出确认空闲的 `Some(true)`，需由核心结合此前 `tool.background` 事件、后续任务完成事件和工作区变化判断；仍需真实会话验证。
4. **`PreToolUse` 返回 `additionalContext` 尚未经真模型会话实测**：`codex-cli 0.173.0` 的文档与 `hooks/list`（带有 `additionalContextLimit`）均表明支持 `PreToolUse` 附带 `additionalContext`，但旧版 Codex 曾有 #19385 拒绝该字段。目前 `can_reply(BeforeTool, Context)` 返回 `true` 并按 `hookSpecificOutput` 渲染；如在真实 `0.173.0` 会话里发现被拒，只要把 `can_reply(BeforeTool, Context)` 改为 `false`，核心就会自动退回在 `PostToolUse` 送达。
5. **桌面端、VS Code 扩展的插件/hook 与 `codex queue` 唤醒均未做真机实测**：本环境无法启动 GUI 前端和真实模型会话，关于桌面端 `trusted_hash` 写入、VS Code 内嵌版本、以及开着 TUI 时 `codex queue --resume` 是否撞 `thread-writer-locks` 均来自文档与源码线索，需在真机验证。
6. **插件安装、列表和状态检查未统一接入（还留着）**：README 和离线测试覆盖了 Codex 的安装、列表、卸载与 `hooks/list` 校验命令，但适配器没有提供统一的 `aigit-agent` 子命令来执行这些检查。需要外部插件安装流程或后续独立管理命令承接。
7. **共用约定建议（已解决）**：`Host::can_reply` 现接收 `&HookEvent`，Codex `Interrupt` 映射为不可续行的 `TurnEnd`；`HookEvent::session_source()` 提供启动原因读取方法；`HookEvent.subagent` 保存宿主能提供的子 agent 身份。Codex 插件的人工信任仍是第 1 项。

---

## 第一轮改动与验证（合并前）

### 改动文件

- `aigit-plus/aigit-agent/src/hosts/codex.rs`：实现 `Host` trait（`parse`、`can_reply`、`render`）。
- `aigit-plus/aigit-agent/hosts/codex/.agents/plugins/marketplace.json`：Codex 本地插件市场索引。
- `aigit-plus/aigit-agent/hosts/codex/.codex-plugin/plugin.json`：Codex 插件清单。
- `aigit-plus/aigit-agent/hosts/codex/hooks/hooks.json`：第一轮登记 5 条 hook，包含 `SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`Stop`；第二轮再加入 `Interrupt` 和 `SessionEnd`，当前共 7 条。
- `aigit-plus/aigit-agent/hosts/codex/README.md`：安装、信任、确认、卸载和各前端生效说明。
- `aigit-plus/aigit-agent/tests/codex_{events,tools,reply,e2e}.rs`：单元测试、端到端二进制测试、以及基于临时 `HOME` 的 `codex-cli 0.173.0` 离线插件安装/校验/卸载测试。
- `docs/plus/agent/hosts/codex.md`：本记录。

### 验证命令与结果

在 `PATH=$HOME/.cargo/bin:$PATH CARGO_TARGET_DIR=/dev/shm/aigit-agent-ws/target-codex TMPDIR=/dev/shm/aigit-agent-ws/tmp-codex CARGO_BUILD_JOBS=4` 环境下执行：

1. `cargo test -p aigit-agent --test codex`：8 个测试全部通过（覆盖全部 hook 解析、全部 `(Moment, Reply)` 的 `can_reply` 与 `render`、`aigit-agent` 二进制端到端 `AIGIT_AGENT_LOG` / `AIGIT_AGENT_REPLY` 测试，以及基于临时 `HOME`/`CODEX_HOME` 的 `codex-cli 0.173.0` 离线插件安装、`app-server` `hooks/list` 无错无警告校验与卸载）。
2. `cargo clippy -p aigit-agent --all-targets -- -D warnings`：通过，0 警告 0 错误。
3. `cargo fmt -p aigit-agent -- --check`：通过，无格式差异。
4. 在临时 `HOME` / `CODEX_HOME` 下逐条验证 `hosts/codex/README.md` 中的安装、查看与卸载命令（`codex plugin marketplace add ./aigit-plus/aigit-agent/hosts/codex`、`codex plugin add aigit-agent@aigit`、`codex plugin marketplace list`、`codex plugin list --json`、`codex plugin remove aigit-agent@aigit`、`codex plugin marketplace remove aigit`）：全部退出码 0（注：本地相对路径必须以 `./` 开头，否则 Codex 会按 `owner/repo` 语法报错）。
5. 额外离线实测：在临时 `CODEX_HOME/config.toml` 写入 `[hooks.state."<key>"]` 与 `currentHash` 第一段后，`hooks/list` 的 `trustStatus` 由 `untrusted` 变为 `trusted`，验证了插件 hook 的哈希信任机制。

## 第二轮改动

- 插件现在登记 `SessionEnd` 和 `Interrupt`。`Interrupt` 映射为不可续行的 `TurnEnd`，`Stop` 可续行。第二轮当时将 `settled` 映射为布尔值，普通 Stop 固定为 `false`，本轮已改为三档。
- 解析可选的 `agent_id` / `agent_type`，并共用 Codex 与 dsh 的 `apply_patch` 路径解析。
- 新增旧版事件日志反序列化覆盖，检查新增字段的默认值。当前插件能力、手工信任要求和未解决的后台状态限制见本目录的 [适配对照](README.md)。
