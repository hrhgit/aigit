# aigit-agent 四家适配对照

本表描述当前四个插件包与 `HookEvent` / `Reply` 约定。适配器可解析的事件和插件实际登记的事件不完全相同，表中标出了没有原生事件或只对某种结束事件生效的情况。

## 统一约定

| 改动 | 理由 |
|---|---|
| 新增 `Moment::SessionEnd` | Claude Code、Codex 和 dsh 能报告会话结束或释放。核心需要区分会话生命周期结束与单轮结束。agy 没有对应的原生 hook。 |
| `Host::can_reply` 接收完整 `&HookEvent`，`TurnEnd` 增加 `can_continue` | Claude `StopFailure`、Codex `Interrupt` 和 dsh 事后的 `turn/end` 与正常 `Stop` 同属回合结束，但不能续行。回复能力必须按具体 hook 判断。 |
| `HookEvent` 保存规范化的 `hook_name` 与可选 `subagent` | 有的宿主只在命令行参数里给 hook 名，有的把子 agent 工具调用混在父会话事件中。核心使用统一字段，无需依赖宿主原始 JSON。 |
| `Host::capabilities()` 与 `Host::render_hook(...)` | 宿主通过 `HostCapabilities` 统一声明是否产生 `BeforeModel` 及各时刻是否可回 `Context`/`Continue`，`quiet`/`noop` 归入宿主渲染函数，不再另挂 `emits_before_model` 或单独的 `noop` 方法。 |
| 通用工具事实与 `Moment::TaskUpdate` | 删除 `Host` 上仅 `agy` 使用的四个策略方法；改为 `Tool.task_id`、`Tool.background: Option<bool>`（`None` 表示可异步转后台）与 `Moment::TaskUpdate { task_id, state }`，核心只看通用事实。 |
| 四家共用规则收在 `hosts/mod.rs` | 回合结束（`RawTurnEnd`/`build_turn_end`）、子 agent 结束（统一 `background != Some(true)`，失败也算结束）、去空白与空回复静默（`trim_non_empty`/`non_empty_reply`）、以及命令行与载荷 hook 名冲突报 `usage` 错误均在 `hosts/mod.rs` 写一次。 |
| `TurnEnd` 收为正交的 `outcome`（`normal`/`failed`/`unknown`）与 `background: Option<bool>`，由 `TurnEnd::settled()` 统一推导 | 四个宿主各自只报回合本身是否正常停下（`outcome`）以及后台任务是否仍在运行（`background`），不再重复手写推导逻辑。`settled()` 返 `Some(true)` 表示正常停下且确认无后台工作，`Some(false)` 表示回合失败/打断或有后台在跑，`None` 表示任一项未知且无明确未完成证据。 |
| Codex 与 dsh 共用 `apply_patch` 路径提取 | 两家使用相同补丁头格式，共用解析可保持路径、移动两端与空补丁语义一致。 |

`HookEvent::session_source()` 从原始输入读取宿主的会话启动原因。新增的 `hook_name`、`TurnEnd` 各字段均有 serde 默认值，缺少时按 `outcome: unknown`、`background: null`、`can_continue: false`、`continued: false` 读取（`settled()` 为 `None`）。

## `TurnEnd::settled()` 三档来源

