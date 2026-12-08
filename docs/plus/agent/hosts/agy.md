# Antigravity（`agy`）适配记录

## 子 agent

1. **实测**：固定 1.5.22 的项目 hook 收到 `write_file` 前后两条，`conversationId` 是同一个子 id，与 `rootConversationId` 不同。主调用两者相等。不要假定所有旧安装都有根 id：1.5.23 的官方更新记录说修复过漏传。
2. **实测 1.5.25**：孙会话的根 id 仍是主 agent，工具载荷没有直接上级。其 `artifactDirectoryPath/.system_generated/messages` 下派发消息的 `recipient` 是子 id，`sourceMetadata.tool.toolCall.name` 为 `invoke_subagent`，`sourceMetadata.tool.conversationId` 是派发方。普通 `send_message` 的发送方不是上级关系。
3. **实测 1.5.25**：子会话 `Stop` 回 `decision:continue` 和 `reason` 后，原子 id 写了 `continued.txt`。`fullyIdle:false` 是等待中的停顿，不当作子 agent 结束。
4. **官方文档、适配器源码**：`PostToolUse` 只有 `overwriteResult`，不是附加文字，当前不返回 `Context`；`PreInvocation.injectSteps` 是另一时刻。
5. **实测**：子 agent 尚在工作时主 `Stop.fullyIdle:false`，收到子消息后主会话再 `PreInvocation`，最后一次可为 `fullyIdle:true`。结束还是要结合原因和错误判断。
6. **实测**：主、子和孙工具的 `cwd` 都指向同一临时仓库。**没查清**：能否显式选独立工作目录。

本文档记录 `aigit-agent` 对 Google Antigravity（命令行 `agy`、桌面端 Antigravity App / 2.0、Antigravity IDE 及各编辑器扩展）的调研结果与实现说明。本机实测 `agy --version` 为 **`1.5.25`**（任务背景提示为 `1.5.22`，下面对 `1.5.21`–`1.5.25` 之间的协议变化均做了标注和兼容）。

参考来源：

- 官方在线文档：`https://antigravity.google/docs/hooks.md`、`docs/plugins.md`、`docs/build-plugins.md`、`docs/permissions.md`、`docs/remote-control.md`、`docs/cli/headless.md`、`docs/cli/acp.md`、`docs/cli/reference.md`、`docs/changelog.md`。
- 本机 `agy 1.5.25` 内置技能文档（`agy-customizations`、`antigravity-guide`、`conversations`）以及 `agy --help`、`agy plugin --help`、`agy changelog`。
- 旧版适配与测试：`/dev/shm/aigit-agent/ref/crates/aigit-client/src/adapters/hosts/agy.rs`、`tests/unified_pipeline.rs`、`tests/agy_stop.rs`。

---

## 1. 这家的 hook

### 配置结构与事件列表（查官方文档确认）

原生 Antigravity 的 hook 定义在 `hooks.json` 中（工作区级 `.agents/hooks.json`、全局级 `~/.gemini/config/hooks.json`，或插件包根目录 `<plugin-root>/hooks.json`）。顶层键是具名的 hook 组（本插件用 `"aigit"`），多个来源的同名事件按顺序依次运行。支持 6 种事件：

