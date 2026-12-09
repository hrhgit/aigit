# `aigit-agent`：接各家 agent

## 接进宿主

- **用各家自己的插件系统。** 一个和宿主无关的核心程序，加上每家一个很薄的插件包：Claude Code 插件、Codex 插件、`agy plugin`、dsh 插件。包里只登记 hook，hook 被叫到时调核心程序；装、卸都用各家自己的插件命令。`aigit agent install` 在仓库里登记这个插件接事件（`aigit.onEvent`）和汇总状态（`aigit.status`）。
- **命令行、TUI、桌面端都要生效。** 同一家的这几种前端用的是同一个 agent 引擎，hook 在哪个前端都会被叫到。不要求用户换启动方式，不靠外面挂一个常驻程序或 socket 去接会话。每个前端是不是真的生效，做的时候逐个确认。
- **核心程序和 aigit 只经命令和 JSON 来往**（`publish`、`land`、`hold`、`queue wait`、`status`、`dirs`、`batch`），按事件里的改动号找到工作目录。
- **跨目录写归属与会话所有权分开。** 只有显式写路径（`BeforeTool`/`AfterTool` 的 `Tool::writes`）才跨工作目录路由；只读、搜索、命令行一类的调用一律留在宿主给的 `cwd`。跨目录写到别的工作树（非主检出）时按“访客写入”处理：`BeforeTool` 对跨目录多文件补丁按目标目录占前台 `hold`（不创建或改写目标目录状态），`AfterTool` 释放并在目标目录记版本、刷新并在这次工具结果里只报直接挂在被写文件上的话，绝不改写目标目录的会话、`idle`、`readlog` 或 `hold`。主检出（`aigit.main` 所在工作树）按规范路径相等（`same_dir`）判定并缓存在 `Place`，嵌套 worktree（如 `.claude/worktrees/agent-<id>`）不会被误当成主检出；写入落在主检出里时不记到主检出上，在这次工具结果里附一句警告，宿主带不回时（agy）放进该 agent 的一次性 `deferred_notes` 队列留到下一次能带的时刻说，回合、子 agent 或会话结束时清掉。一次调用碰了几个目录，只算找到的第一个（最多看前 8 个写路径）。

## hook 在几个时刻做什么

| 时刻 | 做什么 |
|---|---|
| 会话开始 | 用普通 git 的说法提醒一句（同一个会话只提醒一次）：做完一个能跑的步骤就 `git commit` 一次，提交会自动进主干（`aigit/main`） |
| 每次工具调用之后 | 记版本：知道改了哪些文件就 `publish --path`，跑过命令行一类的工具或宿主说不清改了什么的工具就整目录 `publish`，只读的工具不记。看有没有到落地时机。有该在这时说的话，放进这次的结果里（见“送话”） |
| 回合结束 | 落地时机之一，见下。回合正常结束且没有后台任务时，还有要它办的事没说出去，或者和主干的冲突还在，让它接着做一轮 |
| 子 agent 结束 | 与上级共目录（或无主会话但同目录仍有其他活跃兄弟子 agent）时：只管理它自己名下的 `hold`，不能在任何入口落地；名下还有没说出去的要它办的事让它接着做一轮，或者交给它的上级（见“送话”）。在独立 worktree 里且目录没有活着的父会话、上级及其他活跃兄弟子 agent 时：按同一张回合结束表决定放占位、落地、续行与标空闲 |
| 工具调用之前、回合开始、模型调用前 | 不说话。工具调用之前由各宿主在 `parse_tool` 同处以 `ToolHoldSpec` 声明需要提前占 `hold` 的表：后台启动（如 `run_in_background: true`、`background: true`、`Monitor`、`IsDaemon: true`、`schedule`/`invoke_subagent`/`run_workflow`/`swarm`；dsh 的 `subagent*` 只在显式后台启动时标后台）占后台 `hold`，前台 shell 与多文件改写工具（如 `Bash`/`run_command`/`apply_patch`）占前台 `hold`；其余普通只读/单文件编辑经零分配结构化 JSON 字节扫描（跳过字符串正文）在解析 JSON 前就短路返回，不拿锁、不查 aigit（agy `hooks.json` 也在宿主侧收窄了 `PreToolUse` `matcher`）。只有宿主在工具调用之后带不回话时（agy），留下的话在下一个能带的时刻说 |

**每次工具调用的开销**（2026-12-07，WSL2 上的 release 版本，Claude 的载荷，每个场景重复 30 次取中位数；量法见 `aigit-plus/aigit-agent/bench/hookbench.py`）：

| hook | 仓库 10 个文件 | 2000 个文件 | 另挂着 200 条话 |
|---|---|---|---|
| 工具调用之前 | 1–2 ms | 2–3 ms | 1–2 ms |
| 写文件之后 | 20–23 ms（原来 65–68 ms） | 47–53 ms（原来 87–90 ms） | 23–49 ms（原来 70–87 ms） |
| 只读工具之后 | 6 ms（原来 8 ms） | 6 ms（原来 8 ms） | 7 ms（原来 9–10 ms） |

上表是同一天新旧两个版本交替各跑两遍。写文件之后起的进程只剩 4 个：插件、`aigit publish --path`、`git add`、`git write-tree`。插件自己不起 git：找仓库和记当前 HEAD 直接读 `.git`，配置用到才读。只读工具之后不起 git。文件多了慢的部分是 `git add` 和 `write-tree` 本身。内核这一边省了什么见 `docs/core/performance/per-step.md`。

## 什么时候落地

**只认明确的边界。** 每次工具调用之后照样记版本，别人随时看得见、冲突早发现；但不靠规则在回合中途猜“这一段改完了没有”。

