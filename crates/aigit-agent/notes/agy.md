# Antigravity（`agy`）适配记录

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
| `Moment::TurnStart` | _（无）_ | 原生 `agy` `hooks.json` 没有独立的 `UserPromptSubmit` 事件 |
| `Moment::BeforeModel` | `PreInvocation` | 每次调用模型前触发（含 `invocationNum == 0` 和工具调用后的后续模型调用） |
| `Moment::BeforeTool` | `PreToolUse` | 工具执行前触发（插件包 `matcher` 设为 `"*"`） |
| `Moment::AfterTool` | `PostToolUse` | 工具执行后触发（插件包 `matcher` 设为 `"*"`） |
| `Moment::TurnEnd` | `Stop` | 执行循环退出时触发 |

其余事件（如 `PostInvocation` 或未识别的事件名）`parse` 返回 `Ok(None)`。当命令行传入了 `<hook 名>` 而载荷中缺省 `hookEventName` 时用命令行参数补齐；两边都给了但名字不一致，或载荷结构/字段类型不对，返回 `Err(原因)`。

### `can_reply` 与 `render` 矩阵

| 时刻 | `Reply::Nothing` | `Reply::Deny` | `Reply::Context` | `Reply::Continue` |
|---|---|---|---|---|
| `SessionStart` | `true` → `{}` | `false` → `{}` | `true` → `{"injectSteps":[{"systemMessage":{"systemMessage":text}}]}` | `false` → `{}` |
| `TurnStart`（原生不产生） | `true` → `Output::quiet()` | `false` → `Output::quiet()` | `false` → `Output::quiet()` | `false` → `Output::quiet()` |
| `BeforeModel`（`PreInvocation`） | `true` → `{}` | `false` → `{}` | `true` → `{"injectSteps":[{"systemMessage":{"systemMessage":text}}]}` | `false` → `{}` |
| `BeforeTool`（`PreToolUse`） | `true` → `{"decision":"allow"}` | `true` → `{"decision":"deny","reason":reason}` | `false` → `{"decision":"allow"}` | `false` → `{"decision":"allow"}` |
| `AfterTool`（`PostToolUse`） | `true` → `{}` | `false` → `{}` | **`false`** → `{}`（由核心留到下次 `PreInvocation` 送） | `false` → `{}` |
| `TurnEnd`（`Stop`） | `true` → `{}` | `false` → `{}` | `false` → `{}` | `true` → `{"decision":"continue","reason":reason}` |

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
- **`command`、`background` 与 `ok`**：
  - `run_command` 从 `toolCall.args.CommandLine`（回退 `command`）提取 `tool.command`。
  - `background`：`run_command` 带 `IsDaemon: true`、`schedule`、`invoke_subagent`、`swarm`（`action == "add"`）在工具前后均标 `true`；`PostToolUse` 若带 `1.5.23+` 的 `result` 且表明命令转入后台运行（尚未退出）也标 `true`。
  - `ok`：`PreToolUse` 恒为 `None`。`PostToolUse` 先看 `error`：非空字符串（例如官方文档样例 `"error": "exit status 1"`、旧版测试 `"exit status 101"`）或非空对象/布尔真为 `Some(false)`；`error` 为空时若 `1.5.23+` `result` 中带 `"Command exited with code <N>"` 或 `exitCode` 则按退出码是否为 `0` 判定；若 `run_command` 已转入后台（还没跑完）则填 `None`；其余为空 `error` 的完成调用填 `Some(true)`。