| 事件 | 什么时候被叫 | `hooks.json` 结构 | 输入特有字段（stdin JSON，camelCase） | 能回什么（stdout JSON，退出码 `0`） |
|---|---|---|---|---|
| `SessionStart` | 新会话启动时、第一次调模型之前叫一次 | 扁平 handler 数组 | 公共字段 | `{"injectSteps": [...]}` 注入开场说明；无操作回 `{}` |
| `PreInvocation` | 每次调模型之前（首轮为 `invocationNum: 0`，工具返回后再调模型递增） | 扁平 handler 数组 | `invocationNum`（0 起整数）、`initialNumSteps` | `{"injectSteps": [{"systemMessage": {"systemMessage": "..."}}]}` 注入系统消息，或 `"terminationBehavior": "terminate"` 终止；无操作回 `{}` |
| `PostInvocation` | 每次模型返回之后 | 扁平 handler 数组 | 同 `PreInvocation` | `injectSteps`、`terminationBehavior`（`"force_continue"` / `"terminate"` / `""`）；我们不用 |
| `PreToolUse` | 工具执行之前 | `[{"matcher": "<正则或*>", "hooks": [...]}]` | `toolCall: {id, name, args}`、`stepIdx` | **必填 `decision`**：`"allow"`（本 hook 放行，继续走后续 hook 或默认权限策略）、`"auto_approve"`（在默认策略本会弹窗时自动批准）、`"deny"`（立即硬拦截，带 `reason`）、`"ask"` / `"force_ask"`（要求用户点确认）、`"deny_unless_prior_grant"`；还支持 `overwrite`（浅合并改参数）和 `permissionOverrides` |
| `PostToolUse` | 工具执行完成之后 | `[{"matcher": "<正则或*>", "hooks": [...]}]` | `toolCall: {id, name, args}`、`stepIdx`、`error`（失败时非空字符串，成功为空串或省略）、`result`（`1.5.23+` 补上） | `{}`，或 `{"overwriteResult": "..."}`（`1.5.21+` 新增，由于输入不给原始输出或不便无损拼接，只能整段替换/脱敏工具结果，不能安全追加上下文） |
| `Stop` | 前台执行循环退出时（注意：等待后台任务时也会触发一次 `fullyIdle: false` 的 `Stop`） | 扁平 handler 数组 | `executionNum`、`terminationReason`、`error`、`fullyIdle`（必填布尔值：后台任务和子 agent 全结束才为 `true`）、`continuationActive`（本轮已由 `Stop` hook 触发续行时为 `true`） | `{"decision": "continue", "reason": "..."}` 阻止停下并把 `reason` 作为系统消息注入让它接着做；允许停下回 `{}` |

### 公共输入字段与错误处理

- **公共字段（查官方文档确认）**：`hookEventName`、`conversationId`、`cwd`（agent 默认命令工作目录；无工作区时为空串）、`workspacePaths`（挂载的工作区绝对路径数组）、`transcriptPath`、`artifactDirectoryPath`、`modelName`、`lastUserInput`。
- **版本演进与旧版代码印证**：
  - `lastUserInput` 在真实会话中有时会包在 `<USER_REQUEST>...</USER_REQUEST>` 标签里（照旧版 `hosts/agy.rs` 与 `tests/unified_pipeline.rs` 捕获样例确认；当前 `HookEvent` 不抽 prompt，原始值保留在 `raw` 中）。
  - `agy 1.5.23`（查 `agy changelog` 确认）修复了自定义 `hooks.json` 漏传 `rootConversationId`（子 agent 内也有）和 `PostToolUse` 的 `result` 字段的问题。
  - **错误与退出码策略（查官方文档与 `agy changelog 1.5.25` 确认）**：所有 hook 必须退出码为 **`0`** 且向 `stdout` 输出合法 JSON 对象（哪怕是拦截工具也是退出码 `0` + `{"decision":"deny","reason":...}`）。非 0 退出码、超时、缺程序、非法 JSON 或不认识的 `decision` 在 `1.5.25` 中均按 hook 执行错误记日志并 **fail-open**；而在 `1.5.25` 之前（包括 `1.5.22`），`PreToolUse` 若输出空内容或非法 JSON 会导致匹配到的所有工具调用被拦住。
  - **为什么旧版 `PreToolUse` 不拦时回 `{"decision":"ask"}` 是不对的**：早期内置简版文档把 `"allow"` 简写成 `"Automatically allow the tool execution"`，旧版适配担心绕过权限就写了 `"ask"`，结果导致在 `auto` 模式下也会弹窗要人确认。最新官方 `docs/hooks.md` 已明确区分 `"allow"`（“Allows the tool call to proceed, delegating to the next hook or default policy”，只代表当前 hook 放行，不跳过后续 hook 或默认权限策略）与 `"auto_approve"`（才是在默认策略本会弹窗时自动批准）。因此不拦时应回 `{"decision":"allow"}`。

---

## 2. 对上约定

### `Moment` 与 `agy` hook 的对应关系

