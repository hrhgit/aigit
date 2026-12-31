# `aigit-agent` 四家宿主唯一对照表

适配程序按本次事件声明 replies。四家都能在 BeforeTool 拒绝调用。Claude 和 Codex 输出 permissionDecision，agy 输出 decision，dsh 返回 action，由宿主包转为 deny 决策。现在只有[直接测试和编译](#直接测试和编译)会用到它，写文件从不拦。

本文是四家随包宿主（Claude Code、Codex、`agy`、dsh）唯一的支持对照表。
四家均已迁出为独立适配程序（`aigit-agent-claude`、`aigit-agent-codex`、`aigit-agent-agy`、`aigit-agent-dsh`），经 [host-wire v1](../host-wire.md) 接入 `aigit-agent`。各家原生包使用宿主自己的登记方式。
各家协议细节见分篇：[claude.md](claude.md)、[codex.md](codex.md)、
[agy.md](agy.md)、[dsh/README.md](dsh/README.md)、[dsh/wake.md](dsh/wake.md)。

## 直接测试和编译

宿主在工具执行前把一条能确认的命令交给本机队列。例如 `RUSTFLAGS="-D warnings" cargo check -p api` 变成 `RUSTFLAGS="-D warnings" aigit test exec -- cargo check -p api`。命令仍在原目录执行，排队和执行结果由 [aigit-test](../../test.md) 提供。用 `aigit test jobs` 查看。

| 宿主 | 接入工具 | 命中时 |
|---|---|---|
| Claude Code | `Bash` | 通过 `updatedInput` 改命令，权限判断交给宿主 |
| Codex（非 Windows 原生） | `Bash`、`bash`、`exec_command`、`shell_command`、`shell`、`local_shell` 的字符串命令 | 拒绝，给一条可复制的重跑命令 |
| agy（非 Windows 原生） | `run_command` | 拒绝，给重跑命令 |
| dsh | `bash` | 拒绝，给重跑命令 |

仓库已接入，`aigit test install` 的 `onEvent` 和 `status` 登记齐全，宿主环境能找到 `aigit` 和仓库选中的 `aigit-test` 时默认启用。用 `git config aigit-agent.testQueue false` 关闭这项引导，设回 `true` 恢复。`aigit-setup.test.enabled=false`、`aigit-test.mode=off`、缺登记或缺程序时放行。无需设置主干测试命令。

识别以下命令开头，参数按原样保留。

- `cargo test`、`cargo nextest run`、`cargo-nextest nextest run`、`cargo build`、`cargo check`、`cargo clippy`
- `pytest`、`python -m pytest`、`python3 -m pytest`
- `npm test`、`npm run test`、`npm run build`、`npm run typecheck`、`npm run check`、`yarn test`、`yarn build`、`pnpm test`、`pnpm build`、`bun test`
- `go test`、`go build`、`go vet`、`lake build`

允许前置环境赋值及 `env 名=值`。影响程序查找、仓库、队列或临时目录的赋值放行。已包装命令、带 `AIGIT_TEST_PARENT_JOB` 的子任务、显式后台、另指定工作目录、参数数组、帮助和版本选项、重定向、管道、命令替换、脚本和多条命令也放行。普通终端和未上报这些工具事件的宿主需主动使用 `aigit test exec -- <程序> <参数…>`。

拒绝时不占用工作目录。实际执行沿用原来的检查范围、版本和结果判断。`aigit-agent.check` 只扩充检查识别，例如可以把 `lake build` 设成落地检查。排队本身不授予落地资格。

## 统一约定

- **`Moment::SessionEnd`**：Claude Code、Codex、dsh 报告会话退出或释放；`agy` 无原生 hook。
- **`Host::can_reply(&HookEvent, &Reply)` 与 `TurnEnd.can_continue`**：
  回复能力按具体事件判（如 `StopFailure`、`Interrupt`、事后 `turn/end` 不可续行）。
- **`Moment::BeforeModel`**：`agy`（`PreInvocation`）与 `dsh`（`agent/pre-step` `step>=2`）
  可回 `Context`；Claude `PostToolBatch` 归入 `BeforeModel` 分隔工具批，是否可回话
  由 `can_reply` 统一区分（Claude 返回 `false`）。
- **`TurnDisposition`（由 `outcome` 与 `background` 唯一算出）**：
  宿主只报正交事实 `outcome`（`Normal`/`Failed`/`Unknown`）与 `background: Option<bool>`，
  核心在 `TurnEnd::disposition()` 唯一分类为 `Complete`、`WaitingBackground`、`Failed`
  或 `Unverified`。缺字段的旧日志按 `Unknown` + `None` 读为 `Unverified`。
- **通用工具事实与 `Moment::TaskUpdate`**：`Tool.task_id`、`Tool.background: Option<bool>`
  与 `Moment::TaskUpdate { task_id, state }` 让核心只看通用事实，不认宿主名。
- **共用规则在 [host-kit](../../../../aigit-plus/aigit-agent/host-kit/src/)**：回合构造、子 agent 结束（`background != Some(true)`）、
  空回复静默、CLI 与载荷 hook 名冲突报错均只写一次；Codex 与 dsh 共用 `apply_patch` 解析。
- **回合结束 hook 超时统一为 630 秒**：`turnEndWait` 上限 600 秒 + 默认 `confirmWait`
  10 秒 + 收尾余量 20 秒。

## `TurnDisposition` 四档来源

| 宿主 | `Complete` | `WaitingBackground` | `Failed` | `Unverified` |
|---|---|---|---|---|
| Claude Code | `Stop.background_tasks` 为空数组且无报错/中断 | `background_tasks` 非空 | `StopFailure` 或带错误/打断/异常原因 | `background_tasks` 缺失/`null` 且无报错 |
| Codex | `Stop`/`SubagentStop` 未报错且带明确空闲清单（如空 `background_tasks`、`fully_idle: true`） | `fully_idle: false`、后台标志为真或非空活动清单 | `Interrupt` 或明确错误/打断字段 | 标准 `Stop` 无后台清单（`SubagentStop` 同样按未报错+无清单归此档） |
| agy | `terminationReason == "NO_TOOL_CALL"`、`fullyIdle == true` 且无 `error` | `fullyIdle == false` | 非空 `error` 或非 `NO_TOOL_CALL` 原因 | 原因或 `fullyIdle` 缺失且无未完成证据 |
| dsh | `stop_reason == "completed"`、`active_jobs == 0`、`active_subagents == 0` 且无 `error` | `has_background_work == true` 或任一活动计数 > 0 | 已知非完成原因、`aborted: true` 或非空 `error` | 原因或任一活动计数缺失且无未完成证据 |

以上四档只决定三件事：保留还是释放占位、标不标闲着、能不能续行；`Lead` 回合结束
都请求落当前版本，自己的后台任务还开着也落，只有别的 agent 的任务还开着时不落（见 [../holds.md](../holds.md)）。

## 后台任务从开到关

各家只报“转到后台”和“结束”这两个事实，开着的任务怎么挡落地、检查结果怎么判是同一条规则
（见 [../holds.md](../holds.md)）。

| 宿主 | 转到后台（任务开着） | 结束（任务关上） |
|---|---|---|
| Claude Code | `PostToolUse` 报后台（`run_in_background`、`Monitor`、`backgroundTaskId` 等） | 回合结束 `Stop.background_tasks` 为空数组；没有单个任务的结束报告，检查结果不判 |
| Codex | `PostToolUse` 报后台（有 `process_id` 无 `exit_code`、`backgroundTaskId` 等），或未显式标同步/后台且带 `tool_use_id` 的 Shell `PreToolUse`（`background: None`，跨未确认 `Stop` 保留） | 同 `tool_use_id` 迟到的 `PostToolUse`、会话记录里该命令的 `item_completed`、回合结束带明确空闲清单、`SessionEnd` 或自身 `foregroundHold` 到期 |
| agy | 可异步工具的 `PreToolUse` 跨过 `PreInvocation` 仍未闭合，或 `Stop` 报 `fullyIdle: false` | 同一工具迟到的 `PostToolUse`（带 `Duration:` 与退出码）、`manage_task` 报 `DONE`/取消/没有后台、`Stop` 报 `fullyIdle: true` |
| dsh | `AfterTool` 的 `kind` 为 `activation`/`background`/`promoted` | 回合结束活动计数为 0 |

只有 `agy` 核实过“结束”的单个报告带退出码（见 [agy.md](agy.md)），其余三家照旧在回合结束认。

## 时刻与回话能力

`N` = `Reply::Nothing`，`C` = `Reply::Context`，`D` = `Reply::Deny`，`K` = `Reply::Continue`。
**核心在 `BeforeTool` 按已报告的写入路径回 `C`，只在让宿主改用排队命令时回 `D`**。整文件覆写盖掉了什么，在 `AfterTool` 说（`agy` 留到下次 `BeforeModel`），见[送话](../delivery.md)。
此处不由某个宿主的占位清单决定是否交付；无写入路径的普通调用仍可快速跳过，
`aigit-agent hosts --emit-matchers` 从同目录四家随包适配程序的 `metadata` 子命令读取过滤清单
（`agy` 的 `hooks.json` `matcher` 与 `aigit_host_agy::pre_tool_matcher()`、`dsh` 的 `hosts/dsh/src/index.ts` 工具表均据此对齐）。

| 时刻 | Claude Code | Codex | agy | dsh |
|---|---|---|---|---|
| `SessionStart` | N、C | N、C | N、C | N、C |
| `SessionEnd` | N | N | 无原生 hook（调用则 N） | N |
| `TurnStart` | N、C | N、C | 无原生 hook（调用则 N） | N、C |
| `BeforeModel` | N（`PostToolBatch`，不可回话） | N（未登记 `PreModelRequest`） | N、C（`PreInvocation`） | N、C（`pre-step` `step>=2`） |
| `BeforeTool` | N、C、D（写入路径命中时 C） | N、C、D（写入路径命中时 C） | N、D | N、C、D（写入路径命中时 C） |
| `AfterTool` | N、C | N、C | N（留到下次 `BeforeModel`） | N、C |
| `TaskUpdate` | 无 | 无 | N（`manage_task` 译入） | 无 |
| `TurnEnd` | `Stop`/`SubagentStop` N、K；`StopFailure` N | `Stop`/`SubagentStop` N、K；`Interrupt` N | `Stop` N、K | `turn-stopping` N、K；事后 `turn/end`、`subagent/end` N |

### 失败命令的编译诊断

只有宿主提供完整 Cargo JSON 时才可能核实继承。Claude Code 从 `tool_response.stdout` 或 `error` 读，Codex 从 `tool_response` 的 `stdout`、`output` 或字符串结果读，agy 从 `result` 读。dsh 当前缺完整编译输出。适配器只转交[结构化特征](../../test-fast.md)。能否在当次回复里说明背景仍按上表判断。

## 空闲叫醒（`wake`）

| 宿主 | 实现方式 | 局限与退路 |
|---|---|---|
| Claude Code | hook 记下跨会话 Unix socket、口令与 `CLAUDE_CONFIG_DIR`；核对 `sessions/` 为 `idle` 后发 `auth` + `user` 两行 | 第二行格式未公开、仅 Unix；失败退回下一轮，见 [claude.md](claude.md) |
| Codex | 锁探测线程活着后调 `codex queue --thread`（超时杀整棵进程树），有控制 socket 加 `--remote` | 依赖实验命令、TUI 轮询约 5 秒延迟、`--ephemeral` 不可叫醒，见 [codex.md](codex.md) |
| agy | 启动时传 `ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token)`，扫日志取 HTTP 端口调 `SendUserCascadeMessage` | 依赖未公开本机接口；口令按仓库保管，见 [../wake.md](../wake.md) |
| dsh | 桥接监听本机随机 TCP 端口与随机口令，核对 `agent.status === 'idle'` 后调 `followup` | 仅常驻进程有效，`headless` 单轮即退，见 [dsh/wake.md](dsh/wake.md) |

## 安装与启用

| 宿主 | 安装与启用方式 |
|---|---|
| Claude Code | `aigit setup`（用户级）或 `--project`（本仓库）；市场名 `aigit`，包名 `aigit-agent`。无逐条 hook 信任步骤 |
| Codex | `aigit setup`（仅支持 `$CODEX_HOME` 全局，也可写 `--global`）；装后 8 条 hook 默认 `untrusted`，需在 `/hooks` 信任或用 `--dangerously-bypass-hook-trust` |
| agy | `aigit setup`（用户级）或 `--project`（经 `aigit-agent-agy` 渲染绝对路径并写入 `.agents/plugins/aigit-agent/`）。无单独 hook 信任步骤 |
| dsh | `aigit setup`（或 `--global --host dsh`，经 `aigit-agent-dsh` 按 `aigit-setup.dshProfiles` 装入，默认 `headless,web`，仅支持全局）；桌面端 `desktop` profile 由桌面应用管理 |

## 前端支持

| 宿主 | 命令行与 TUI | 桌面端 | IDE、ACP 与其他前端 |
|---|---|---|---|
| Claude Code | CLI/TUI 生效；`claude -p` 生效，`--bare` 跳过 | 本地与 SSH 生效；Windows 版打开 WSL 共享目录时[转进发行版处理](claude.md#4-windows-版打开-wsl-里的仓库)；Desktop WSL、云会话、Cowork 不加载 | VS Code 与 JetBrains CLI 生效；Web 云会话不生效，Remote Control 随本机 |
| Codex | `codex exec` 与 TUI 生效（需已信任或绕过） | 文档支持本地插件与 hook（需信任，未本机实测） | VS Code 扩展视内嵌版本、信任与 `PATH`（未实测）；其余 IDE 未确认 |
| agy | CLI 与 TUI 生效 | Antigravity App 生效（共用 `~/.gemini/config/plugins/`） | Antigravity IDE、VS Code/VS/Eclipse 扩展与本机 `agy acp` 生效；`--remote-agent` 不带本机插件 |
| dsh | `headless` profile 生效；无内置 TUI | Desktop profile 生效（由桌面应用管理安装） | Web、ACP、SDK profile 分别装入即生效；无独立官方 IDE 插件包 |

## 前台启动与续开

用 [aigit agent start](../launch.md) 指定宿主。模型和强度可在新开或续开时传入，具体取值由安装的宿主及模型决定。

| 宿主 ID | 新开与续开 | 模型和思考强度 |
|---|---|---|
| `codex` | 前台 Codex CLI。`--resume` 使用会话 UUID | `--model` 接受 Codex 模型名，`--effort` 使用该模型的思考强度 |
| `claude` | 前台 Claude Code CLI。`--resume` 使用会话 UUID | `--model` 接受模型名或 `sonnet` 等别名，`--effort` 使用 `low`、`medium`、`high`、`xhigh` 或 `max` |
| `agy` | 前台 Antigravity CLI。`--resume` 使用会话 UUID | `--model` 接受 Antigravity 模型名，`--effort` 使用 `none`、`low`、`medium`、`high`、`xhigh` 或 `max` |
| `dsh` | DSH headless 在前台运行单轮，须传 `--prompt`。`--resume` 使用 `session-<UUID>` | `--model` 使用 `<提供方>/<模型>`。传 `--effort` 时须同时指定模型 |

## 子 agent 对照

| 宿主 | 认出子 agent | 认出上级 | 子 agent 结束 hook | 能让它接着做 | 工具结果进谁的上下文 |
|---|---|---|---|---|---|
| Claude | `agent_id` | 旁文件 `parentAgentId` | `SubagentStop` | `decision:block` | 调工具的子 agent |
| Codex | `agent_id` | 子 transcript 首行 `parent_thread_id` | `SubagentStop` | `decision:block` | 调工具的子 agent |
| agy | `conversationId != rootConversationId` | 派发消息 `sourceMetadata.tool.conversationId` | 子 agent 的 `Stop`（`background != Some(true)`） | `decision:continue` | 不追加（留到下次 `PreInvocation`） |
| dsh | `origin:subagent` 与子 session id | `header.parentSession` | 本地 `turn-stopping` / 事后 `turn/end` / `subagent/end` | 仅本地停止前 `steer` | 执行工具的 agent |

## 已知边界与局限

- **`Unverified` 只影响空闲确认与后台占位释放**：无开着的后台或保留异步任务时回合结束照常落当前版本
  （见 [../landing.md](../landing.md)），但不会在未确认时释放已有后台占位或带身份的可异步占位（此时也不落），也不给不查空闲的宿主触发外部叫醒。Codex 审批被拒与后台未结束在缺结束证据时不可区分，见 [codex.md](codex.md) 第 5 节。
- **部分工具 `ok` 保留未知**：Codex 纯文本 `PostToolUse`、旧版 `agy` 缺 `result`、
  dsh 持久 shell 与交互 PTY 无法稳定判定退出码时均填 `None`。
- **dsh `session/disposed` 与 PTC**：`session/disposed` 可能伴随回滚/移除，仅作观察；
  `run_code` 内直接调 `fs` 由后续工作区快照兜底。