- **`settled`（回合真的结束）**：
  - 同时满足三条才为 `true`：
    1. `terminationReason` 为 `"NO_TOOL_CALL"`（或空串/缺省）；凡是 `"ERROR"`、`"USER_CANCELED"`、`"MAX_INVOCATIONS"`、`"MAX_FORCED_INVOCATIONS"`、`"MAX_TOKEN_BUDGET_EXCEEDED"`、`"TERMINAL_STEP_TYPE"`、`"TERMINAL_CUSTOM_HOOK"`、`"INJECTED_RESPONSE"` 等异常或中断原因一律为 `false`；
    2. `error` 为空（空串、`null` 或缺省）；
    3. `fullyIdle` 为 `true`（缺省/`null` 时兼容旧载荷视为 `true`；当后台命令、定时器或子 agent 还在跑而主循环暂停等待时，`agy` 会发一次 `terminationReason: "NO_TOOL_CALL", fullyIdle: false` 的中间 `Stop`，此时 `settled` 必须为 `false`，等后台跑完后的最终 `Stop` 才会变成 `fullyIdle: true`）。
- **`continued`（这一轮本身是被要求接着做的）**：
  - 直接取布尔字段 `continuationActive`（缺省为 `false`）。按官方文档，当本轮是由上一次 `Stop` hook 返回 `{"decision":"continue"}` 触发续行时，`continuationActive` 为 `true`，直到用户发下一条新消息时重置回 `false`。

---

## 3. 闲着时怎么叫醒（只调研记录，未实现）

当会话开着、agent 正处于空闲等待状态时，逐一核对了 `agy` 现有的外部入口：

| 入口 | 工作方式 | 能不能从外部唤醒**已开着的空闲会话** | 适用前端与限制 |
|---|---|---|---|
| `agy --remote-control` / TUI 内 `/remote-control` / App 设置 `Enable Remote Control` | 把当前交互式终端或桌面 App 通过反向隧道连到 `https://antigravity.google.com` | **本机外部程序不能直接调** | 面向人在网页/手机浏览器上用同一 Google 账号远程操控；默认不开启，且**没有公开的本机 CLI 子命令或本地接口**让 `aigit-agent` 往本机某个会话发消息。 |
| `agy remote-control start\|status\|stop` | 注册/管理本机常驻无头守护进程（Linux `systemd --user` `antigravity-cli-daemon`）接入 `antigravity.google.com` | **本机外部程序不能直接调** | 只有 `start`、`status`、`stop` 三个管理子命令，没有 `send` / `prompt` 子命令，同样只服务云端网页控制台。 |
| `agy acp`（Agent Client Protocol） | 启动走 `stdio` 的 JSON-RPC 服务（支持 `session/prompt`、`session/fork` 等） | **只有拉起它的父进程（编辑器）能发** | 供 Zed、JetBrains、Android Studio、Xcode 等编辑器作为子进程独占 `stdio` 管道托管会话，没有对外监听 socket 供旁路进程注入消息。 |
| `agy --input-format stream-json --output-format stream-json` | 单进程长连接，从 `stdin` 逐行读 `{"event":"user","message":{"content":"..."}}` 触发新一轮 | **只有持有 `stdin` 管道的父进程能发** | 仅适合由外部包装程序托管启动的非交互 CLI 会话；不适用于用户自己在终端直接敲 `agy` 打开的 TUI（不符合 `docs/plus.md`“不要求用户换启动方式”的约束）。 |
| `agy -p "<话>" --conversation <conversationId>` | 另起一个非交互 `agy` 进程恢复指定 `conversationId` 跑一轮后退出 | **能跑一轮，但不是唤醒原前端窗口** | 另起新进程读写同一会话，不适合原 TUI / App / IDE 窗口正开着交互的场景，且无头模式下遇到未预授权工具会被 soft-deny。 |
| 本机 Language Server `ConversationService`（内置 `conversations` skill 披露） | `http://$ANTIGRAVITY_LS_ADDRESS/product.v1.ConversationService/<Method>`（带 `x-antigravity-csrf-token`） | **公开方法不支持向已有会话发消息** | 公开的 5 个方法只有 `CreateConversation`（仅新建会话时可带初始 `prompt`）、`ListConversations`、`GetConversation`（可读 `state.runState`）、`UpdateConversation`（只改标题/标签/归档）、`DeleteConversation`；没有向已有空闲 `conversationId` 追加用户消息的公开方法，且地址与 CSRF token 仅注入在子进程环境变量中。 |