| 宿主 | 确认结束 `Some(true)` | 确认未结束 `Some(false)` | 未知 `None` |
|---|---|---|---|
| Claude Code | `Stop.background_tasks` 是空数组且无报错/中断标志。 | `Stop.background_tasks` 非空，或 `StopFailure`，或 `Stop` 带非空 `error`/`is_error`/`interrupted`/`aborted`/异常 `stop_reason`。 | `background_tasks` 缺失或为 `null` 且无报错/中断标志。 |
| Codex | `Stop` 或 `SubagentStop` 未报错且载荷明确给出完整空闲证据，例如空 `background_tasks`、`fully_idle: true` / `fullyIdle: true`，或 `has_background_tasks: false` / `has_background_work: false`（`SubagentStop` 与 Claude 同规则，无失败即 `Normal`）。 | `Interrupt`、明确错误或打断字段、`fully_idle: false` / `fullyIdle: false`、后台标志为 `true`、非空后台任务清单或正数活动计数。 | 标准 Codex `Stop` schema 没有后台活动清单，普通 `Stop` 返回 `null`。此前 `PostToolUse` 的 `tool.background` 事件可由核心与后续事件合并判断。 |
| agy | `terminationReason == "NO_TOOL_CALL"`、`fullyIdle == true` 且没有非空 `error`。 | 非空且非 `NO_TOOL_CALL` 的结束原因、`fullyIdle == false` 或非空 `error`。 | 结束原因或 `fullyIdle` 缺失 / 空 / `null`，且没有其它明确未完成证据。 |
| dsh | `stop_reason` / `reason` 为 `completed`，`active_jobs == 0`、`active_subagents == 0`，且没有非空 `error` 或其它未完成证据。 | 已知非完成原因、`aborted == true`、`has_background_work == true`、任一活动计数大于零或非空 `error`。 | 原因或任一活动计数缺失、原因不认识，且没有明确未完成证据。 |

核心不把未知状态当作回合结束，靠别的落地信号（见“还剩下的事”第 1 条）。适配器只报告宿主当前事件能证明的事实。

## 时刻与回话能力

`N` 表示 `Reply::Nothing`，`C` 表示 `Reply::Context`，`K` 表示 `Reply::Continue`。能力由适配器的 `capabilities()` / `can_reply` 决定。表中的 `K` 还受到具体结束 hook 限制。没有拦下工具调用的回复：改文件前不拦，话放在改完的工具结果里（见 `../README.md` 的“送话”）。**核心在 `BeforeTool` 一律回 `N`**（下表 Claude/Codex/dsh 列的 `C` 仅表示宿主适配器具备在 `BeforeTool` 渲染 `Context` 的能力）；普通只读和单文件编辑在完整解析前按各宿主唯一的 `ToolHoldSpec` 表经轻量 serde 窥探（跳过未知字段）短路返回（不拿锁、不查 aigit），仅后台启动工具占按 agent 分键的后台 `aigit hold`（`aigit-agent-bg` / `aigit-agent-bg-<散列>`）、前台 shell 与多文件改写工具占前台 `aigit hold`（`aigit-agent-tool-...`，可配 `aigit-agent.foregroundHold`）；`hosts/agy/hooks.json` 的 `matcher` 与 `hosts/dsh/src/index.ts` 的 `FOREGROUND_HOLD_TOOLS` 均是该表的副本，由 `aigit-agent hosts --emit-matchers` 生成并由测试守住一致。

| 时刻 | Claude Code | Codex | agy | dsh |
|---|---|---|---|---|
| `SessionStart` | N、C | N、C | N、C | N、C |
| `SessionEnd` | N | N | 无原生 hook，若被调用则 N | N |
| `TurnStart` | N、C | N、C | 无原生 hook，若被调用则 N | N、C |
| `BeforeModel` | N（登记 `PostToolBatch` 分隔批次） | N，未登记 `PreModelRequest` | N、C | N、C |
| `BeforeTool` | N（适配器支持 C，核心恒回 N） | N（适配器支持 C，核心恒回 N） | N | N（适配器支持 C，核心恒回 N） |
| `AfterTool` | N、C | N、C | N | N、C |
| `TaskUpdate` | 无 | 无 | N（`manage_task` 译入） | 无 |
| `TurnEnd` | Stop / SubagentStop 为 N、K；StopFailure 为 N | Stop / SubagentStop 为 N、K；Interrupt 为 N | Stop 为 N、K | `agent/turn-stopping` 为 N、K；事后的 `turn/end` 与 `subagent/end` 为 N |

`SessionEnd` 的回复都不可带回。Claude 的 `SessionEnd`、Codex 的 `SessionEnd` 和 dsh 的 `session/disposed` 只用于观察。agy 没有原生会话结束 hook。

### 回合结束 hook 超时统一为 630 秒

