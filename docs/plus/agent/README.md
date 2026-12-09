# `aigit-agent`：接各家 agent

分篇索引：

| 篇 | 讲什么 |
|---|---|
| `state.md` | 状态文件、侧车、单条读路径、损坏与清理、锁、配置和 `status` |
| `subagents.md` | 子 agent 唯一登记表 `session.agents`、遗忘淘汰和单遍跨目录定位 |
| `delivery.md` | 统一送话队列、`Word::finished()`、主干并入、动态警报和宿主回话表 |
| `premise.md` | 话看的是哪一版：`--version`、`--main`、`--checking` 和纯函数前提判断 |
| `wake.md` | 叫醒闲着的会话：触发、新鲜度、4 轮警报、口令与局限 |
| `hosts/` | 四家宿主适配器（Claude Code、Codex、agy、dsh） |

## 接进宿主

- **用各家自己的插件系统。** 一个和宿主无关的核心程序，加上每家一个很薄的插件包（Claude Code、Codex、`agy`、dsh）。`aigit agent install` 在仓库里登记 `aigit.onEvent` 和 `aigit.status`。
- **命令行、TUI、桌面端都要生效。** 同一家共享同一 agent 引擎，不靠外面常驻服务或替换启动方式。
- **核心程序和 aigit 只经命令和 JSON 来往**（统一走 `aigit-plugin-kit::center`：`publish`、`hold`、`queue wait`、`status`、`dirs`、`request` / `latest`）。
- **跨目录写与会话所有权分开。** 只有显式写路径走跨目录路由，一次扫描所有写路径（无 8 条上限），区分 `Local`、`Visitor`、`OutsideMainWrite` 并收集全仓主检出警告，详见 `subagents.md`。

## hook 在几个时刻做什么

| 时刻 | 做什么 |
|---|---|
| 会话开始 | 用普通 git 说法提醒一次（每会话一次）：做完能跑的一步就 `git commit`，提交会自动进主干（`aigit/main`）；顺手清理已删目录状态 |
| 每次工具调用之后 | 知道改了哪些文件就 `publish --path`，命令行类工具整目录 `publish`，只读不记；看是否到落地边界；送出该说的话（见 `delivery.md`） |
| 回合结束 | 落地边界之一，见下；正常结束且无后台任务时，把未说完的待办或未解的主干冲突交出去续行 |
| 子 agent 结束 | 只看 `session.agents` 判角色：共目录（`Helper`）只管自身占位与移交代办、不落地；独立 worktree 且无其他活着会话/兄弟（`Lead`）走完整回合结束表（见 `subagents.md`） |
| 工具调用之前、回合开始、模型调用前 | 工具调用前只按各宿主唯一的 `ToolHoldSpec` 表（宿主包里的过滤由 `aigit-agent hosts --emit-matchers` 对齐）对后台/前台 shell/多文件工具提前占 `hold`，其余普通调用经轻量 serde 窥探（跳过未知字段）直接短路返回；宿主工具后带不回话时（agy），留在 `inbox.words` 的话在下一次能带的时刻说 |

**每次工具调用的开销**（2026-12-07 WSL2 release 初测；最新一轮改后实测见 `state.md` 与 `bench/hookbench.py`）：

| hook | 仓库 10 个文件 | 2000 个文件 | 另挂着 200 条话 |
|---|---|---|---|
| 工具调用之前 | 1–2 ms | 2–3 ms | 1–2 ms |
| 写文件之后 | 20–23 ms | 47–53 ms | 23–49 ms |
| 只读工具之后 | 6 ms | 6 ms | 7 ms |

## 什么时候落地

**只认明确的边界。** 每次工具调用后仍记版本，但不靠规则在回合中途猜“改完了没有”（旧信号 4/5 与 `idleSteps` 已移除；中途完整度判断见 `../../ideas.md`）。

1. **回合结束。**
   - `settled: true`（宿主确认正常结束且无后台任务）：落当前版本。
   - `settled` 为空（Codex 标准 `Stop`、旧版 Claude 缺 `background_tasks` 等）：仅当当前版本等于本轮**验证过的版本**（`checked_version`）时落。
   - 出错、中断或还有后台任务在跑：只记版本，不落地、不续行、不标空闲。
2. **agent 做了 git 提交，且目录干净。**
   - 每次放行的 hook 直接读 `.git` 记下该 agent 上一次看到的 HEAD（不起 git 进程）；`AfterTool` 时 HEAD 相对上次挪动、存在非并入本机新提交且工作区干净，就用那次提交的标题请求落地。
   - 用合并提交末尾的 `Aigit-Catch-Up: <main>` trailer 识别自动并入提交（旧式 `aigit: 并入主干` 仅保留一处过渡兼容）。后台任务占着时不当场落地，提交标题留到之后沿用。

**“验证过的版本”**：前台 shell 进入 `BeforeTool` 时按 `(agent, tool_id)` 记下当前版本；对应 `AfterTool` 同时满足检查命令（`check_cmd.rs` 与 `aigit-agent.check`）、成功（`ok == Some(true)`）且版本未变（纯主干自动并入基线变化除外）才记为 `checked_version`。