| `Moment` | `agy` 事件 | 说明 |
|---|---|---|
| `Moment::SessionStart` | `SessionStart` | 会话启动时触发一次 |
| `Moment::SessionEnd` | _（无）_ | agy 当前插件包没有会话结束 hook |
| `Moment::TurnStart` | _（无）_ | 原生 `agy` `hooks.json` 没有独立的 `UserPromptSubmit` 事件 |
| `Moment::BeforeModel` | `PreInvocation` | 每次调用模型前触发（含 `invocationNum == 0` 和工具调用后的后续模型调用） |
| `Moment::BeforeTool` | `PreToolUse` | 工具执行前触发（插件包 `matcher` 设为 `"*"`） |
| `Moment::AfterTool` | `PostToolUse` | 工具执行后触发（插件包 `matcher` 设为 `"*"`） |
| `Moment::TurnEnd` | `Stop` | 执行循环退出时触发 |

其余事件（如 `PostInvocation` 或未识别的事件名）`parse` 返回 `Ok(None)`。当命令行传入了 `<hook 名>` 而载荷中缺省 `hookEventName` 时用命令行参数补齐；两边都给了但名字不一致，或载荷结构/字段类型不对，返回 `Err(原因)`。

### `can_reply` 与 `render` 矩阵

| 时刻 | `Reply::Nothing` | `Reply::Context` | `Reply::Continue` |
|---|---|---|---|
| `SessionStart` | `true` → `{}` | `true` → `{"injectSteps":[{"systemMessage":{"systemMessage":text}}]}` | `false` → `{}` |
| `SessionEnd`（原生不产生） | `true` → `{}` | `false` → `{}` | `false` → `{}` |
| `TurnStart`（原生不产生） | `true` → `{}` | `false` → `{}` | `false` → `{}` |
| `BeforeModel`（`PreInvocation`） | `true` → `{}` | `true` → `{"injectSteps":[{"systemMessage":{"systemMessage":text}}]}` | `false` → `{}` |
| `BeforeTool`（`PreToolUse`） | `true` → `{"decision":"allow"}` | `false` → `{"decision":"allow"}` | `false` → `{"decision":"allow"}` |
| `AfterTool`（`PostToolUse`） | `true` → `{}` | **`false`** → `{}`（由核心留到下次 `PreInvocation` 送） | `false` → `{}` |
| `TurnEnd`（`Stop`） | `true` → `{}` | `false` → `{}` | `true` → `{"decision":"continue","reason":reason}` |

所有输出的退出码均为 `0`，`stderr` 为空。

**带不回的 `Reply`**：
- `AfterTool` 带不回 `Reply::Context`（`PostToolUse` 不能无损附加说明，核心看到 `can_reply == false` 后留到紧接着的下一次 `PreInvocation` 即 `BeforeModel` 送出）。
- `BeforeTool` 带不回 `Reply::Context`（`PreToolUse` 的 `reason` 只在 `deny` / `ask` 时展示，`allow` 不注入模型上下文）。
- `TurnEnd` 带不回 `Reply::Context`（`Stop` 只有在 `decision: "continue"` 续行时才会把 `reason` 注入会话，对应 `Reply::Continue`）。

### 关键字段判断规则

- **`session` 与 `cwd`**：
  - `session` 取 `conversationId`（非空字符串）。
  - `cwd` 优先取非空的 `cwd`；若 `cwd` 为空或缺省，回退取 `workspacePaths[0]`（兼容无 `cwd` 的旧版载荷）。
- **`writes`（写哪些文件）**：
  - 已知写文件工具（包含当前官方文档工具 `write_file`、`edit_file`，以及旧版/历史工具 `write_to_file`、`multi_edit_file`、`replace_file_content`、`multi_replace_file_content`、`delete_file`）：按顺序从 `toolCall.args` 的 `Path`、`TargetFile`、`file_path`、`path` 取路径；对 `multi_edit_file` 还会扫描 `Edits` / `edits` 数组各条目的路径并去重保序。抽到路径返回 `Some(paths)`；若是已知写文件工具却没抽到路径，返回 `None` 让核心退回整目录扫描，避免误判成“没写文件”。
  - 已知不写工作区文件的工具（`read_file`、`view_file`、`view_file_outline`、`view_code_item`、`list_dir`、`find_by_name`、`grep_search`、`code_search`、`search_web`、`read_url_content`、`list_resources`、`read_resource`、`ask_question`、`update_steps`、`define_subagent`、`schedule`，以及 `Action` 为 `list`/`status` 的 `manage_task` 和 `Action` 为 `list` 的 `manage_subagents`）：返回 `Some(vec![])`。
  - Shell 工具 `run_command`、外部 MCP 工具（`call_mcp_tool`、`mcp_*`）、子 agent / 工作流（`invoke_subagent`、`run_workflow`、`swarm`）、`generate_image` 及其他未识别工具：返回 `None`。
