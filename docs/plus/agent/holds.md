# 目录占位（`hold`）与回合结束决策表

## 占位模型

当命令、多文件改写或后台任务正在读写工作目录时，插件向内核申请目录占位
（`aigit hold`），让主干自动并入等它们做完再改文件。

- **统一存放**：前台占位、后台占位及跨目录访客占位都收在目标目录按 `agent`
  分键的 `session.holds` 中。
- **单一到期时间**：每条占位只有一个到期时间 `until`（Unix 秒），本地与内核共用；
  配置 `backgroundHold = 0` 或 `foregroundHold = 0` 时立即放掉对应占位。
- **后台来源跟踪（`BgState`）**：后台占位按 `tool_id -> Pending | Confirmed`
  记录来源。无 id 的 `BeforeTool` 按 `call:<seq>` 记，防止无关
  `AfterTool` 误放。
- **批量升格**：多个未闭合的前台占位跨过 `BeforeModel` 升格为后台占位时，
  只调一次 `aigit hold`。
- **释放顺序**：在提交落地和回合结束落地时，**先放掉这一轮该放的全部占位，
  再发版本、排队、等结果**。放完仍有开着的后台任务就不排队（见下节）；
  回合结束放完占位且没有开着的后台任务时，调 `publish --catch-up`（有未走完的自身落地时先补跟，走完即照常发版并自动落地；主干上别的无关提交不挡落地；补跟受阻则挂 `publish-failed` 待办留待处理）。

## 后台任务或并发命令开着的时候

宿主报告某个任务转到后台，或同一轮里有并发命令仍在执行，从开始起到宿主报告它结束为止
都算“开着”。开着的任务是占位表里仍活着的本目录占位（`Hold::is_open_task`：包括后台占位
与尚未闭合的并发前台占位，各家宿主共用 `hold::has_open_task`；当前结束的工具或回合会先放掉
自身占位再判）：

1. **目录被占住**：不并主干，也不落地。所有落地时机最后都经 `core/landing/` 的同一个落地函数
   （`decide::land_version`），目录里有开着的任务就返回 `Landing::Held`，不排队。
   哪怕两条并行命令里的第一条在 `BeforeModel` 升格之前就跑完，另一条仍留着未闭合的前台占位，
   也不会提前落地。跨目录访客的占位属于别处的会话，不算本目录开着的任务。
2. **这条命令的检查结果先不判**：转后台那一刻的结果不算检查通过，等结束的报告再判，
   和前台命令跑完一样处理：退出码 0 且版本没变算通过，别的算失败；失败的检查清掉
   `checked_version` 并记下检查失败状态（见 [landing.md](landing.md)）。
3. **结束之后照常走**：结束的报告到了，就在那一次 hook 照现有的落地时机判落不落；
   检查通过时另有任务还开着，记下的 `checked_version` 等最后一个开着的任务结束的那次
   hook 再落（版本仍是它才落）。

宿主一直没报结束（比如它崩了），占位照下面的决策表在回合结束时放掉，不另加计时器；
放不掉的后台占位到 `backgroundHold` 到期为止。各家怎么报“转后台”和“结束”见
[hosts/README.md](hosts/README.md)。

## 哪些工具在 `BeforeTool` 占 `hold`

各宿主唯一的 `ToolHoldSpec` 表声明两类工具：

- **后台占位**：明确启动后台任务的工具（如 `run_in_background: true`、Claude `Monitor`）
  以及可异步转后台的工具（`agy` 的 `run_command`/`schedule`/`invoke_subagent`/
  `run_workflow`/`swarm(add)`，进入时记可升格前台占位，跨过 `PreInvocation` 仍未闭合即升格）。
- **前台占位**：前台 shell 与多文件改写工具（如 `Bash`/`apply_patch`/`MultiEdit`/
  Claude `REPL` 等，按宿主列在 [hosts/README.md](hosts/README.md) 各分篇）。
- **其余普通工具**：不占 `hold`，`BeforeTool` 经轻量 serde 窥探直接短路返回。

## 回合结束统一决策表（`turn::decide_turn`）

回合结束按角色（`Lead` / `Helper`）、`TurnDisposition`、宿主报的 `background`
（`Some(true)` / `Some(false)` / `None`）及该 agent 与所有子孙名下是否存在确认过的
后台占位，一次性算出四件事（落不落、放哪些占位、续不续行、标不标空闲）。
“是否落地”为“是”的行，先做完占位动作，仍有开着的后台任务时照上一节不落：

| 角色 | `TurnDisposition` | 本地有确认后台占位 | 占位动作 | 是否落地 | 续行 / 标空闲 |
|---|---|---|---|---|---|
| `Helper` | 任意（`background == Some(true)`） | 任意 | 保留自身后台、清试探与前台 | 否 | 否 / 不动主会话 |
| `Helper` | 其余 | 任意 | 放自身全部占位并移交代办 | 否 | 仅可续行且有待办时续行 / 不动主会话 |
| `Lead` | `Complete` | 任意 | 放本人及子孙全部占位 | 是 | 有待办则续行 / 已确认空闲 |
| `Lead` | `WaitingBackground` | 任意 | 升格并保后台占位 | 否（任务开着） | 否 / 保持忙 |
| `Lead` | `Failed` | 任意 | `bg == Some(false)` 全放，否则只放前台与试探 | 是 | 否 / 保持忙 |
| `Lead` | `Unverified` | 是 | 保留确认后台，清前台与试探 | 否（任务开着） | 否 / 保持忙 |
| `Lead` | `Unverified` | 否 | `bg == Some(false)` 全放，否则只放前台与试探 | 是 | 有待办则续行 / 未确认空闲 |

`Lead` 标空闲还同时要求：本轮未因续行跳过待办、回合末 `publish` 成功、本次回复为
`Reply::Nothing`、且会话未结束（详见 [wake.md](wake.md)）。