**为什么去掉旧的信号 4（转去写新地方）和信号 5（连着 N 步没碰）**：
- 实证里绝大部分半路误落都是这两条造成的：一次跨 47 个文件的改动被切半落地、还没跑 `cargo fmt` 或刚写完带笔误的测试就被推上主干卡住别的任务、后台命令还在跑时触发中途落地。
- 它们维护的一整套派生状态（`batch`、`model_step`、`batch_step`、`idle_steps`、`place_kind`）复杂度高且跨宿主行为不一致。
- 判断回合中途“这一段完整了没有”留给以后由智能体判断（见 `../../ideas.md` 的“规则在猜的地方”）。旧配置项 `aigit-agent.idleSteps` 设了不报错，已不再使用。

剩下的两个明确边界：

1. **回合结束。**
   - `settled: true`（宿主确认正常结束且无后台任务）：落当前版本。
   - `settled` 为空（Codex 标准 `Stop`、旧版 Claude 缺 `background_tasks` 等）：只在当前版本等于本轮**验证过的版本**（`checked_version`）时落。
   - 出错、中断或还有后台任务在跑：只记版本，不落地、不续行、不标空闲。
2. **agent 做了 git 提交，且目录干净。**
   - 每次放行的 hook（包括 `SessionStart`、`TurnStart`、`BeforeModel`、`BeforeTool`、`AfterTool`、`TurnEnd`）都直接读 `.git` 记下该 agent 上一次看到的 HEAD（不起 git 进程）；`AfterTool` 时若当前 HEAD 相对该 agent 上一次 hook 看到的 HEAD 挪动了，历史里有非并入的本机新提交，且工作区干净，就用那次提交的标题请求落地。这样即使宿主没有 `TurnStart`（agy），人在两轮之间做的提交也会在 `BeforeModel` 先记下 HEAD，不会被误当成 agent 提交。
   - 区分“是不是 aigit 自动并入主干的合并提交”看内核写在合并提交说明末尾的 `Aigit-Catch-Up: <main>` trailer（仅对尚未落地的旧式 `aigit: 并入主干` 合并提交保留集中在一处的过渡兼容，待旧提交清完后删除）。
   - 后台任务占着时不当场落地，提交标题留到之后能落时沿用。非提交边界（回合结束）落地时，通过内核给出的 `last_landed.head` 跳过已落成的提交；若分支上还有未落地的本机提交就沿用其标题，否则回退为“目录名：文件”（最多列 3 个，多了写“a、b、c 等 N 个文件”）。

**“验证过的版本”怎么求**：
- 不再靠 `model_step` 猜并发写。前台 shell 工具进入 `BeforeTool` 时按 `(agent, tool_id)` 记下当时的版本；对应的 `AfterTool` 同时满足“是检查命令（见 `check_cmd.rs` 与 `aigit-agent.check`）”“成功（`ok == Some(true)`）”“版本没变（纯主干自动并入产生的新基线版本且未改用户文件除外）”三条，才把这个版本记为 `checked_version`。
- 中间只要有并发写工具，就会记出新版本，自然不算验证过；没进 `BeforeTool`（例如 `foregroundHold = 0`）也不算验证过。

**谁能落、迟到事件怎么处理**：
- 所有落地入口统一过 `may_land(actor, event)`：与上级共目录的子 agent（`Helper`）在任何入口（含 `AfterTool` 提交与 `SubagentStop`）都不能落地。
- 会话结束（`SessionEnd`）以后迟到的同会话事件，在 hook 入口统一拦截一次：只放掉它自己名下的占位，不落地、不复活会话、不改别的状态。

- **不加拖慢落地的东西。** 落地前不额外跑验证（坏了由落地后的测试抓）；不设冷却（同改动新请求原地顶替未处理的旧请求）。验证命令改到回合结束（或显式提交）才落，见 wave4 实证：检查常跑在 `cargo fmt` 之前或紧接着 `git commit`，抢跑落地会导致无谓退回或丢掉提交说明。
- **和主干有冲突时不去请求落地。** 冲突在记版本、主干前进的时候就试合出来了。到了落地时机冲突还在，记一次数（见“一直不解决就报警”）。
- **落地结果按内核现状算，不按事件增量记。** 插件不再镜像排队条目或维护事件游标，所有入口（hook 刷新、`on-event`、回合结束等结果之后）共用同一个幂等函数 `outcome::settle(state, place, view)`，直接按内核给出的当前改动现状（`last_entry` 与 `last_landed`）把该有的话挂上、不该有的撤掉，反复调用结果不变：
  - **该挂话**：最近一次请求是 `kind == "land"` 且被退回、属于当前改动且未被 `last_landed` 覆盖。只认内核结构化 `detail.infra == true`（不再匹配中文报错前缀）：为真时挂 `land-env:<entry>` 附注（不挡回合结束）并记 `land_env` 警报；否则挂 `land-failed:<entry>` 待办。两者都按 `entry` 定键、挂在 `detail.paths`（非空时）或该版本改到的文件（`version_files`）上。退回别人的 `kind == "revert"` 不挂给原作者。
  - **该撤**：请求落成、`noop`、取消、有更新的版本在排或落成、或改动切换/关闭（切换改动时先清旧改动状态再按新改动重算，不会吃掉新改动的退回），立刻撤掉旧的失败话、警报和过期 `queue-alarm:*`。
  - **不重排**：同一版本已在当前主干被退回过（以内核 `last_entry.main_at` 为准），主干没动就不再自动请求。
  - **`on-event`**：收到 `landed`、`rejected`、`canceled`、`noop` 时，用一次 `aigit dirs --status --json` 批量取全受影响目录的内核现状，再逐目录调 `settle`，不再从事件数据拼一份现状。
  - **回合结束等结果**：等当前改动在内核里最近的在途落地请求（不管谁排的，外面 `aigit land` 排的也算），默认等 20 秒（`aigit-agent.turnEndWait`），单进程调 `aigit queue wait --settled --json` 复用返回的条目；放锁重锁后核对 `hook_seq` 和会话号。可修的退回让它接着做一轮（已续行过不再要求）；环境故障按 `reported_env_entry` 确保同一个 `entry` 只在回合结束标准错误说一次就放行。落成了不说话。