四家宿主插件包（Claude `Stop`/`SubagentStop`、Codex `Stop`/`SubagentStop`、agy `Stop`、dsh `turn-end`）统一设 **630 秒**超时。算法：`aigit-agent.turnEndWait` 上限 600 秒 + 默认 `confirmWait`（10 秒）+ 落地发布与进程收尾余量（20 秒）= 630 秒，避免 `turnEndWait` 调大时宿主先掐断 hook（原 agy 与 dsh 的 60 秒偏短）。

## 空闲时的唤醒

| 宿主 | 可用入口 | 本插件当前行为 |
|---|---|---|
| Claude Code | 文档公开的跨会话 socket 与 token 可将消息投递给空闲会话。第二行消息体没有稳定公开的格式。 | 已实现：hook 里记下收件套接字和口令，核对 `~/.claude/sessions/` 登记的会话号和 `idle` 状态后发 `auth` + `user` 两行；失败时退回等下一次 hook，见 `claude.md`。 |
| Codex | `codex queue --thread <id> --message <text> --resume` 可请求本机 app-server 恢复线程并开始新一轮。独占线程锁可能妨碍已有 TUI 会话。 | 已实现：线程活着（线程写锁被占）时用 `codex queue` 交过去，有 app-server 控制 socket 就走 `--remote`；失败时退回等下一次 hook，见 `codex.md`。 |
| agy | 本机 language server 的 HTTP `SendUserCascadeMessage` 接口（端口来自日志，启动时用 `ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token)` 传口令）。 | 已实现外部唤醒（仅空闲时发），失败时退回等下一次 hook，见 `../wake.md`。 |
| dsh | 同进程可使用 agent 的 `followup`。headless 可另起进程续跑已保存会话。Web / Desktop 的远程 RPC 需要进程内令牌，ACP / SDK 使用父进程独占 stdio。 | 已实现：桥接在本机随机端口收叫醒请求，会话 `idle` 时调 `followup`；失败时退回等下一次 hook，见 `dsh/wake.md`。 |

## 安装是否需要人工确认

| 宿主 | 安装与启用 |
|---|---|
| Claude Code | 由用户运行插件安装命令或在插件界面安装。本包没有 marketplace 声明的安装命令，未发现 Codex 式逐条 hook 信任状态。桌面端与 IDE 仍需能在进程 `PATH` 中找到 `aigit-agent`。 |
| Codex | 安装后 8 条插件 hook 初始为 `untrusted`，交互使用时必须在 `/hooks` 或桌面端 Settings -> Hooks 审阅并信任。非交互 `codex exec` 可显式传 `--dangerously-bypass-hook-trust`。 |
| agy | 通过 `agy plugin install` 安装并启用，未发现单独的 hook 信任步骤。工具放行仍交给宿主默认权限策略。 |
| dsh | 每个 profile 通过 `dsh plugin --profile <name> add` 安装。桌面端是受管理的 profile，需通过桌面端插件管理或桌面运行时启用。 |

## 前端支持

| 宿主 | 命令行与 TUI | 桌面端 | IDE、ACP 与其他前端 |
|---|---|---|---|
| Claude Code | CLI / TUI 生效。`claude -p` 常规模式生效，`--bare` 跳过 hook。 | 本地与 SSH 会话生效。Desktop WSL、云会话与 Cowork 不加载本机插件。 | VS Code 与 JetBrains CLI 接入生效。Web 云会话不生效，Remote Control 使用本机宿主时 hook 在本机运行。 |
| Codex | `codex exec` 与 TUI 生效，前提是 hook 已信任或显式绕过信任检查。 | 文档支持本地插件与 hook。未在本机 GUI 实测，且须完成 hook 信任。 | VS Code 扩展依赖内嵌 Codex 版本、信任状态与 `PATH`，未实测。其他 IDE 未确认。 |
| agy | CLI 与 TUI 生效。 | Antigravity App 生效。 | Antigravity IDE、官方编辑器扩展和本机 ACP 接入生效。`--remote-agent` 云端会话不携带本机插件。 |
| dsh | `headless` profile 生效。当前版本没有内置 TUI。 | Desktop profile 生效，安装由桌面端管理。 | Web、ACP、SDK profile 可用，插件须分别装入目标 profile。未查到独立官方 IDE 插件包。 |

