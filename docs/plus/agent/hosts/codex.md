# Codex 适配记录

本文记录 `aigit-agent` 对 Codex（实测基线 `codex-cli 0.173.0`，插件包名 `aigit-agent`，
市场名 `aigit`）的协议细节。四家统一对照（回话能力、前端支持、安装与子 agent 汇总）
见 [README.md](README.md)。

`aigit-agent-codex` 负责原生 hook、反向叫醒与全局装卸。它和 Claude Code 共用 [Rust 命令入口](../../../../aigit-plus/aigit-agent/host-kit/src/adapter.rs)，经 [v1 协议](../host-wire.md)向 `aigit-agent` 提交事实。安装及信任步骤见[宿主包](../../../../aigit-plus/aigit-agent/hosts/codex/README.md)。

## 查额度和停止原因

在执行目录运行 `aigit agent quota codex [--model <模型>] --json`。省略模型时读启动配置的默认模型。字段含义见[共用约定](../quota.md)。

- 适配器读取 Codex 的配置、所选 profile 和提供方。直连时在同一目录启动官方 app-server，调用 `account/read` 和 `account/rateLimits/read`，按模型取对应限制，读取窗口和额外额度。无法判断提供方时返回 `unknown`。
- 提供方指向运行中的本机 Magpie 时，用 curl 只读 `GET /v1/magpie/quotas?kept=1&holds=0`。按模型目录、组成员、停用项、账号选择和允许的模型找到订阅，再用缓存的 `pin` 对应各自窗口。只见中转余额时答 `unknown / balance_only`。缓存保留原读数时间，已过重置点的窗口需要新读数。
- 组内有确定可用的成员就答 `available`。覆盖不全时标 `complete=false`，其余成员都已用完也只能答 `unknown`。全部确认用完才答 `exhausted`。每个账号取阻塞窗口中最晚的重置时间，再取各账号中最早的一个。百分比分窗口列出。
- `aigit agent stop-reason codex <会话号> (--turn <回合号> | --start <Unix 秒>) --json` 读取该会话的最终 `task_complete.error.codex_error_info`。用量耗尽、临时限流、连接失败、支出上限和登录失败分别报告。同秒多轮、只有重试、只有文字或单独的 HTTP 429 都答 `unknown`。

2026-12-30 在 Mac 上用临时仓库指定本次构建的程序，实测完整查询命令。一次复测中，订阅 60.6 毫秒，返回可用和四个窗口。默认中转 61.9 毫秒，只有余额。自动组 57.6 毫秒，确认可用、覆盖不全。直连和耗尽用脱敏样例验证。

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
  `$CODEX_HOME/config.toml` 的 `[hooks.state."aigit-agent@aigit:..."]`。命令路径或插件内容变化后，已有信任会变成 `modified`，Codex 在启动程序前报失败。两种情况下 `codex exec` 都可能成功退出。
- **检查入口**：`aigit setup --check --host codex` 核对登记、市场和缓存后，用登记的 `SessionStart` 命令回放一次，核对返回内容。八条命令共用同一程序。检查只把核对过的包和本插件的信任字段放进临时目录，由 Codex CLI 的 `hooks/list` 判断每一条是否启用和信任。检查失败时看 `problem` 和 `hint`。实测见[问题记录](../../../issues/2026-12-31-codex-hooks-all-fail.md)。
- **会话漏收**：已登记 Codex 的仓库中，`aigit status` 和 `aigit agent status` 按接入目录查询当前 `CODEX_HOME` 的会话索引。未归档主会话在接入后有成功的文件修改事件或结束过一轮，且会话状态和回合记录均无收信证据时，报 `missing_hooks`，列出目录、会话和检查命令。收到该会话的 hook 后解除。临时会话缺少索引或记录时无法判断。只在查状态时读取，按路径过滤的查询仍按已记读写筛选。
- **未登记事件**：`PreModelRequest`（仅观测，不登记以免白起子进程）、`PostModelRequest`、
  `PermissionRequest`、`PreCompact`/`PostCompact`、`SubagentStart` 及未知事件返回 `Ok(None)`。