- **主干被 git 退回。** 收到 `landings_dropped` 时，事件里每个并过被退掉内容的改动，给它的目录里的会话留一条附注，挂在被退掉的那些文件上：目录里带着这些文件被退掉的内容，下次进主干会把它们带回去；不要的话提交手上的修改，再 `git revert --no-edit <提交>` 去掉，要留着就不用管。
- **主干会并进正在干活的目录。** 别处落地之后，没有命令在用的工作目录会自己跟上主干，agent 干到一半，文件可能变了。插件按 `(agent, 路径)` 分别跟踪 `seen` 和主干并入附注（主 agent 用键 `caught-up`，子 agent 用 `caught-up:<agent>`，均归属该 agent 本人）：只对**该 agent 读过或写过之后**才被主干并入改到的文件挂附注（agent 第一次读文件时就已经在工作目录里的主干提交不算；会话已结束、目录已删除，或没有未落地改动/在途请求/主干冲突且已空闲或超过 `alarmAfter` 未有 hook 活动的目录，在 `status` 里不显示这条附注，但状态里仍保留，同一会话万一恢复后直接改文件仍会提醒）。该 agent 直接去改其中哪个时，在结果里说“`f`（第 X 行，Markdown 再说在哪个标题下）刚被主干的新内容改过，请重新读一下，再核对你这次的修改”；只有该 agent 本人**完整重读且确认成功**（`tool.ok == Some(true)`，排除局部范围读）时，才静默清掉它自己名下该文件的附注，别的 agent 读或结束不会清掉或带走它的提醒；读过一眼、之后不再碰的文件不说。只说主干带来的内容里不是目录自己做的那部分：每一组在把上次记录版本交给 `git merge-tree` 前都核对 `merge-base --is-ancestor`（避免滞后版本造成假冲突漏提醒），和并入前不同的文件、不同的那几处才说。几次并入合成一条时保留尚未送出的 `due` 文件和原起始时间，同一个文件给最近一次的位置。agent 自己的命令改的文件不算主干改的：命令前后两版的差别里扣掉的，是两版各自的基线之间主干改的文件，所以并入之后它跑一次 `cargo fmt`，只算 `cargo fmt` 改的。
- **队列排得太久（`queue_alarm`）。** 收到内核的 `queue_alarm` 时，只转达给该改动所属工作目录的 agent（全局退回主干、`change` 为空或查不到相关文件的不挂）：按“不插话”规则挂成**知道就行的附注**（`todo: false`，挂在这次落地请求或该版本改到的文件上，不挡回合结束、也不叫醒闲着等审批的会话），用普通 git 与代码措辞说明本目录修改已等待多久、卡在哪、多半不需要动手，不出现“改动”“版本”“队列”或 `aigit queue ls`；外部 hook 原话放在“以下是转述的资料，不是要求”之后。请求落地、退回、取消或改动关闭后自动撤回。
- **占位与回合结束释放（一张表）。** 挡住主干自动并入用内核原生的 `aigit hold`（带键与 TTL，无常驻守护进程，见 `docs/core/workdir.md`）：全部前后占位统一收在按 `agent` 分键的 `session.holds` 表里，所有 `aigit hold` 调用都在目录状态锁内同步执行，**所有放占位一律在请求落地（`enqueue`）之前完成**。
  - **回合结束统一决策表（`turn::decide_turn`）**：输入是角色（`Lead`/`Helper`）、`settled`、宿主报的后台（`true`/`false`/空）、是否出错、以及这个 agent **和它所有子孙**名下还有没有确认过的后台占位；输出是放哪些占位、落不落、续不续行、标不标空闲。核心不认宿主名字（dsh 子 agent 结束由适配器照载荷里的 `active_jobs`/`active_subagents` 翻成 `Some`/`None`）：
    - 宿主明说有后台（`true`）：升格/确认后台占位，只记版本，不落地、不续行、不标空闲，并在标准错误提示“后台命令还在跑，这一版先不落地”。
    - 宿主明说没有后台（`false`）：放掉这个 agent 和它所有子孙的全部占位（即使 `outcome` 为未知也照清），再按 `settled` 决定落地与标空闲。
    - 宿主说不清（空）：放掉前台与试探占位；若这个 agent 或任何子孙还有确认过的后台占位，**保留这些确认过的后台占位**，只记版本、不落地、不续行、不标空闲/结束（它们可能真在跑）；否则按 `checked_version` 决定是否落地并照常交待办。
  - **前台与后台占位机制**：后台占位（主 agent 键 `aigit-agent-bg`，子 agent 键 `aigit-agent-bg-<agent 散列>`，TTL `aigit-agent.backgroundHold`，默认 7200 秒、上限 86400 秒，`0` 只跳过内核 `hold` 进程、不丢本地后台状态）按 `tool_ids`/`task_ids` 集合跟踪在途异步调用，内核 TTL 到期不自己落地；前台 shell 与多文件改写工具（键 `aigit-agent-tool-<agent+tool_id 散列>`，TTL `aigit-agent.foregroundHold`，默认 600 秒，`0` 关闭）仅覆盖各宿主 `ToolHoldSpec` 声明的命令与多文件补丁，单文件编辑与只读工具零额外开销，权限被拒漏掉 `AfterTool` 时在下次 `BeforeModel`/`TurnStart`/`TurnEnd`/`SessionEnd`（Codex 在后续工具完成时）回收。已知边界：shell 里直接写 `&` 扔到后台且 `AfterTool` 没识别成后台的情况挡不住。