**落地入口与迟到事件**：全部入口统一过 `may_land(actor, event)`（`Helper` 永不落地）；`SessionEnd` 后迟到的同会话事件在入口统一拦截，只放自身占位，不落地也不复活会话。

**落地结果按内核现状算（`outcome::settle`）**：所有入口（hook 刷新、`on-event` 经单次 `aigit dirs --status --json` 批量查询、回合结束等结果）共用幂等的 `outcome::settle(state, place, view)`：
- `kind == "land"` 且被退回、未被 `last_landed` 覆盖时：只认内核结构化 `detail.infra == true` 判环境故障（挂 `land-env:<entry>` 附注；`land_env` 警报直接从内核现状现算，不再存隐藏词条），否则挂 `land-failed:<entry>` 待办；退回别人的 `kind == "revert"` 不挂原作者。
- 落成、`noop`、取消、版本前进或改动切换/关闭时自动撤回旧失败话和过期 `queue-alarm:*`。同一版本在当前主干已退回则主干未动不重排。
- 回合结束经 `aigit queue wait --settled --json` 最多等 `turnEndWait`（默认 20 秒），放锁重锁后核对 `hook_seq` 与会话号；环境故障按 `reported_env_entry` 每条目标准错误提示一次后放行。

**占位与回合结束统一决策表（`turn::decide_turn`）**：全部前后占位及跨目录访客占位收在目标目录按 `agent` 分键的 `session.holds` 中，每条只有一个到期时间 `until`（`secs == 0` 即放掉），后台占位按来源（`tool_id -> Confirmed | Provisional`）记，多个前台占位升格只调一次 `aigit hold`，所有释放一律在 `enqueue` 前同步完成。回合结束按角色、`settled`、宿主报的后台（`true`/`false`/空）、是否出错及该 agent 与子孙的确认后台占位一次决策：报有后台则升格占位不落；报无后台则放掉本人及子孙全部占位；未知时保留确认过的后台占位、否则按 `checked_version` 落。

**主干并入、主干退回与队列告警**：
- 主干退回（`landings_dropped`）：给受影响目录挂 `dropped` 附注，说明要去掉时用 `git revert --no-edit <提交>`。
- 主干自动并入工作目录：按 `(agent, 路径)` 挂 `caught-up` 附注，与 `status` 共用 `is_idle_without_work`，详见 `delivery.md`。
- 队列告警（`queue_alarm`）：只给所属工作目录挂不阻断的 `queue-alarm:<entry>` 附注，用普通 git/代码措辞说明等待时长和瓶颈，请求结束后自动撤回。

## 冲突告诉谁

- **和主干冲突**：挂 `main-conflict` 待办（`keep = true`），全文送出一次即完成；回合结束冲突仍在则挂 `main-conflict-again`。每个落地时机仍冲突就记一次数，到第 3 次经 `alarms::compute` 现算 `conflict` 警报（见 `delivery.md`）。
- **和另一个未落地改动冲突**：挂知道就行的附注，只告诉后开始的那一方；先落地的另一方随后转为和主干冲突。

## 送话与警报

不插话、唯一 `inbox.words` 队列、`Word::finished()` 统一完成判断、全动态 `alarms::compute` 与宿主回话能力表，见 `delivery.md`。前提等待与纯函数 `is_unconfirmed` 见 `premise.md`，闲时叫醒见 `wake.md`。

## 给别的插件用的命令

别的插件（`aigit-test`、`aigit-bigfile`、`aigit-crosscheck`）统一用 `aigit agent tell` 交话，不各自接宿主：

```
aigit -C <工作目录> agent tell --key <键> [--todo] [--path <文件>]... [--paths-from <文件>] [--version <版本提交>] [--main <主干提交>] --text <话>
aigit -C <工作目录> agent tell --key <键> [--version <版本提交>] [--main <主干提交>]
aigit -C <工作目录> agent tell --key <键> --checking
aigit -C <工作目录> agent tell --key <键> --clear
```

- 默认为附注，`--todo` 为要办的事。`--path` 支持文件或目录前缀（不认通配）；多路径用 `--paths-from`（`-` 读标准输入）。附注必须挂文件，否则报 `no_paths`；待办可不挂文件，在回合结束交。
- 输出 JSON：`ok`、`dir`、`key`、`todo`、`paths`、`waiting`（是否仍未 `finished()`）、`cleared`、`version`、`main`、`confirmed`、`checking`。同目录同键原地替换，已说完的同一句话重说返回 `waiting: false`，`--clear` 连完成记录一并拿掉。
- 插件名（如 `aigit-test：…`）由说话方写进 `--text`。前提规则见 `premise.md`。

## 读过什么

留给派活用的只读记录，不拿来送话。读/列/搜索工具成功后记相对路径，追加到 `<data>/agent/reads/<hash>.log`（首行 `#session <gen> <id>`，随 `session_gen` 与侧车一起清零；翻倍且满 64 KiB 才重写去重）。`aigit agent status` 输出每目录 `read`/`wrote`（`wrote` 按不可变 `(基线, 版本)` 缓存在 `agent/wrote-cache.json`，上限 256 条 / 1 MiB）。状态文件、锁、配置与 `status` 细则见 `state.md`。