- **`looks`（读过的路径）**：`read_file`、`view_file`、`view_file_outline` 取 `AbsolutePath`；`view_code_item` 取 `File`；`list_dir` 取 `DirectoryPath`；`find_by_name` 取 `SearchDirectory`；`grep_search`、`code_search` 取 `SearchPath`（兜底 `SearchDirectory`）；都没有时用写文件工具同样的兜底键（`Path`、`TargetFile`、`file_path`、`path`）。参数名按 Windsurf 一系的工具定义，没在 1.5.25 上逐个实测。其他工具为空。
- **`command`、`background` 与 `ok`**：
  - `run_command` 从 `toolCall.args.CommandLine`（回退 `command`）提取 `tool.command`。
  - `background`：`run_command` 带 `IsDaemon: true`、`schedule`、`invoke_subagent`、`swarm`（`action == "add"`）在工具前后均标 `true`；`PostToolUse` 若带 `1.5.23+` 的 `result` 且在 `Command output:` 之前的头部没有退出码、且表明命令转入后台运行（尚未退出）也标 `true`，不扫描命令输出正文。
  - `ok`：`PreToolUse` 恒为 `None`。`PostToolUse` 先看 `error`：非空字符串（例如官方文档样例 `"error": "exit status 1"`、旧版测试 `"exit status 101"`）或非空对象/布尔真为 `Some(false)`；`error` 为空时，对 `run_command`：若已标后台则填 `None`，否则按 `1.5.23+` `result`（对象型看 `exitCode`/`exit_code`，字符串型在 `Command output:` 之前的头部各行扫描 `"Command exited with code <N>"`，容忍 `Created At:`、`Completed At:`、`Duration:` 与截断提示行）中的退出码是否为 `0` 判定，解析不出退出码（含缺省 `result`）时返回 `None`（不默认成 `Some(true)`）；其余为空 `error` 的完成调用若无非 0 对象退出码则填 `Some(true)`。
- **`settled`（回合真的结束）**：
  - `terminationReason == "NO_TOOL_CALL"`、`error` 为空且 `fullyIdle == true` 时为 `Some(true)`。
  - 非空且不是 `"NO_TOOL_CALL"` 的 `terminationReason`、`fullyIdle == false` 或非空 `error` 都是明确未完成证据，映射为 `Some(false)`。
  - 缺失、`null` 或空的结束原因 / `fullyIdle` 在没有其它明确未完成证据时映射为 `None`。当后台命令、定时器或子 agent 还在跑而主循环暂停等待时，`agy` 会发一次 `terminationReason: "NO_TOOL_CALL", fullyIdle: false` 的中间 `Stop`，映射为 `Some(false)`。
- **`continued`（这一轮本身是被要求接着做的）**：
  - 直接取布尔字段 `continuationActive`（缺省为 `false`）。按官方文档，当本轮是由上一次 `Stop` hook 返回 `{"decision":"continue"}` 触发续行时，`continuationActive` 为 `true`，直到用户发下一条新消息时重置回 `false`。

---

## 3. 闲着时怎么叫醒

已接入：启动 `agy` 时用 `ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token)` 传入插件保管的口令，会话闲着时插件从 `$HOME/.gemini/antigravity-cli/log/cli-*.log` 取该会话最新的 HTTP 端口，调用本机 `SendUserCascadeMessage`（`DELIVERY_STRATEGY_WHEN_IDLE`）开一轮把话交过去。完整规则、失败退路和局限见 `../wake.md`。