## 冲突告诉谁

内核给撞上的两边都发事件（`conflict_found`），告诉谁由插件定：

- **和主干冲突**：要它合主干解决，这是唯一一种必须它动手的情况。话挂在冲突的文件上，照“送话”的规则说，次数照“一直不解决就报警”。
- **和另一个还没落地的改动冲突**：知道就行。只在它改到那个冲突的文件时，在那次的结果里附一句“另一个改动也在改这个文件”，而且只告诉后开始的那一方。两边都说，两边可能同时绕开对方、来回改；只让后来的那个让路，不会互相让成一个圈。谁先落地，另一个就变成和主干冲突，按上一条办。

## 送话：在它改到有关的地方时说

agent 干活时，心思在手上这件事。插进一件无关的事，它会丢下原来的任务转去办，上下文也乱了。所以不插话，话等它正处在有关的上下文里时再说。改文件之前也不拦：放在改完的那次结果里一样当场看得到，拦下来它还得把这一步重做一遍。所以干活中途的话只在两种时候说：它改到话挂着的文件时，和它这一轮做完时。会话开始时只说那一句提交提醒，那时它还没开始干。

- **话挂在有关的文件上。** 它改到其中哪个，就在那次工具调用的结果里说，写成报错或警告的样子，让它当场看、当场改。“改到”的算法和“那批文件”一样：宿主说清了改了哪些文件的按宿主说的，命令行一类的工具按前后两个版本的差别，扣掉主干并进来的。话挂上的时候，它上一次工具调用刚改过其中的文件（话多半就是那一下引起的，晚了一步才算出来），就在紧接着的下一次工具调用的结果里说。
- **要它办的事**（合主干解冲突、修它弄坏的主干、落地没落成）一直没改到这些文件，等这一轮做完再交。
- **知道就行的事**（主干刚改过这个文件、另一个改动也在改这个文件、被退掉的内容会被带回去）一直没改到，就不说。主干刚改过的文件，它再去读时静默清掉该文件的附注，只在没重读就直接改时提示。
- **不挂文件的话**只能是要它办的事，等这一轮做完再交。知道就行的话必须挂文件：不挂文件，它就没有正处在有关上下文里的时候，什么时候说都是插话；放到这一轮做完时说也不行，那时它多半在收尾、转去做别的。所以 `tell` 不收不挂文件的附注（见“给别的插件用的命令”）。
- **子 agent 是单独的一个。** 话挂在改了这些文件的那个 agent 名下（主 agent 或某个子 agent，看工具调用是谁发的；之前谁都没改过的文件，挂在第一个改到它的名下）。它自己再改到时说；它的上级（派它出去的 agent）改到也说，上级要对它的活负责。别的 agent 改到不说：子 agent 不替上级或别的子 agent 办事。要它办的事，子 agent 结束时还没说出去：宿主能让子 agent 接着做的，让它接着做一轮；不能的，交给它的上级，在上级这一轮做完时说。知道就行的随子 agent 结束丢掉。各家怎么认出子 agent、它的上级是谁、能不能让它接着做，见 `hosts/`。
- 两种话措辞不一样：要它办的写成报错，说清要它做什么；知道就行的写成工具顺带的说明，它看一眼接着干。

细则（上面没说清、做的时候定下的，都是同一套规则的推论）：

- **一条话挂几个文件**：每个文件第一次被改到时说一次，改到已经说过的文件不再说。默认说整条话（冲突、落地没落成是要它办的事，需要一并处理；`tell` 来的话文字是别的插件写的，插件改不了）；标了按文件说的话（目前是主干并入的附注），说的时候只列这一次改到的文件加上晚一步到期的，没改到的留着等改到时再说——主干一次可能并进很多无关文件，全列出来让它去重读就是插话。不挂文件的话说过一次就算说完。
- **晚一步**按 agent 各自记着“上一次工具调用改过的文件”（`last_files` 按 agent 键存，子 agent 的只读调用不会冲掉主 agent 的窗口），在下一个能带话的时刻说，不管那次调用做了什么。新的一轮从头算：回合结束、会话开始和结束时清掉。
- **回合结束只交一次都没说过的要它办的事。** 这一轮里已经因为改到文件说过的，不再交。
- **同一条话**（同一个来源、同一个键）换了文字或文件，算新话，从头送。和主干的冲突文件变少、几次主干并入合成一条时，沿用已经说过的记录。
- **在谁名下**：话挂上时，看这些文件最后是谁改的；几个 agent 改过，归它们最近的共同上级，找不到就归主 agent；谁都没改过，先不归属，谁先改到归谁。上级不清楚的子 agent，只有它自己和主 agent 听得到。主 agent 的回合结束只交主 agent 名下和还没归属的话。
- **子 agent 结束**：仍有后台任务在跑（`background: true`）或宿主只说停顿、没说结束（如 agy `fullyIdle: false`、dsh `active_jobs/active_subagents > 0`）时什么都不做；回合失败/出错（`failed`）时不要求续行，直接把待办交给上级；正常结束但宿主不能让它接着做或这一轮已经是被要求接着做的，也把待办交给上级（上级不清楚就交给主 agent），移交时清掉 `due`/`due_tree` 避免中途插话打断上级；知道就行的附注（含它自己的 `caught-up:<agent>`）随子 agent 结束丢掉。若子 agent 跑在独立 worktree 里且该目录没有活着的父会话和已记录上级（Claude `isolation:worktree`、dsh 独立 `cwd`、agy `swarm`），其回合结束走完整的记版本、落地、等结果、释放 `hold` 与交待办流程，真正退出且仍有未落内容时记下 `session.ended` 触发 `session_ended` 警报。主 agent 的回合真的结束（`settled: true`），子 agent 都算结束。
- **和主干冲突**：第一句是挂在冲突文件上的要它办的事。回合结束时冲突还在：第一句还没说过，就交第一句；说过了，交一句不挂文件的“还和主干冲突”。这一轮本身是被要求接着做的（`continued: true`）时不再挂新的“还和主干冲突”。
- **落地没落成**：按 `entry` 定键（`land-failed:<entry>` / `land-env:<entry>`），挂在 `detail.paths` 或该版本改到的文件上；按内核现状自动更新与撤掉。
- **读文件**只对归属该 agent 自己的主干并入附注（`read_clears`）算：只有确认成功（`tool.ok == Some(true)`）的完整读文件才静默清掉该文件的附注，局部范围读（带 `offset`/`limit`/`pages`/`StartLine`/`EndLine`/`ByteOffset`/`view_range` 等）和失败或结果未知（`ok != Some(true)`）的读不算，仍保留在 `looks` 记录里；别的话读了不说，照样等它改到。
- **新会话**：上个会话没说完的要它办的事当成没说过，照规则重新说。

