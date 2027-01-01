# 目录占位（`hold`）与回合结束决策表

实际 hook 入口的 `actor_role` 给每个调用方分配 `Lead`，包括独立子任务。下表 `Helper` 是决策函数接受的角色。父子关系用于收回占位，子任务同样经过统一落地判断。

## 同目录并行

主会话和子任务共用一套占位键。键的范围包含所属主会话，两个宿主即使给出相同会话号、子任务号和工具号，也可以同时占位。结束、压缩、恢复都保留别人的占位。任一命令仍占位时主干自动并入会等待。

工具占位之外，写入者在这轮第一次写入或写入结果未知时留下记录。其他主会话的自动落地要等它结束回合。记录沿用前台占位时长，强杀后按原有到期规则释放。后台命令仍按各自的到期时间处理。只读工具和单纯问答不会留下写入记录。

## 命令在哪个目录运行

- [`aigit run`](../run.md#跑的时候) 自己在开跑前占住实际启动目录，排队期间让目录正常跟主干。每次执行有独立的键，自动落地时也由执行器保管。主干可以接收本目录的版本，测试读到的文件等它结束后再自动更新。
- hook 识别出整条命令交给 `aigit run` 或 `aigit test compare` 时（包括 Claude 自动改写、先换目录再调用和带 `-C` 的调用），仍记录本目录的检查开始版本，把占位和释放交给执行器。另有独立命令时，例如 `cargo build && aigit run -- cargo test`，hook 还要保护前面的编译，沿用整次工具调用的占位。
- Codex CLI 0.180.0 实测，指定 `exec_command.workdir` 时，`PreToolUse` 和延迟的 `PostToolUse` 都把启动目录放在顶层 `cwd`。hook 进程所在目录与它不同时，适配器核对本次会话记录首行的会话号和目录。工具输入单列 `workdir` 时，直接用它定位。确认跨工作目录就按访客处理，保留目标目录原有会话。只在命令字符串里换目录时，hook 看到的是启动前的目录，普通命令只能保护这个目录。
- Claude Code 2.1.357 实测，后台 Bash 的两次工具回报都给会话 `cwd`。启动时按这个目录暂占。转后台的回报带 `backgroundCwdHint` 时，只能确认会话目录不足以定位任务，随即放开这次暂占。回合结束只列出 shell 任务时，保留已确认的占位，避免从任务清单重新占住会话目录。其他后台任务和同目录命令各自处理。
- 两家都没有提供脚本内部 `cd` 之后的目标路径。hook 不解析命令里的目录参数或提示文字来选目录。跨目录长命令可在目标目录启动 `aigit run`，或在目标目录用 `aigit hold <键> --for <秒>` 手动占位，结束时运行 `aigit hold --release <键>`。

测试占着期间，若上一笔本目录落地还没并回来，下一轮结束时先记版本。待测试释放目录后，按原有补跟规则继续，避免把暂时不能补跟误报成记版本失败。

## 占位模型

当命令、多文件改写或后台任务正在读写工作目录时，插件向内核申请目录占位
（`aigit hold`），让主干自动并入等它们做完再改文件。

- **统一存放**：hook 管理的前台占位、后台占位及跨目录访客占位都收在目标目录按 `agent`
  分键的 `session.holds` 中。
- **单一到期时间**：每条占位只有一个到期时间 `until`（Unix 秒），本地与内核共用；
  配置 `backgroundHold = 0` 或 `foregroundHold = 0` 时立即放掉对应占位。
- **后台来源跟踪（`BgState`）与按来源独立到期（`source_until`）**：后台占位按
  `tool_id -> Pending | Confirmed` 记录来源，并按来源独立记录到期时间 `source_until`
  （缺省回退 `Hold::until`）。新开任务或按 `task_id` 刷新的
  `TaskUpdate(Running)` 不会延长其他旧任务的到期时间；释放较晚到期的来源后若仅余
  更早到期或已过期的来源，会同步收紧或释放内核占位。无 id 的 `BeforeTool` 按
  `call:<seq>` 记，防止无关 `AfterTool` 误放。
- **升级目标与可靠身份约束**：只有 `may_promote_async: true`（`BeforeTool` 时
  `Tool.background == None`）且带可靠身份（非空 `tool_id` 或 `task_id`）的前台占位
  属于异步保留/升级目标：在有 `BeforeModel` 的宿主上跨过 `BeforeModel` 批量升格进
  后台占位（只调一次 `aigit hold`）；在无 `BeforeModel` 且回合结束无空闲清单
  （`TurnEnd(background: None)`）的宿主上，按各自 `tool_id` 独立键和独立
  `foregroundHold` 到期时间跨 `Stop` 与 `TurnStart` 保留，不把未确认的 `Stop` 或
  无关 `AfterTool` 当作结束证明。
- **M-06 收回范围**：在无 `BeforeModel` 的宿主上，未匹配的无关 `AfterTool` 只收回
  同 agent 名下**无可靠身份**（`tool_id` 与 `task_id` 皆空）的前台占位，绝不误放
  其他带可靠身份的并发或跨轮任务；无可靠身份的占位也不进入异步升级目标。
- **释放顺序**：在提交落地和回合结束落地时，**先放掉这一轮该放的全部占位，
  再发版本、排队、等结果**。放完仍有开着的任务时，落不落见下节；
  回合结束放完占位且没有开着的后台任务时，调 `publish --catch-up`。有未走完的自身落地时先补跟，走完即照常发版并自动落地。主干上别的无关提交不挡落地。遇到上文的测试占位先记版本，其他补跟失败挂 `publish-failed` 待办留待处理。

## 后台任务或并发命令开着的时候

宿主报告某个任务转到后台，或同一轮里有并发命令仍在执行，从开始起到宿主报告它结束为止
都算“开着”。开着的任务是占位表里仍活着的本目录占位（`Hold::is_open_task`：包括后台占位
与尚未闭合的并发前台占位，各家宿主共用 `hold::has_open_task`；当前结束的工具或回合会先放掉
自身占位再判）：

1. **目录被占住**：不并主干，只有提交和回合结束落地。所有落地时机最后都经
   `core/landing/` 的同一个落地函数（`decide::land_version`），由 `Ask` 说明是哪种时机；检查通过，
   以及别的 agent 的任务还开着时的回合结束，
   遇到开着的任务返回 `Landing::Held`，不排队。落地要先跟上主干时怎么让开占位，见 [landing.md](landing.md)。
   哪怕两条并行命令里的第一条在 `BeforeModel` 升格之前就跑完，另一条仍留着未闭合的前台占位，
   也不会因检查通过提前落地。跨目录访客的占位属于别处的会话，不算本目录开着的任务。
2. **这条命令的检查结果先不判**：转后台那一刻的结果不算检查通过，等结束的报告再判，
   和前台命令跑完一样处理：退出码 0 且版本没变算通过，别的算失败；失败的检查清掉
   `checked_version` 并记下检查失败状态（见 [landing.md](landing.md)）。
3. **结束之后照常走**：结束的报告到了，就在那一次 hook 照现有的落地时机判落不落；
   检查通过时另有任务还开着，记下的 `checked_version` 等最后一个开着的任务结束的那次
   hook 再落（版本仍是它才落）。

有的宿主会漏报结束，却在自己的记录里写明了（Codex 的后台命令没人轮询就不补 `PostToolUse`）。
回合开始、工具结束和回合结束时，若该 agent 还有这样的占位，`aigit-agent` 先经 `ended_tools` 查询问宿主哪些调用已经结束，
放掉它们再判落不落（见 [host-wire.md](host-wire.md)）。没有结束记录的仍算开着。

宿主一直没报结束，也没有记录可查（比如它崩了），占位照下面的决策表在回合结束时放掉，不另加计时器；
放不掉的后台占位到 `backgroundHold` 到期为止，跨回合保留的带身份可异步占位到自身
`foregroundHold` 到期为止（到期后下一个落地时机照常落）。各家怎么报“转后台”和“结束”见
[hosts/README.md](hosts/README.md)。

## 哪些工具在 `BeforeTool` 占 `hold`

各宿主唯一的 `ToolHoldSpec` 表声明两类工具：

- **后台占位与可异步占位**：明确启动后台任务的工具（如 `run_in_background: true`、
  Claude `Monitor`）记后台占位；进入时 `Tool.background == None` 且带可靠身份的
  可异步工具（如 `agy` 的 `run_command`/`schedule`/`invoke_subagent`/
  `run_workflow`/`swarm(add)`，以及 Codex 未显式标明同步/后台的 Shell 类工具）记
  `may_promote_async: true` 前台占位，跨过 `BeforeModel` 升格或在无空闲清单的 `Stop`
  后独立保留。
- **严格前台占位**：明确同步的前台 shell 与多文件改写工具（如 `apply_patch`、
  `MultiEdit`、显式 `run_in_background: false` 的命令、Claude `REPL` 等，按宿主列在
  [hosts/README.md](hosts/README.md) 各分篇），在 `Stop`/`TurnStart` 释放。
- **其余普通工具**：不占 `hold`，`BeforeTool` 经轻量 serde 窥探直接短路返回。

## 回合结束统一决策表（`turn::decide_turn`）

回合结束按角色（`Lead` / `Helper`）、`TurnDisposition`、宿主报的 `background`
（`Some(true)` / `Some(false)` / `None`）及该 agent 与所有子孙名下是否存在确认过的
后台占位或保留中的带身份异步占位（`hold::has_retained_task_in_subtree`），一次性
算出四件事（落不落、放哪些占位、续不续行、标不标空闲）。
“是否落地”为“是”的行，先做完占位动作。别的 agent 的任务还开着时照上一节不落。若宿主标明 `background_cwd_unknown`，后台仍算运行中，占位动作按目录未知处理，只保留已确认的后台和带身份的异步占位。

| 角色 | `TurnDisposition` | 本地有确认后台或保留异步占位 | 占位动作 | 是否落地 | 续行 / 标空闲 |
|---|---|---|---|---|---|
| `Helper` | 任意（`background == Some(true)`） | 任意 | 保留自身后台、清试探与前台 | 否 | 否 / 不动主会话 |
| `Helper` | 其余 | 任意 | `bg == Some(false)` 全放，否则保确认后台与保留异步、放严格前台与试探 | 否 | 仅可续行且有自身待办时续行（显式 `--to` 保留原地址，不转给上级） / 不动主会话 |
| `Lead` | `Complete` | 任意 | 放本人及子孙全部占位 | 是 | 有待办则续行 / 已确认空闲 |
| `Lead` | `WaitingBackground` | 任意 | 升格并保后台占位 | 是 | 有待办则续行 / 未确认空闲 |
| `Lead` | `Failed` | 任意 | `bg == Some(false)` 全放，否则保确认后台与保留异步、放严格前台与试探 | 是 | 否 / 保持忙 |
| `Lead` | `Unverified` | 是 | 保留确认后台与保留异步，清严格前台与试探 | 是 | 有待办则续行 / 未确认空闲 |
| `Lead` | `Unverified` | 否 | `bg == Some(false)` 全放，否则清严格前台与试探 | 是 | 有待办则续行 / 未确认空闲 |

`Lead` 标空闲还同时要求：本轮未因续行跳过待办、回合末 `publish` 成功、本次回复为
`Reply::Nothing`、且会话未结束（详见 [wake.md](wake.md)）。