**结论**：在不改变用户启动方式的前提下，各前端（TUI、桌面端 App、IDE）目前都**没有**类似 `codex queue` 那样供本机外部进程直接往任意已打开的空闲会话推一轮消息的公开本地入口。对 `agy`，闲置期间进来的事件应走 `docs/plus.md` 规定的通用退路：把话攒着（在 `aigit agent status` 可见，久等不醒报警），等会话下一次开工时在第一个 `PreInvocation`（或重开会话时的 `SessionStart`）经 `injectSteps` 一次交过去。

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

1. **`Output::quiet()` 的“空标准输出”假设不适合 `agy`（建议改 `contract.rs` / `main.rs`）**：
   `agy` 要求所有 command hook 的标准输出必须是 JSON 对象（`PreToolUse` 还必填 `"decision"`；空输出在 `agy < 1.5.25` 如 `1.5.22` 会导致 `PreToolUse` 报错拦住所有工具，在 `1.5.25` 也会记一条非法 JSON 错误日志后 fail-open）。**现在处理**：`Agy::render` 对 `Reply::Nothing` 和当前时刻带不回的 `Reply` 不返回空的 `Output::quiet()`，而是返回 `agy` 规范的无操作 JSON（`BeforeTool` 回 `{"decision":"allow"}`，其余 `agy` 时刻回 `{}`）；但 `main.rs` 在输入非 JSON、`parse` 返回 `Ok(None)` 或 `Err` 时不调 `render` 直接空输出退出 `0`——因为 `packages/agy/hooks.json` 只登记了 `parse` 认识的 5 个事件，正常路径不会走到 `Ok(None)`，后续建议在 `Host` trait 上增加宿主专属的无操作兜底输出（如 `Host::noop(hook)`）供 `main.rs` 错误分支调用。
2. **`PostToolUse` 带不回 `Reply::Context`，且旧版拿不到细分退出码（宿主限制）**：
   原生 `hooks.json` 的 `PostToolUse` 只能回 `{}` 或整段覆盖工具结果的 `overwriteResult`（输入里没有原始工具结果的保证，没法用来追加旁注）。**现在处理**：`can_reply(Moment::AfterTool, Reply::Context)` 返回 `false`，由核心把话留到紧接着的下一次 `PreInvocation`（`Moment::BeforeModel`）通过 `injectSteps` 送达；`tool.ok` 以 `error` 是否为空判定，并在 `agy 1.5.23+` 附带 `result` 时补充解析 `"Command exited with code <N>"` 或 `exitCode`。
3. **`run_command` 因超时自动转入后台时，在 `agy < 1.5.23` 的 `PostToolUse` 中缺少显式标记（版本差异）**：
   `run_command` 除了显式传 `IsDaemon: true`，也可能在超过 `WaitMsBeforeAsync` 后自动转后台，而 `1.5.23` 之前的 `PostToolUse` 载荷没有 `result` 字段，单凭 `toolCall.args` 和空 `error` 无法区分“前台快速跑完”和“超时转入后台”。**现在处理**：对 `IsDaemon: true`、`schedule`、`invoke_subagent`、`swarm(add)` 直接标 `background = true`，并在 `1.5.23+` 有 `result` 时识别后台提示词把 `background` 设为 `true`、`ok` 设为 `None`；对旧版，即使单步未标出后台，回合结束的 `Stop` 仍有 `fullyIdle: false` 兜底，不会误判为 `settled`。