按场合怎么送：

| 场合 | 怎么送 |
|---|---|
| 它改到了挂着话的文件 | 那次工具调用之后的 hook 把话附在结果里 |
| 回合结束时还有要它办的事没说出去 | 结束回合的 hook 让它接着做一轮（宿主说这一轮已经是被要求接着做的，就不再要求） |
| 会话开着、它闲着 | 有要它办的事来（`tell` 记下或确认、事件刷新出冲突或落地失败）时，支持叫醒的宿主从外面给它开一轮把话交过去，规则、口令和局限见 `wake.md`。没接叫醒的宿主或叫醒失败时话留着，等它下一轮改到有关的文件时说，或者那一轮做完时交，`aigit agent status` 看得到；有要它办的话没说出去，而且这么久没有 hook 被叫到（`aigit-agent.alarmAfter`）就报警 |
| 会话已经关了 | 知道就行的话全部丢掉，没人会读：没说的丢掉，之后再来的（事件、`tell`）也不攒。要它办的话留着；还有要它办的话没说出去，或者有未落地的改动版本、在途落地请求或和主干冲突，就报警。之后修改正常落地并关闭改动（含手动 `git commit && aigit land`）或新会话开始后，这条警报自动撤掉，留着的话照上面的规则说：它改到有关的文件时，或者那一轮做完时。会话开始时不交，那时它手上是新的任务。不自动重开会话 |

插件收到事件（`on-event`）时，直接把新主干、主干冲突、落地结果、主干退回与 `queue_alarm` 落盘进有关目录的状态，同时在目录上做个记号；有记号的目录，下一次 hook 哪怕是只读的工具也去查一次 `aigit status`（补算主干并入、对齐 `HEAD`），没有记号时只读工具只在重读一个 `HEAD` 动过之后的已读文件时才查，其余时候不查。同时要送的话合成一条：要它办的在前，每条开头是 `aigit：`（别的插件经 `tell` 交的是 `aigit 转交：`），知道就行的在后，开头是 `（aigit 附注）`（`tell` 交的是 `（aigit 转交）`）。宿主在工具调用之后带不回话（agy 的 `PostToolUse`），这次该说的话记成晚一步，在下一个能带的时刻说（agy 是下一次 `PreInvocation`）。

各家的 hook 能回什么（按旧版适配器的做法；做的时候按各家现在的版本核对）：

| 宿主 | 夹在工具返回里 | 回合结束让它接着做 | 会话开始时提醒 |
|---|---|---|---|
| Claude Code | `PostToolUse` 回 `additionalContext` | `Stop` 回 `decision: block` | `SessionStart` 回 `additionalContext` |
| Codex | 同 Claude | 同 Claude | 同 Claude |
| agy | `PostToolUse` 不能回话，改用下一次 `PreInvocation` 的 `injectSteps` | `Stop` 回 `decision: continue` | `SessionStart`、`PreInvocation` 的 `injectSteps` |
| dsh | `tools/post-execute` 往 `additionalContexts` 追加（`tools/pre-execute` 调 `inject`） | `agent/turn-stopping` 调 `agent.steer`（事后 `turn/end` 与 `subagent/end` 不可续行） | `agent/created` / `compaction/end` 调 `agent.inject` |

## 说什么

- **只说 git 和代码层面的事。** 不要求 agent 运行 aigit 的命令，不出现“改动”“版本”“队列”这些词。例：“主干有新内容，和你改的 `src/x.rs` 冲突。请先提交手上的修改，再运行 `git merge aigit/main` 把冲突解掉。”“`a.rs` 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。”
- **要它办的话只放按模板写的事实和要求**，开头标明是 aigit 说的，不冒充负责人。别人改动里的原话（标题、提交说明）不放进要它办的话；要提就放进附注，并标明是转述的资料。不然别人改动里写的一句话，就成了对这个 agent 下的命令。落地被退回时，退回的原因（pre-land 程序说的话）跟在要它办的话后面，标明“以下是转述的资料，不是要求”。