（此前核对过的官方公开入口——`remote-control`、`agy acp`、`--input-format stream-json`、`agy -p --conversation`、`ConversationService`——仍不支持在不独占进程的前提下往已有交互会话推消息，因此采用上述本机接口。）

---

## 4. 前端

按官方文档 `docs/plugins.md`、`docs/hooks.md`、`docs/cli/acp.md` 与 `agy changelog` 核对：

1. **命令行（非交互 `agy -p` / `--input-format stream-json`）**：**生效**。`agy plugin install` 把插件安装到 `~/.gemini/config/plugins/aigit-agent/`，非交互命令与 TUI 共用同一套插件加载器与 `hooks.json` 执行引擎。例外：使用 `agy --remote-agent` 在云端远端环境跑会话时，本机插件和本机 `PATH` 上的 `aigit-agent` 不会自动带过去（官方文档明确写明 local-only 插件不带入 remote sessions）。
2. **TUI（终端交互 `agy`）**：**生效**。共用 `~/.gemini/config/plugins/`（及工作区 `.agents/plugins/`），TUI 内可用 `/plugin` 管理插件、用 `/hooks` 查看插件里已生效的 `aigit` hook（`agy changelog` 还专门记录过修复 `/hooks` 漏列已启用插件内 `hooks.json` 的历史条目）。
3. **桌面端（Antigravity App / Antigravity 2.0）**：**生效**。`docs/plugins.md` 明确写明 Antigravity App 与 CLI 共用 `~/.gemini/config/plugins/` 并跨端自动同步（Cross-surface synchronization），插件启用后其中捆绑的 `PreToolUse`、`PostToolUse`、`SessionStart`、`PreInvocation`、`Stop` hook 自动运行。
4. **IDE（独立 Antigravity IDE 与各 IDE 扩展）**：
   - **独立 Antigravity IDE**：**生效**。`docs/plugins.md` 与 `docs/hooks.md` 均明确支持 Antigravity IDE，全局插件路径同样是 `~/.gemini/config/plugins/`，工作区级是 `.agents/plugins/`。
   - **VS Code、Visual Studio、Eclipse 扩展**：**生效**。`docs/plugins.md` 与 `docs/hooks.md` 顶部的 `Available on` 均明确列出这三个扩展。
   - **JetBrains、Android Studio、Zed、Xcode 等 ACP 编辑器扩展**：**hook 生效，IDE 内图形化插件管理界面没查到**。`docs/hooks.md` 支持列表明确包含这四个编辑器，`docs/cli/acp.md` 说明它们通过启动本机 `agy acp` 子进程运行 agent 并继承 `agy` 的配置与扩展，因此用 `agy plugin install` 装好的插件 hook 会随 `agy acp` 生效；但 `docs/plugins.md` 未单独说明这些 ACP 编辑器里是否有图形化的插件开关界面（**没查到**）。

（注：各前端只是会话日志目录 `<app_data_dir>` 的子目录名不同——App 为 `~/.gemini/antigravity`、CLI 为 `~/.gemini/antigravity-cli`、IDE 为 `~/.gemini/antigravity-ide`，插件与全局 hook 配置统一在 `~/.gemini/config/` 下。）

---

## 5. 没解决的

1. **旧版 `agy` 自动转后台信号缺失（还留着）**：`agy < 1.5.23` 的 `PostToolUse` 没有 `result`，无法区分自动转后台与快速完成。当前仍以已知工具参数标出后台，较新版本读取 `result`；`Stop.fullyIdle` 对回合空闲状态兜底，但不补全单次工具的 `background` / `ok`。
2. **`PostToolUse` 的上下文回复和细分退出状态（已查清，宿主能力有限）**：`PostToolUse` 没有可追加上下文的可靠输出，`Reply::Context` 留待下一次 `PreInvocation`。退出状态优先读 `result` 中退出码，旧版本只有 `error` 时无法区分全部结果。
3. **没有独立 `TurnStart`，且注入内容会留在对话历史（还留着）**：`PreInvocation` 统一映射为 `BeforeModel`；核心实现时必须控制通知消费，避免跨多个模型调用重复生成同一通知。
4. **空闲唤醒依赖未公开本机接口（已接入，有局限）**：需启动时传入 `ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token)`，且 `agy` 升级可能改变本机端口日志或接口格式；失败时自动退回等下一次 hook 送达，详见 `../wake.md`。
5. **ACP 插件管理界面与远程会话（已查清）**：公开资料未确认所有 ACP 编辑器都有独立插件管理界面；通过本机 `agy acp` 的配置可复用。`--remote-agent` 不携带本机插件或 `PATH` 程序，README 已标明此限制。
6. **共用约定建议（已解决）**：新增宿主专属 `Host::noop`，agy 的错误或未使用 hook 也输出 JSON 对象；新增 `SessionEnd`、事件级 `can_reply` 和 `HookEvent.subagent`。agy 没有原生 `SessionEnd` hook，子会话身份从 `conversationId` 与 `rootConversationId` 推导。