前端判断来自四份适配记录中的官方文档、CLI 帮助、本机离线插件校验和源码核对。Claude Desktop、Codex Desktop 与 Codex IDE 尚未在本机实物验证。

## 还剩下的事

1. **未知的回合结束状态不当作结束**：Codex 标准 `Stop`、旧版 Claude Code 缺少 `background_tasks`、以及 dsh / agy 缺少必要字段时会报告 `settled: null`。核心只在 `settled: true` 时无条件按回合结束落地；`settled: null` 时仅在当前版本是经 `BeforeTool`→`AfterTool` 验证通过的 `checked_version` 且未出错、无后台占位时落地，其余靠显式 `git commit` 落地（见 `../README.md`）。没有把 Codex 的后台工具启动事件与后续完成事件配对来推断结束；真跑 Codex 时看这些边界够不够，不够再做。
2. **旧版 agy 的后台任务和子会话识别**：部分旧安装的 PostToolUse 可能缺少 `result` 和 `rootConversationId`，单次工具是否转后台、工具是否由子会话触发无法完整识别。
3. **验证范围**：下表的实测均为临时 git 仓库中的 CLI 会话，不含 GUI。dsh headless 在请求模型前报缺凭据，不能把桥接测试当成真实子会话。

4. **闲置会话的外部唤醒（四家均已接入，各自仍有宿主侧局限）**：`agy` 需启动时传 `ANTIGRAVITY_SERVER_CSRF_TOKEN`（见 `../wake.md`）；Claude 跨会话消息第二行格式未公开且仅限 Unix（见 `claude.md`）；Codex 依赖实验性的 `codex queue` 且 TUI 轮询约有 5 秒延迟（见 `codex.md`）；dsh 仅在桥接常驻进程存活时可用，`headless` 单轮结束即退出（见 `dsh/wake.md`）。失败时均退回等下一次 hook 送达。
5. **部分工具结果只能保留未知值**：Codex 纯文本 PostToolUse、agy 旧版退出状态、dsh 持久 shell 与交互式 PTY 无法总是给出 `tool.ok`。这些情况继续返回 `None`，由核心依据工作区快照和后续事件判断。
6. **dsh 会话释放事件语义**：`session/disposed` 可能伴随回滚或移除。当前映射到 `SessionEnd` 用于观察，核心不应仅凭它认定用户主动结束会话。
7. **dsh PTC 直接文件操作与补丁部分提交**：`run_code` 内直接调用 Node `fs` 的路径不可静态预知，`apply_patch` 中途失败也可能部分写盘。当前由后续工作区快照校准。

## 子 agent 对照

| 宿主 | 认出子 agent | 认出上级 | 子 agent 结束的 hook | 能让它接着做 | 工具结果里的话进谁的上下文 |
|---|---|---|---|---|---|
| Claude | `agent_id`（实测） | 旁文件 `parentAgentId`（实测） | `SubagentStop`（实测） | `decision:block`（实测） | 调工具的子 agent（实测） |
| Codex | `agent_id`（实测） | 子 transcript 首行 `parent_thread_id`；临时会话可缺（实测、源码） | `SubagentStop`（实测） | `decision:block`（实测） | 调工具的子 agent（实测） |
| agy | `conversationId != rootConversationId`（实测） | 派发消息的 `sourceMetadata.tool.conversationId`（实测） | 子会话的 `Stop`，四家统一规则 `background != Some(true)` 即算结束（含失败，不再要求 `fullyIdle == true`） | `decision:continue`（实测） | 原生只能替换结果；适配器不追加（官方文档、源码） |
| dsh | `origin:subagent` 和子 session id（源码） | `header.parentSession`（源码） | 本地 `agent/turn-stopping` 或事后 `turn/end`；外部 `subagent/end`（源码） | 只在本地停止前 `steer`（源码） | 执行工具的 agent（源码） |
