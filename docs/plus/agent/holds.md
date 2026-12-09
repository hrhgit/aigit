# 目录占位（`hold`）与回合结束决策表

## 占位模型

当命令、多文件改写或后台任务正在读写工作目录时，插件向内核申请目录占位
（`aigit hold`），让主干自动并入等它们做完再改文件。

- **统一存放**：前台占位、后台占位及跨目录访客占位都收在目标目录按 `agent`
  分键的 `session.holds` 中。
- **单一到期时间**：每条占位只有一个到期时间 `until`（Unix 秒），本地与内核共用；
  配置 `backgroundHold = 0` 或 `foregroundHold = 0` 时立即放掉对应占位。
- **后台来源跟踪（`BgState`）**：后台占位按 `tool_id -> Pending | Confirmed`
  记录来源（状态文件对旧格式 `"provisional"` 留有一处过渡兼容 alias，
  待格式号升级后删除）。无 id 的 `BeforeTool` 按 `call:<seq>` 记，防止无关
  `AfterTool` 误放。
- **批量升格**：多个未闭合的前台占位跨过 `BeforeModel` 升格为后台占位时，
  只调一次 `aigit hold`。
- **释放顺序**：在提交落地和回合结束落地时，**先放掉这一轮该放的全部占位，
  再发版本、排队、等结果**。后台占位仍在时照常请求落地，只挡主干并入工作目录
  （不改工作目录里的文件）；无后台占位时，回合结束等落地期间目录也不会被本轮占位挡着跟主干。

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
后台占位，一次性算出四件事（落不落、放哪些占位、续不续行、标不标空闲）：

| 角色 | `TurnDisposition` | 本地有确认后台占位 | 占位动作 | 是否落地 | 续行 / 标空闲 |
|---|---|---|---|---|---|
| `Helper` | 任意（`background == Some(true)`） | 任意 | 保留自身后台、清试探与前台 | 否 | 否 / 不动主会话 |
| `Helper` | 其余 | 任意 | 放自身全部占位并移交代办 | 否 | 仅可续行且有待办时续行 / 不动主会话 |
| `Lead` | `Complete` | 任意 | 放本人及子孙全部占位 | 是 | 有待办则续行 / 已确认空闲 |
| `Lead` | `WaitingBackground` | 任意 | 升格并保后台占位 | 是 | 否 / 保持忙 |
| `Lead` | `Failed` | 任意 | `bg == Some(false)` 全放，否则只放前台与试探 | 是 | 否 / 保持忙 |
| `Lead` | `Unverified` | 是 | 保留确认后台，清前台与试探 | 是 | 否 / 保持忙 |
| `Lead` | `Unverified` | 否 | `bg == Some(false)` 全放，否则只放前台与试探 | 是 | 有待办则续行 / 未确认空闲 |

`Lead` 标空闲还同时要求：本轮未因续行跳过待办、回合末 `publish` 成功、本次回复为
`Reply::Nothing`、且会话未结束（详见 [wake.md](wake.md)）。