---

## 第一轮改动与验证（合并前）

### 改动与新增文件（未添加任何新的 crate 依赖）

- 修改 `aigit-plus/aigit-agent/src/hosts/agy.rs`：实现 `Agy` 的 `Host` trait（`parse`、`can_reply`、`render`）。
- 新增 `aigit-plus/aigit-agent/hosts/agy/plugin.json`：原生 Antigravity 插件清单（`name: "aigit-agent"`）。
- 新增 `aigit-plus/aigit-agent/hosts/agy/hooks.json`：登记 `SessionStart`、`PreInvocation`、`PreToolUse`（`matcher: "*"`）、`PostToolUse`（`matcher: "*"`）、`Stop`（`timeout: 60`）五个事件到 `aigit-agent hook agy <hook 名>`。
- 新增 `aigit-plus/aigit-agent/hosts/agy/assets/logo.svg`：1:1 插件图标，使 `agy plugin validate --strict` 零告警、零提示通过。
- 新增 `aigit-plus/aigit-agent/hosts/agy/README.md`：校验、安装、确认、停用/启用、卸载命令与各前端生效情况说明。
- 新增 `aigit-plus/aigit-agent/tests/agy_{events,tools,reply,e2e}.rs`：各事件 `parse` 样例测试、全矩阵 `can_reply`/`render` 测试、`aigit-agent` 二进制端到端测试（`AIGIT_AGENT_LOG` + `AIGIT_AGENT_REPLY`），以及临时 `HOME` 下调 `agy plugin validate --strict --json` 与 `install`/`list`/`uninstall` 的校验测试。
- 新增 `docs/plus/agent/hosts/agy.md`：本记录文档。

### 验证命令与结果

在 `CARGO_TARGET_DIR=/dev/shm/aigit-agent-ws/target-agy`、`TMPDIR=/dev/shm/aigit-agent-ws/tmp-agy`、`HOME=/dev/shm/aigit-agent-ws/tmp-agy/home`（仅校验插件包命令设置临时 `HOME`，全程未触碰真实用户家目录配置，未触发任何模型调用）下执行：

1. `HOME=/dev/shm/aigit-agent-ws/tmp-agy/home agy plugin validate --strict --json aigit-plus/aigit-agent/hosts/agy`：退出码 `0`，`"findings": []`。
2. `cargo test -p aigit-agent --test agy`：9 项测试全部通过。
3. `cargo clippy -p aigit-agent --all-targets -- -D warnings`：零警告通过。
4. `cargo fmt -p aigit-agent -- --check`：格式检查通过。

## 第二轮改动

- 新增宿主专属 `noop`。无效 JSON、事件解析失败、当前插件未登记的 hook 都返回宿主可接受的 JSON 对象，`PreToolUse` 返回 `{"decision":"allow"}`。
- 从 `conversationId` 与 `rootConversationId` 判断子 agent 调用。二者不同且均存在时把子会话 id 写入 `HookEvent.subagent`。
- `Stop` 的 `terminationReason` 或 `fullyIdle` 缺失时，在没有非空 error、后台工作或其它明确未完成证据时令 `settled` 为 `None`；已知错误或非空结束原因仍为 `Some(false)`。agy 没有原生 `SessionEnd` 和独立 `TurnStart`。
- 共用契约的变更理由、各时刻回复能力和宿主边界见本目录的 [适配对照](README.md)。