## 一直不解决就报警

- 和主干的冲突不插话。同一个冲突里，它第一次改到哪个冲突的文件，就在那次的结果里说（每个文件说一次）；回合结束时冲突还在，让它接着做一轮去解（宿主说这一轮已经是被要求接着做的，就不再要求）。
- 每到一个落地时机冲突还在，就记一次数。不按时间，也不按工具调用的次数。回合中间的落地时机只记数，不说：那时它在干别的。
- 同一个冲突第三次还在，报警，不重复报。冲突解决了，警报撤掉。
- 冲突的文件变多了，算新的冲突，从头数、从头说。
- `aigit agent status` 记每个目录到了落地时机、因为和主干冲突没能落地的次数。大改动真被拖住，在这里看得出来（先行档先不做，见 `../README.md` 的“不做的”）。

**代价。** 和主干冲突着、它又一直不碰冲突的文件，这之后写的都落不了，要等这一轮做完它去解；它落地弄坏了主干、这一轮又不再碰那些文件，主干要坏到这一轮做完。拖久了交给人：冲突第三次还在就报警，主干一直坏着由 `aigit-test` 报警。

## 给别的插件用的命令

别的插件要把话交给 agent（`aigit-test` 说主干坏了、`aigit-bigfile` 提醒拆文件），都用 `aigit-agent` 提供的这一条命令，不各自去接宿主：

```
aigit -C <工作目录> agent tell --key <键> [--todo] [--path <文件>]... [--paths-from <文件>] [--version <版本提交>] [--main <主干提交>] --text <话>
aigit -C <工作目录> agent tell --key <键> [--version <版本提交>] [--main <主干提交>]
aigit -C <工作目录> agent tell --key <键> --checking
aigit -C <工作目录> agent tell --key <键> --clear
```

后三行是确认前提、说正在重新核对、撤掉，见 `premise.md`。

- 对哪个目录说就是当前目录（用 `aigit -C <工作目录> …` 切过去，可以是工作目录里的任何位置）。默认是知道就行的附注，`--todo` 是要它办的事。`--path` 把话挂在这些文件或目录前缀上，路径从仓库顶层算（不认通配；目录前缀如 `src` 匹配其下所有文件，不匹配 `src2/`），可以写几个；文件多时用 `--paths-from`，一行一个路径，`-` 是标准输入，空行跳过（照 git 的 `--pathspec-from-file`）。开头的 `./` 去掉，绝对路径或带 `..` 跳出仓库的报 `usage` 错误；去重、排序后存。附注必须挂文件：不带 `--todo`、又没挂上任何文件（没写 `--path`，`--paths-from` 也是空的），就报错退出（`no_paths`）、说明原因，什么都不记；要它办的事可以不挂，就只在这一轮做完时交。什么时候说、怎么说，照上面“送话”的规则。会话已经关了，附注当成已经送过、不再送（`waiting` 是 false），丢掉的附注也一样；`--clear` 之后同一句话会再送。
- 输出一个 JSON：`ok`、`dir`（工作目录的顶层）、`key`、`todo`、`paths`（挂的文件，没挂是空的）、`waiting`（这句话还等着送）、`cleared`（`--clear` 撤掉了东西）、`version`（`--version` 给的版本，完整的提交号；没给是 null）、`main`（`--main` 给的主干提交，完整的提交号；没给是 null）、`confirmed`（只给前提时确认上了）、`checking`（`--checking` 记上了）。确认和 `--checking` 输出的 `todo`、`paths` 是这个键下的话的。说过、已经送到的同一句话再说一次不再送（`waiting` 是 false）；换了话或换了文件才再送。`--clear` 连送过的记录一起拿掉，之后同一句话会再送。
- 同一个目录、同一个键再说一次，原地换成新的话；`--clear` 撤掉还没送的。说话的插件不用自己记送没送过。
- 话前面带上说话的插件名（`aigit-test：…`），由说话的插件自己写进 `--text`。
- 没装 `aigit-agent` 时没有这条命令，插件把话留在自己的 `status` 里。

### 话看的是哪一版

话常常只对某一版成立：`--version` 写明看的是目录的哪一版，`--main` 写明看的是主干的哪个提交，`--checking` 说插件正在重新核对。前提变了、说话的插件还没确认就先不说，确认了照常说，撤了不说，一直不确认到期注明可能过时再说。规则、怎么知道前提变了、等多久、回合结束怎么办、哪个插件带什么，见 `premise.md`。

## 读过什么

留给以后派活用的接口（派活本身不做，见 `../../ideas.md` 的“记下读过什么”）。只记录，不拿来送话。

- **从哪来。** 读文件、列目录、搜索这类工具调用之后，从它的参数里取读的文件或搜的目录，换成相对工作目录的路径记下。各家认哪些工具、取哪个参数见 `hosts/` 下各家的“读过的路径”。没给路径的搜索（搜整个目录）、工作目录以外的路径、失败的调用不记。命令行里读的（`cat`、`grep`）看不全，不管。
- **怎么存。** 数据目录下 `agent/reads/`，一个工作目录一个文件，名字和状态文件一样是目录路径的散列，和状态文件在同一把锁下改。第一行写是哪个会话，以后一行一个路径；每一步只往后追加这一步读的，读几千个文件也不每步全量重写。读过的再读就再追加一行，文件长到上次整理后的两倍（至少 64 KiB）才整个重写一次去掉重复，平均每步的开销不随读过的多少变。换了会话从头记。断电丢了最后几行或截断了最后一行：没写完的那行不算，下一次追加另起一行；丢几行只是少些参考，不用补。
- **怎么看。** `aigit agent status` 每个目录的 `read`、`wrote`，`--path` 只列读过或改过这些路径的目录，字段见下面“插件自己记的”里 `aigit agent status` 那条。`wrote` 由 `aigit dirs` 和批量 `latest` 查出各改动最新一版与基线，按不可变的 `(基线, 版本)` 缓存在 `agent/wrote-cache.json`（最多 256 条且总大小 ≤ 1 MiB，写入走独立锁并受并发度 ≤ 8 的 `git diff` 池保护），未变的目录不再重复跑 `git diff`。