4. **原生 `agy` 没有独立的 `TurnStart`（`UserPromptSubmit`）hook，且 `injectSteps` 会持久留在对话历史里（宿主特性）**：
   原生 `hooks.json` 每次调模型前都触发 `PreInvocation`（`invocationNum: 0` 在新用户轮次、后台任务唤醒、`Stop` 续行时都会出现），没有只对应“用户发 prompt”的原生事件；此外官方文档提醒 `injectSteps` 注入的 `systemMessage` 会持久留在后续轮次上下文中。**现在处理**：`PreInvocation` 统一映射为 `Moment::BeforeModel`，不生成 `Moment::TurnStart`；写 `decide.rs` 时应确保每条通知消费后不再在后续 `PreInvocation` 重复注入。
5. **会话空闲时没有无侵入的本机外部唤醒命令（宿主限制）**：
   如第 3 节所列，`--input-format stream-json` 和 `agy acp` 仅限父进程独占 `stdio`，Remote Control 走云端隧道无本机发信命令，本机 `ConversationService` 公开方法没有向已有会话追加消息的接口。**现在处理**：按任务要求只记录不实现，闲置会话的通知留待下次开工的第一个 hook 送达。
6. **ACP 编辑器扩展的插件管理 UI 与 `--remote-agent` 云端会话限制**：
   JetBrains / Android Studio / Zed / Xcode 等通过 `agy acp` 接入的编辑器中是否有独立的图形化插件开关界面在公开文档中**没查到**；`agy --remote-agent` 云端会话不携带本机插件与本机 `PATH` 程序。**现在处理**：在 `packages/agy/README.md` 和本文档中写明用 `agy plugin install` 安装及 `--remote-agent` 不适用的边界。

---

## 6. 改了什么、怎么验证的

### 改动与新增文件（未添加任何新的 crate 依赖）

- 修改 `crates/aigit-agent/src/hosts/agy.rs`：实现 `Agy` 的 `Host` trait（`parse`、`can_reply`、`render`）。
- 新增 `crates/aigit-agent/packages/agy/plugin.json`：原生 Antigravity 插件清单（`name: "aigit-agent"`）。
- 新增 `crates/aigit-agent/packages/agy/hooks.json`：登记 `SessionStart`、`PreInvocation`、`PreToolUse`（`matcher: "*"`）、`PostToolUse`（`matcher: "*"`）、`Stop`（`timeout: 60`）五个事件到 `aigit-agent hook agy <hook 名>`。
- 新增 `crates/aigit-agent/packages/agy/assets/logo.svg`：1:1 插件图标，使 `agy plugin validate --strict` 零告警、零提示通过。
- 新增 `crates/aigit-agent/packages/agy/README.md`：校验、安装、确认、停用/启用、卸载命令与各前端生效情况说明。
- 新增 `crates/aigit-agent/tests/agy.rs`：各事件 `parse` 样例测试、全矩阵 `can_reply`/`render` 测试、`aigit-agent` 二进制端到端测试（`AIGIT_AGENT_LOG` + `AIGIT_AGENT_REPLY`），以及临时 `HOME` 下调 `agy plugin validate --strict --json` 与 `install`/`list`/`uninstall` 的校验测试。
- 新增 `crates/aigit-agent/notes/agy.md`：本记录文档。

### 验证命令与结果

在 `CARGO_TARGET_DIR=/dev/shm/aigit-agent-ws/target-agy`、`TMPDIR=/dev/shm/aigit-agent-ws/tmp-agy`、`HOME=/dev/shm/aigit-agent-ws/tmp-agy/home`（仅校验插件包命令设置临时 `HOME`，全程未触碰真实用户家目录配置，未触发任何模型调用）下执行：

1. `HOME=/dev/shm/aigit-agent-ws/tmp-agy/home agy plugin validate --strict --json crates/aigit-agent/packages/agy`：退出码 `0`，`"findings": []`。
2. `cargo test -p aigit-agent --test agy`：9 项测试全部通过。
3. `cargo clippy -p aigit-agent --all-targets -- -D warnings`：零警告通过。
4. `cargo fmt -p aigit-agent -- --check`：格式检查通过。