- **渲染格式**：
  - `PreToolUse` 的字符串命令（含实际由 `exec_command` 上报的 `Bash`）命中[直接测试和编译](README.md#直接测试和编译)时，使用已接入的 `deny` 和 `permissionDecisionReason` 给出同目录重跑命令。当前接口没有已确认可用的命令改写回路。原生 Windows 默认 shell 语法、非 sh/bash/zsh 的显式 shell、命令数组及同时含 `cmd` 和 `command` 的输入无法可靠还原，放行。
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
  - `BeforeTool` 仍只给 shell / 多文件工具建立 `hold`；宿主报告的写入路径由 `aigit-agent` 统一查找来源，并按回复能力送出附注。其余无写入路径的工具快速短路返回。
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
  - `PreToolUse` 时，Shell 类工具（`Bash`/`bash`/`shell`/`shell_command`/`exec_command`/
    `local_shell`）若载荷未显式给出 `run_in_background`/`background` 布尔值，因实测
    `0.173.0` 不暴露 `yield_time_ms` 或后台标记，`background` 保留 `None`（记为可异步
    保留的前台占位）；显式给 `true`/`false` 时照用，非 Shell 工具保持 `Some(false)`。
  - `PostToolUse` 已标后台（含 `process_id` 且无 `exit_code`、非空 `backgroundTaskId` 等）
    时 `ok = None`；否则优先看 `interrupted` 与 `exit_code`，其次顶层 `success`/`is_error`
    和结构化 `status`；纯字符串 `tool_response` 无顶层状态时填 `None`（不猜退出码）。
    实测 `0.173.0` 的 Shell 类 `PostToolUse` 只有纯字符串，上述后台与退出码字段都没出现，见第 5 节。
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
- `aigit-agent` 调用 `aigit-agent-codex wake` 时，`codex queue` 留在同一个进程组，5 秒超时后由 `aigit-agent` 清理整棵进程树。
  直接运行独立程序时由适配器自行限时 4 秒。超时后保留待办，等原会话的正常 hook 交付。
- 标准 `Stop` 为 `Unverified`，核心记为**未确认的闲着**（`IdleState::Idle { since, confirmed: false }`）；
  没有确认过的后台占位或保留中的异步占位时回合结束照常落当前版本，且因 Codex 标明
  `wake_checks_idle`（`codex queue` 不打断进行中的回合），此时照常叫醒。

### 停下当前回合再插话（`steer`）

`aigit agent steer codex <会话号> --text "先检查日志"` 对正在执行的派工卡使用[停下并续做](../../dispatch.md#补话和交接)。普通会话或显式指定 `--turn` 时，需要连接到实际运行该会话的 Codex app-server。默认连接 `$CODEX_HOME/app-server-control/app-server-control.sock`。如果宿主通过本机 WebSocket 提供服务，可设置 `AIGIT_CODEX_APP_SERVER=ws://127.0.0.1:4500`，端口以宿主实际监听的端口为准。Windows 可用这种连接方式。

适配器用 `thread/turns/list` 查最近一轮，核对可选的 `--turn`，向同一会话发 `turn/interrupt`，再查这轮是否已变为 `interrupted`。此时长命令仍可能在运行，适配器还要用 `thread/backgroundTerminals/list` 查终端。如果有终端，就从 `thread/read` 给出的会话记录末尾倒查到这轮的 `task_started`，按调用号找出本轮启动的命令，逐个用 `thread/backgroundTerminals/terminate` 停下并核对结果。更早回合启动的命令继续运行。

确认停下后，适配器才用 `turn/start` 把正文作为原会话新一轮的用户输入。`interrupted` 和 `turn` 分别给出已停下的回合号和接收消息的新回合号。控制连接不可用、宿主缺少终端接口或无法核实停下时，命令直接报告原因。需要等对方忙完再处理时用 `aigit agent queue`。

## 4. 已知局限

- 插件 hook 装后默认 `untrusted`，需人工 `/hooks` 信任或 `--dangerously-bypass-hook-trust`。
- 纯字符串 `PostToolUse` 导致 `tool.ok == None` 时，无法触发“检查通过当场落”，仍照常在提交和回合结束落地。
- `codex queue` 属实验命令且 TUI 轮询约有 5 秒延迟；桌面端与 VS Code 扩展未在本机 GUI 实测。
  完整前端支持见 [README.md](README.md)。

## 5. 后台会话实测（`exec_command` → `write_stdin`）

2026-12-12 在 `codex-cli 0.173.0` 上离线实测：本机 `codex` 接回环地址上的假模型（固定 SSE 脚本），
在空网络命名空间、临时 `HOME`/`CODEX_HOME` 和一次性仓库里运行，只登记自写的记录 hook。
单轮场景用 `codex exec`，跨轮和审批场景用同一个 `codex app-server` 线程（TUI 与桌面端的引擎）。
脚本 `aigit-plus/aigit-agent/bench/codex_bg_probe.py`，脱敏样例同目录 `codex_bg_sample.jsonl`；
`codex_bg_replay.py <bin_dir> <样例> --scenario <名>` 把样例逐条送进 `aigit-agent-codex hook <事件>`，
每步列出占位。

hook 里看到的：

1. **名字和参数**：`exec_command` 在 Pre/PostToolUse 里报成 `tool_name: "Bash"`，`tool_input`
   只有 `{"command": ...}`，没有 `yield_time_ms` 这类参数。PreToolUse 时看不出这次调用会不会
   转入后台。
2. **`write_stdin` 不触发工具 hook**：轮询未结束的任务、轮询到任务结束、对不存在的会话号
   轮询，都没有 Pre/PostToolUse。
3. **任务号**：载荷里没有会话号（`session ID N`），也没有别的任务号。调用在 `yield_time_ms`
   内没结束时，当时不发 PostToolUse。之后某次 `write_stdin` 看到进程退出，才补发一条
   PostToolUse，`tool_use_id` 和 `tool_input` 都是启动它的 `exec_command` 的。整个生命周期里
   稳定的号只有这个原 `tool_use_id`。同一轮并行的两个后台任务各按自己的号结束，不串（`parallel`）。
4. **结束标志**：只有上面那条迟到的 PostToolUse，而且以轮询看到为准。进程在别的前台调用
   期间已退出、还没人轮询时不发，等下一次 `write_stdin` 才发（`exit_unpolled`）。从没被轮询到
   结束的任务没有 PostToolUse，`codex exec` 下直接 `Stop`、`SessionEnd`（`unfinished`）。
5. **跨轮**：在 app-server 里，第一轮带着仍在跑的后台任务结束，`Stop` 没有任何后台字段。第二轮
   轮询到它结束时，PostToolUse 带第一轮的 `tool_use_id`、第二轮的 `turn_id`（`cross_turn`）。
6. **成功状态**：前台、后台，退出码 0 或非 0，`tool_response` 都是纯字符串，没有退出码。后台
   任务那条只带最后一次轮询拿到的输出片段（`same_task` 是 `"end"`，不含先前的 `"start"`）。
   退出码只出现在给模型的文字（`Process exited with code N`）和本地会话记录里。
7. **审批被拒**：用户拒绝的命令也有 PreToolUse、没有 PostToolUse，随后 `Stop`（`declined`）。
   所以 `Stop` 时没收尾的 `Bash`，单看 hook 分不清是后台还在跑还是被拒没跑。会话记录里能分开
   （`Process running with session ID N` 对 `rejected by user`），但那是给模型看的文字。

### 没人轮询的命令怎么认结束

2026-12-27 一个真实会话（`0.180.0`）把 7 条命令转入后台，之后只看日志文件、没有用 `write_stdin` 轮询。
7 条都跑完了，却都没有 `PostToolUse`。占位各留 `foregroundHold` 那么久，两次提交和回合结束因此都没有落地。

Codex 会把每条命令的结束即时写进会话记录（`transcript_path`，子 agent 结束时用 `agent_transcript_path`）：
`payload.type` 为 `item_completed`、`payload.item.type` 为 `CommandExecution`，`item.id` 就是 `tool_use_id`。
本机 `0.173.0` 和 `0.180.0` 跑过命令的 59 个会话都有这种记录（共 4398 条）。适配器据此回答 `ended_tools` 查询
（见 [../host-wire.md](../host-wire.md)），从文件末尾往前找，遇到早于最早一条占位的记录就停。
只认结构化字段，不读给模型看的文字，也不用它的退出码判检查结果。

回放样例在 `tests/fixtures/codex_unpolled.jsonl`，由那次会话的 hook 和会话记录按原顺序脱敏得到。

当前处理在第 5 节各序列上的表现（回放核对，样例不含会话记录，即无记录可查时的表现）：

- **单轮与并行（`same_task`、`parallel`、`exit_unpolled`、`controls`）**：`PreToolUse`
  对未显式标明同步/后台的 Shell 调用记 `background = None` 并按 `tool_use_id` 独立占位；
  迟到的 `PostToolUse` 只按同号释放对应占位，并行任务各放各的、互不串号，回合结束正常落地。
  `exit_unpolled` 中已退出但未轮询的任务，要等轮询补发 `PostToolUse` 或查到会话记录才放。
- **跨轮与交错（`cross_turn`）**：第一轮 `Stop` 无空闲清单，`call_f1` 保持自身独立占位并
  记为忙、第一轮不提前落地；第二轮 `UserPromptSubmit` 与 `PreToolUse(call_f2)` 期间两项
  并存；第 6 秒 `PostToolUse(call_f1)` 仅释放 `call_f1`，保留 `call_f2`（交错的无关
  `PostToolUse` 如 `read_file` 亦不误放 `call_f2`）；第 13 秒 `PostToolUse(call_f2)` 放完
  后，第二轮 `Stop` 正常落地。
- **后台未结束与审批被拒（`unfinished`、`declined`）**：在 `codex-cli 0.173.0` 下，两者
  在 hook 载荷上完全一致（只有 `PreToolUse(Bash, tool_use_id)` 与无后台清单的 `Stop`，
  既无拒绝事件也无空闲清单），核心不读 transcript 猜文字，因此无法在 `Stop` 区分两者，
  均按该 `tool_use_id` 保留独立占位，回合暂不落地且 `idle` 为 `null`。
  - **可查状态**：`aigit hold --list` 可见 `aigit-agent-tool-<hash>` 与到期时间；工作目录
    状态 `session.holds` 记录对应 `tool_id` 与 `until`；`aigit-agent status` 报 `idle: null`。
  - **可查退出方式**：任一满足即释放，且后续新开任务不会延长旧任务的 `until`：(1) 同
    `tool_use_id` 的迟到 `PostToolUse`，或会话记录里它的结束；(2) 带明确空闲清单的 `Stop`（如
    `background_tasks: []`）；(3) `SessionEnd` 或切换会话；(4) 自身
    `aigit-agent.foregroundHold`（默认 600 秒）到期后，下一轮 `Stop` 清理并正常落地；
    应急可手动 `aigit hold <key> --release`。
- **M-06 收回范围**：无可靠身份（缺 `tool_use_id` 与 `task_id`）的前台占位不进入异步保留
  或升级目标，遇到未匹配的无关 `PostToolUse` 时仍由 M-06 收回。

没实测的：审批被拒的命令在会话记录里有没有结束记录、TUI 界面本身（只测了它底下的 app-server）、桌面端、`Interrupt` 打断正在轮询的任务、
`codex exec` 退出时没轮询的后台进程是否被杀，以及 MCP 等其他工具的 PostToolUse 与后台任务交错。