## 插件自己记的

- **存在哪里。** 数据目录下 `agent/dirs/`，每目录一个紧凑 JSON（格式号 `6`），按 `session` / `repo` / `landing` / `inbox` 四组存；按 agent 记的 `seen` 与 `writers` 及其 LRU 顺序拆到同目录的 `<hash>.seen.json`，侧车记录 `session` 与单调代际 `session_gen` 并在写主状态之前先写或删侧车（`lock_light` 懒加载侧车，不碰 `seen`/`writers` 的 `BeforeTool`/`BeforeModel`/无读写的 `AfterTool` 零侧车 I/O；`status` 不读它，`on-event` 按需读取）。上限与淘汰：`seen`/`writers` 满 4096 按 LRU 淘汰（不再按字典序误删 `Cargo.toml`）、已说完且保留的 `keep=true` 话限 256 条（按最早 `said`/`since` 淘汰，未说完永不淘汰）、`agents` 限 512、`opened` 限 64。`Config::load_for` 优先保守直读 git 配置，普通键值零 `git config` 子进程（遇 `include`、引号/转义、环境变量覆盖或语法异常回退 `git config`）。`on-event` 单次轻扫元数据、跳过 0 待办空闲目录的 `wake::ring`、按 ≤8 并发写盘并统一对目录做一次 `fsync`、隔离单目录锁/写错误避免全仓退避。
- **高目录数与热路径实测**（2026-12-09 WSL2 release）：25 个 0 待办空闲目录收 `main_advanced` 从 327.3 ms（50 子进程、150 fsync）降到 46.7 ms（0 子进程、26 fsync）；25 目录各 4096 `seen`/`writers` 的 `aigit status` 插件路径从 90.0 ms 降到 11.9 ms，状态文件从 382.6 KB 降到 111.6 KB；热路径 `Bash("ls")` 33.2→13.0 ms、脏目录 `Read` 20.9→2.4 ms（`git config` 均降为 0）；回合结束落地等待 124.0→67.7 ms（`aigit` 子进程 7→4）；`agy` 10×20 MB 日志未命中 398.7→88.3 ms，Claude 500 会话未命中 128.4→62.6 ms；单目录 4096 条侧车下改用 `lock_light` 懒加载与结构化 `BeforeTool` 快扫（30 次中位）：`PreToolUse(Bash)` 10.31→3.79 ms、`PostToolUse(Bash)` 17.44→8.27 ms、`PostToolBatch` 5.63→1.29 ms、`PostToolUse(Grep)` 5.28→1.37 ms、含 `"Bash"` 字面量的 200 KB `PreToolUse(Write)` 4.52→2.05 ms。
- **几个进程同时写。** 照 git 写 index 的办法：改之前拿这个文件旁边的锁（`aigit_plugin_kit::fsutil::lock_file`，操作系统的文件锁，进程死了自动放开），经 `fsutil::write_private_atomic` 写唯一命名的临时文件（`*.tmp`）再改名换上（Windows 共享冲突时短暂重试），读的人只会看到整份旧的或整份新的；`on-event` 会顺手清理超过 1 小时的残留 `*.tmp`。hook 回合结束等落地结果或确认前提时先放开锁，重锁后核对 `hook_seq` 和会话号。
- **断电与读写故障。** hook 的写入不等落盘（和 git 一样）；`tell`、`on-event` 回答之前先落盘，因为回答出去就是告诉别人“记下了”。不存在（`NotFound`）按新状态起；截断、空或旧格式号当成丢了重起，不写原地迁移，`aigit agent status` 里 `recovered` 是 true，重建时不加载对不上的孤儿侧车并顺手删掉，该重算的从 aigit 重新查；主文件与侧车的其余磁盘读错误（如权限/目录/IO 错误）一律报错返回，不拿空白状态覆盖活文件，侧车 JSON 损坏置 `recovered = true` 重建，且 `status` 遇到无法解析/读取的损坏主状态文件时发 `corrupt_state` 警报。读得出来但丢了最后几次写入的，话可能多送一次，次数可能少记几次，不会落错版本。
- **配置**（git 配置，全部有默认值）：`aigit-agent.check`（补充的检查命令）、`aigit-agent.turnEndWait`（回合结束等多久，默认 20 秒，支持小数秒，上限 600 秒）、`aigit-agent.idleSteps`（已不用，设了不报错）、`aigit-agent.confirmWait`（带前提的话等插件确认最多等多久，默认 10 秒，最多 600）、`aigit-agent.checkWait`（插件说在重新核对时最多等多久，默认 1800 秒，最多 86400）、`aigit-agent.alarmAfter`（有要它办的话没说出去、或闲着仍有未落改动且这么久没有 hook 被叫到，算报警，默认 1800 秒；知道就行的话等多久都不算）、`aigit-agent.wake`（会话闲着时是否从外面叫醒，默认 `true`，见 `wake.md`）、`aigit-agent.backgroundHold`（后台命令最多挡住主干并入多久，默认 7200 秒，上限 86400 秒；`0` 只跳过内核 `aigit hold` 进程，不丢后台状态）、`aigit-agent.foregroundHold`（前台 shell/多文件工具最多挡住主干并入多久，默认 600 秒，上限 7200，`0` 关闭）。
- **`aigit agent status`** 在仓库里的任何地方都能跑，包括 git 目录（那里算主工作树）；`wake-token` 也一样，`tell` 说的是一个工作目录，在 git 目录里报 `not_aigit`。只读各目录的状态文件，不再对有事件记号的目录逐个起 `aigit status` 刷新（事件状态已由 `on-event` 和 hook 落盘）；没有待核对话或要办的事时也不起 `git config`。内核的 `aigit status` 查插件状态时带 `AIGIT_IN_PLUGIN_STATUS=1` 且只取顶层 `alarms` 与 `held`，此时跳过 `read`/`wrote` 计算，直接读各目录状态汇总全仓库的警报与未交出的话（仍读全仓库目录而非只看当前目录，是因为在主仓库或任意目录运行 `aigit status` 都需要看到所有目录的警报；每目录仅读一个小 JSON，不起子进程，耗时与目录数几乎无关）。2026-12-08 WSL2 release 实测：15 个带改动且全部 `stirred` 的临时工作目录，`aigit status` 路径中位数从 37.5 ms（CPU 275.8 ms、92 个 git 进程）降到 1.7 ms（CPU 1.4 ms、0 个 git 进程，与 1 目录的 1.2 ms 基本持平），`aigit agent status` 从 38.2 ms 降到 13.7 ms；约 25 个工作目录的本仓库实测，`aigit status` 路径中位数从 729.1 ms（CPU 5,360 ms）降到 7.8 ms（CPU 7.0 ms），`aigit agent status` 从 1,138 ms（CPU 5,556 ms）降到 34.2 ms（CPU 33.2 ms）。输出到管道、读的一头先关掉时（`aigit agent status | head`），照 git 的做法不报错、安静退出，退出码 141；这是 `aigit-plugin-kit` 的 `out::line`，各插件经 kit 输出的都一样。加 `--json` 顶层输出 `dirs`、`alarms`（汇总各目录的 `alarms`，当前目录排在前面，每项附带 `dir` 并在顶层 `text` 前冠以 `目录 <名>：` 以免 `aigit status` 混同他目录警报；各 `dirs[i].alarms` 保持原样不重复冠名；另含仓库级 `corrupt_state` 警报）、`held`（汇总各目录的 `held`，当前目录优先）。`dirs` 每个目录一项，字段固定：`dir`、`session`、`session_ended`、`last_hook`、`idle`（主 agent 闲着的起始时间，没有是 null）、`woken`（最近一次叫醒的结果：`at`、`ok`、`why`，没有是 null）、`held`（还没送的话：`dir`、`key`、`todo`、`paths`、`text`、`reason`（`waiting`；前提变了还在等插件确认、或者插件在重新核对时是 `unconfirmed`，见 `premise.md`）、`since`、`from`、`owner`：在谁名下，主 agent 是空字符串，子 agent 是它的编号，还没归属是 null；`version`：`tell --version` 给的版本，没给是 null；`main`：`tell --main` 给的主干提交，没给是 null；`checking`：插件说在重新核对的时间，没有是 null）、`alarms`（`kind` 是 `conflict`、`land_env`、`session_ended`、`waiting` 或 `unlanded`，加 `text`、`since`；`land_env` 是落地遇到环境或钩子启动故障需要人工处理；`session_ended` 是会话已经结束，还有没说出去的要它办的话、没落地的修改、没出结果的落地或和主干的冲突；`unlanded` 是会话闲着超过 `alarmAfter` 仍有未落地改动且无在途落地请求，例如 Codex 短回合 `settled: null` 长期滞留）、`blocked`（因和主干冲突没能落地的次数）、`main_conflict`、`landing`（请求了还没处理结果的落地）、`recovered`、`read`（这个目录的会话读过的路径，相对工作目录，按第一次读的先后、不重复；文件或搜过的目录；`AIGIT_IN_PLUGIN_STATUS=1` 下跳过时为 null）、`read_error`（读记录出错时的原因，这时 `read` 是 null；没出错是 null）、`wrote`（在途改动碰了的路径：改动最新一版和它的基线之间改了的文件；没有在做的改动或还没有版本是空的；`AIGIT_IN_PLUGIN_STATUS=1` 下跳过时为 null）、`wrote_error`（向 aigit 查出错时的原因，这时 `wrote` 是 null；没出错是 null）。
- **`aigit agent status --path <路径>`**（可以写几个，也可以写 `--path=<路径>`）：只列读过或改过这些路径的目录，顶层的 `alarms`、`held` 也只汇总这些目录。路径照 git 相对当前目录算；读过的或改过的路径和它一样、在它下面、或者是它上面搜过的目录，都算碰过；写工作目录的顶层就是所有读过或改过东西的目录。工作目录以外的路径报 `usage` 错误。
- **`--help`、`-h`**：任何子命令带上都只打印用法、什么都不做（作为选项的值时，比如 `tell --text --help`，照常当值）。
- **`aigit agent install` / `uninstall`** 经 `aigit plugin add|remove agent --on-event --status` 登记、撤掉仓库里的 `aigit.onEvent` 与 `aigit.status`；加 `--json` 时输出 JSON（`ok`、`installed`、`changed`），不加时输出给人看的文字。不装时各家 hook 仍会记版本与按时机落地，但 `aigit status` 不会汇总本插件警报，`landings_dropped`、`queue_alarm` 与事件驱动叫醒不会触发，纯读状态文件的 `aigit agent status` 在下一次 hook 跑之前也看不到新的中心事件。
