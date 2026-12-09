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
| 子 agent 结束 | 与上级共目录（或无主会话但同目录仍有其他活跃兄弟子 agent）时：只管理它自己名下的 `hold`，名下还有没说出去的要它办的事让它接着做一轮，或者交给它的上级（见“送话”）。在独立 worktree 里且目录没有活着的父会话、上级及其他活跃兄弟子 agent 时：走完整的 `publish`、落地、等结果、放 `hold`、交待办流程（含 dsh 已终止子会话的 `subagent/end`） |
| 工具调用之前、回合开始、模型调用前 | 不说话。工具调用之前由各宿主在 `parse_tool` 同处以 `ToolHoldSpec` 声明需要提前占 `hold` 的表：后台启动（如 `run_in_background: true`、`background: true`、`Monitor`、`IsDaemon: true`、`schedule`/`invoke_subagent`/`run_workflow`/`swarm`；dsh 的 `subagent*` 只在显式后台启动时标后台）占后台 `hold`，前台 shell 与多文件改写工具（如 `Bash`/`run_command`/`apply_patch`）占前台 `hold`；其余普通只读/单文件编辑经零分配结构化 JSON 字节扫描（跳过字符串正文）在解析 JSON 前就短路返回，不拿锁、不查 aigit（agy `hooks.json` 也在宿主侧收窄了 `PreToolUse` `matcher`）。只有宿主在工具调用之后带不回话时（agy），留下的话在下一个能带的时刻说 |

**每次工具调用的开销**（2026-12-07，WSL2 上的 release 版本，Claude 的载荷，每个场景重复 30 次取中位数；量法见 `aigit-plus/aigit-agent/bench/hookbench.py`）：

| hook | 仓库 10 个文件 | 2000 个文件 | 另挂着 200 条话 |
|---|---|---|---|
| 工具调用之前 | 1–2 ms | 2–3 ms | 1–2 ms |
| 写文件之后 | 20–23 ms（原来 65–68 ms） | 47–53 ms（原来 87–90 ms） | 23–49 ms（原来 70–87 ms） |
| 只读工具之后 | 6 ms（原来 8 ms） | 6 ms（原来 8 ms） | 7 ms（原来 9–10 ms） |

上表是同一天新旧两个版本交替各跑两遍。写文件之后起的进程只剩 4 个：插件、`aigit publish --path`、`git add`、`git write-tree`。插件自己不起 git：找仓库读 `.git`，HEAD 用 `publish` 回的 `head`，配置用到才读。只读工具之后不起 git（攒着文件、要数闲着的步数时读一次配置）。文件多了慢的部分是 `git add` 和 `write-tree` 本身。内核这一边省了什么见 `docs/core/performance/per-step.md`。

## 什么时候落地

落得越快越好：一个局部完整的交付就值得落一次。认五个信号，每个都落“信号那一刻的版本”，不落现在的目录。插件每次工具调用之后都记一个版本，内核按确切的版本落地（请求 `enqueue` 带 `version`），所以 agent 之后写了一半的东西不会被带进去。下面说的“那批文件”，指上次请求落地之后改过的文件（落地不到一秒，按请求算和按落成算差不多，插件不用等结果就能接着数）。宿主说清改了哪些文件的，按宿主说的算；命令行一类的工具，按它前后两个版本的差别算，扣掉这期间主干并进来的文件。

1. **回合真的结束了。** 宿主说这一轮正常完了，而且没有还在跑的后台任务（agy 要看 `fullyIdle`；Claude 要看 `background_tasks`）。只认 `settled: true`：宿主说不清（`settled` 为空）或者明说没完（`false`）都不算，靠另外四个信号。还有后台命令在跑（宿主说还有后台的活，或宿主没说清时 `hold` 还占着）时，回合结束只记版本（`publish`）、不请求落地，在 hook 标准错误写一句“后台命令还在跑，这一版先不落地”；等后台命令结束宿主再开一轮，那一轮结束时照常落地（`hold` 占满时长放开时也不自己落地）。回合因出错或上限停下（Claude 的 `StopFailure` 或 `Stop` 带 `error`/异常 `stop_reason`、agy 的 `Stop` 带 `error` 或异常 `terminationReason`、Codex 的 `Interrupt`/报错、dsh 报错/中断）时也只记版本、不落地、不续行。
2. **agent 做了 git 提交，目录是干净的。** 每次工具调用之后看 HEAD 有没有走到新的提交（首次工具调用若状态尚未记过 HEAD，回退比对基线 `base`；`git status --porcelain` 为空才算干净，被忽略的文件不算）。提交之后还有没提交的修改，这次跳过，等别的信号，不把没提交的半截落下去。**信号 2 同样服从“后台运行期间不落地”**：带 `git commit` 的后台命令当步不落，后台任务占着时前台显式 `git commit` 也不当场落，分支上未落地的提交标题留到之后能落时沿用。主干并进目录挪动的 HEAD 不算提交；但如果 `git commit` 正好赶上主干并入（无论并入在提交前还是提交后），只要新 HEAD 的历史里有这个目录自己做的、不是并入（含 `aigit: 并入主干` 合并提交）带来的新提交，仍照提交处理，落地说明用那次提交的标题。其余四个非提交信号落地时采用统一规则：若当前分支上已有尚未落地的本机提交（跳过 `aigit: 并入主干` 与已落地的 `landed_head`），直接沿用最新那条提交标题；没有未落地提交时，才回退为“目录名：文件”（落地请求带 `"files":3`，最多列 3 个，多了写“a、b、c 等 N 个文件”），不打断 agent 也不多跑一轮模型。
3. **验证通过了。** 认得出的构建、测试、类型检查命令都算（`cargo test`、`cargo check`、`cargo build`、`pytest`、`npm test`、`go test`、`tsc` 等，表和引号感知解析在 `aigit-plus/aigit-agent/src/core/check_cmd.rs`），配置 `aigit-agent.check` 可补充多行前缀。按词跳过 `cd x &&`、`env`、`VAR=值`、`timeout 秒数`；引号与转义内的 `;` 不拆段，末尾独立后台 `&`、以及含 `|` 或 `||` 的段不算；同一 `BeforeModel` 批次里与写文件并发执行的检查也不算已验证该版。前台检查成功且未改用户文件（主干刚自动并入目录产生的新基线版本仍算未改用户文件）时，只把该版记为 `checked_version`，不在工具刚结束时抢跑落地——避免在 `cargo fmt` 之前触发被 pre-land 退回，也不抢在 agent 紧接着的 `git commit -m "…"` 之前覆盖提交说明；到回合结束且未出错、无后台任务、宿主 `settled` 为未知（如 Codex、旧版 Claude）时，按 `check` 信号落这版已验证的版本。
4. **转去写新的地方了。** 开始往新目录写，或在代码与文档间切换时，落之前那一刻的版本；单次多文件工具调用必须所有非测试写入都落在新处才触发，同改旧批与新处不拆。测试文件（如 `tests`/`test`/`spec`/`specs` 等）不参与判断但随批次一起落，文档含 `.md`/`.markdown` 等后缀（见 `place_kind.rs`）。`TurnStart` 与 `BeforeModel`（agy `PreInvocation`、dsh `before-model`、Claude `PostToolBatch`；Codex 未登记 `PreModelRequest`，仅在 `TurnStart` 递增）均按 agent 各自递增 `model_step`：同一步内并发多文件修改不拆，下一步再换地方才触发；已确认后台任务占着 `hold` 期间暂停触发；失败且未记出新版本的写调用不计入。
5. **单文件兜底：连着 10 步没碰那批文件。** 一直在干活、只是没再碰它们，就落当前的版本（步数可配 `aigit-agent.idleSteps`）。已确认后台任务占着 `hold` 期间暂停触发；触发后（含内容已与主干一致的 `same_as_main` 空落地）一并清零闲步计数与待落批次。

- **不加拖慢落地的东西。** 落地前不额外跑验证（坏了由落地后的测试抓）；不设冷却（同改动新请求原地顶替未处理的旧请求）。验证命令改到回合结束（或显式提交）才落，是因为回放 wave4 真实 hook 日志（39 份，207 次通过的检查）显示：15.5% 的检查跑在 `cargo fmt` 之前、28.5% 紧接着就是 `git commit`，20.6% 的 `git commit` 被旧信号 3 抢跑报 `nothing to commit`，68.3% 的主干提交因此变成低信息量的 `目录：文件`。
- **和主干有冲突时不去请求落地。** 冲突在记版本、主干前进的时候就试合出来了，落地本身几乎碰不上冲突。到了落地时机冲突还在，反正合不上，记一次数（见“一直不解决就报警”）。
- **回合结束时等结果。** 等二十秒左右（`aigit-agent.turnEndWait`，秒），单进程调用 `aigit queue wait --settled --json` 并直接复用返回的排队记录（`same_as_main` 缓存 `main_tree` 省掉重复 `git rev-parse`）；放锁等待后重新加锁时按单调递增的 `hook_seq` 和当前会话号核对新鲜度。可修的退回让它接着做一轮（已续行过不再要求）；环境或钩子启动故障（含内核结构化 `detail.infra == true`）只记 `land_env` 警报、标准错误说一次就放行回合结束。退回后把完整请求文件合回 `batch`，但内核 `detail.paths` 非空时把 `land-failed`/`land_env` 精准挂在出错文件上；同一 `(version, main)` 不自动重排。同一改动有更新的版本落地、`noop`/`same_as_main` 或 `status.landed` 显示已落成时，立即清掉旧版的 `land-failed`/`land_env`（agy 在 `PreInvocation` 吐出延迟的拒落提醒前也会先核对中心状态）。这一轮早些时候请求过、还没出结果的落地，只要本轮正常结束同样等它。落成了不说话。
- **回合中间的落地不等。** 结果从事件回来（`on-event`、`timing::results` 与状态恢复共用同一套 `outcome::apply_entry_outcome`，即使 `requests` 丢了条目也能从事件版本补齐 `land-failed` / `land_env`）：落成了不说；可修的退回是要它办的事，挂在 `detail.paths`（非空时）或那批文件上，照“送话”的规则说；环境故障记 `land_env` 警报并在对应文件上留一条不挡回合结束的附注。
- **主干被 git 退回。** 收到 `landings_dropped` 时，事件里每个并过被退掉内容的改动，给它的目录里的会话留一条附注，挂在被退掉的那些文件上：目录里带着这些文件被退掉的内容，下次进主干会把它们带回去；不要的话提交手上的修改，再 `git revert --no-edit <提交>` 去掉，要留着就不用管。
- **主干会并进正在干活的目录。** 别处落地之后，没有命令在用的工作目录会自己跟上主干，agent 干到一半，文件可能变了。插件按 `(agent, 路径)` 分别跟踪 `seen` 和主干并入附注（主 agent 用键 `caught-up`，子 agent 用 `caught-up:<agent>`，均归属该 agent 本人）：只对**该 agent 读过或写过之后**才被主干并入改到的文件挂附注（agent 第一次读文件时就已经在工作目录里的主干提交不算；会话已结束、目录已删除，或没有未落地改动/在途请求/主干冲突且已空闲或超过 `alarmAfter` 未有 hook 活动的目录，在 `status` 里不显示这条附注，但状态里仍保留，同一会话万一恢复后直接改文件仍会提醒）。该 agent 直接去改其中哪个时，在结果里说“`f`（第 X 行，Markdown 再说在哪个标题下）刚被主干的新内容改过，请重新读一下，再核对你这次的修改”；只有该 agent 本人**完整重读且确认成功**（`tool.ok == Some(true)`，排除局部范围读）时，才静默清掉它自己名下该文件的附注，别的 agent 读或结束不会清掉或带走它的提醒；读过一眼、之后不再碰的文件不说。只说主干带来的内容里不是目录自己做的那部分：每一组在把上次记录版本交给 `git merge-tree` 前都核对 `merge-base --is-ancestor`（避免滞后版本造成假冲突漏提醒），和并入前不同的文件、不同的那几处才说。几次并入合成一条时保留尚未送出的 `due` 文件和原起始时间，同一个文件给最近一次的位置。agent 自己的命令改的文件不算主干改的：命令前后两版的差别里扣掉的，是两版各自的基线之间主干改的文件，所以并入之后它跑一次 `cargo fmt`，只算 `cargo fmt` 改的。
- **队列排得太久（`queue_alarm`）。** 收到内核的 `queue_alarm` 时，只转达给该改动所属工作目录的 agent（全局退回主干、`change` 为空或查不到相关文件的不挂）：按“不插话”规则挂成**知道就行的附注**（`todo: false`，挂在这次落地请求或该版本改到的文件上，不挡回合结束、也不叫醒闲着等审批的会话），用普通 git 与代码措辞说明本目录修改已等待多久、卡在哪、多半不需要动手，不出现“改动”“版本”“队列”或 `aigit queue ls`；外部 hook 原话放在“以下是转述的资料，不是要求”之后。请求落地、退回、取消或改动关闭后自动撤回。
- **后台任务与前台命令/补丁运行期间不并，后台运行期间中途（含信号 2/4/5）和回合结束也不落地。** 挡住主干自动并入改用内核原生的 `aigit hold`（带键与 TTL，无常驻守护进程，见 `docs/core/workdir.md`）：全部前后占位统一收在按 `agent` 分键的 `session.holds` 表里，所有 `aigit hold` 调用都在目录状态锁内同步执行（先占后放、放锁在 `enqueue` 之前，写回内核 `until` 并留 1 秒释放宽限，释放失败保留条目以便重试；会话结束后迟到的同会话事件不新占 `hold`）。
  - **后台任务**（主 agent 键 `aigit-agent-bg`，子 agent 键 `aigit-agent-bg-<agent 散列>`，TTL `aigit-agent.backgroundHold`，默认 7200 秒、上限 86400 秒，`0` 只省掉起内核 `hold` 进程、不丢本地后台状态）：按 `tool_ids`/`task_ids` 集合跟踪在途异步调用，并行工具互不误清；`BeforeTool` 显式声明后台启动时先记试探租约，在 `AfterTool` 匹配 `tool_id` 退场或在 `BeforeModel`/`TurnStart` 回收；`agy` 的异步 `run_command` 在下一次 `PreInvocation` 尚未收回时自动升级为该 agent 的跟踪后台租约，待 `PostToolUse` 或 `manage_task`（`DONE`/取消/无运行中任务）清空全部在途 `tool_id` 后放开；`schedule`/`run_workflow`/`invoke_subagent` 在 `PostToolUse` 按结果判断是否已结束，dsh `subagent*` 只在显式后台启动时标后台。内核 TTL 到期仅放开内核 `hold`，本地后台态保持活跃直到任务结束或回合确认无后台。回合结束由统一 `TurnDisposition` 分流：`background: true` 只 `publish` 不落地、不续行、不标空闲，并提示“后台命令还在跑，这一版先不落地”；`background: null`（如 Codex）且本地有活跃后台时提示后立刻放开后台 `hold`，仍照常交出待办并标 `IdleState::Unconfirmed`；`background: false` 时释放并照常落地；子 agent 结束只放自己名下的键。
  - **前台 shell 与多文件改写工具**（键 `aigit-agent-tool-<agent+tool_id 散列>` 或按 agent 区分的 `aigit-agent-tool`，TTL `aigit-agent.foregroundHold`，默认 600 秒，`0` 关闭）：范围限定在各宿主 `ToolHoldSpec` 里的 shell 命令与多文件补丁，避免正在跑的 `cargo test`/构建或多文件补丁被自动并入打断；单文件 `Edit`/`Write` 与只读工具不占，零额外开销。`AfterTool` 按 `(agent, tool_id)` 精确释放（主/子 agent 同短 id 互不碰撞）；权限被拒漏掉 `AfterTool` 时在下次 `BeforeModel`/`TurnStart`/`TurnEnd`/`SessionEnd` 兜底释放，不发 `BeforeModel` 的宿主（Codex）在后续工具完成时立即回收，主 agent 异常结束（`Interrupt`/`StopFailure`）一并清掉子 agent 残留前台占位。已知边界：shell 命令里直接写 `&` 扔到后台且 `AfterTool` 没识别成后台的情况挡不住。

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
- **落地没落成**：一个目录只有一条，挂在那次请求落地的那批文件上；之后落成了就撤掉。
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
- **断电与读写故障。** hook 的写入不等落盘（和 git 一样）；`tell`、`on-event` 回答之前先落盘，因为回答出去就是告诉别人“记下了”。不存在（`NotFound`）按新状态起；截断、空或旧格式号（`< 6`）当成丢了重起，不写原地迁移，`aigit agent status` 里 `recovered` 是 true，重建时不加载对不上的孤儿侧车并顺手删掉，该重算的从 aigit 重新查；主文件与侧车的其余磁盘读错误（如权限/目录/IO 错误）一律报错返回，不拿空白状态覆盖活文件，侧车 JSON 损坏置 `recovered = true` 重建，且 `status` 遇到无法解析/读取的损坏主状态文件时发 `corrupt_state` 警报。读得出来但丢了最后几次写入的，用版本序号认出来（见信号 4），话可能多送一次，次数可能少记几次，不会落错版本。
- **配置**（git 配置，全部有默认值）：`aigit-agent.check`（补充的检查命令）、`aigit-agent.turnEndWait`（回合结束等多久，默认 20 秒，支持小数秒，上限 600 秒）、`aigit-agent.idleSteps`（默认 10）、`aigit-agent.confirmWait`（带前提的话等插件确认最多等多久，默认 10 秒，最多 600）、`aigit-agent.checkWait`（插件说在重新核对时最多等多久，默认 1800 秒，最多 86400）、`aigit-agent.alarmAfter`（有要它办的话没说出去、或闲着仍有未落改动且这么久没有 hook 被叫到，算报警，默认 1800 秒；知道就行的话等多久都不算）、`aigit-agent.wake`（会话闲着时是否从外面叫醒，默认 `true`，见 `wake.md`）、`aigit-agent.backgroundHold`（后台命令最多挡住主干并入多久，默认 7200 秒，上限 86400 秒；`0` 只跳过内核 `aigit hold` 进程，不丢后台状态）、`aigit-agent.foregroundHold`（前台 shell/多文件工具最多挡住主干并入多久，默认 600 秒，上限 7200，`0` 关闭）。
- **`aigit agent status`** 在仓库里的任何地方都能跑，包括 git 目录（那里算主工作树）；`wake-token` 也一样，`tell` 说的是一个工作目录，在 git 目录里报 `not_aigit`。只读各目录的状态文件，不再对有事件记号的目录逐个起 `aigit status` 刷新（事件状态已由 `on-event` 和 hook 落盘）；没有待核对话或要办的事时也不起 `git config`。内核的 `aigit status` 查插件状态时带 `AIGIT_IN_PLUGIN_STATUS=1` 且只取顶层 `alarms` 与 `held`，此时跳过 `read`/`wrote` 计算，直接读各目录状态汇总全仓库的警报与未交出的话（仍读全仓库目录而非只看当前目录，是因为在主仓库或任意目录运行 `aigit status` 都需要看到所有目录的警报；每目录仅读一个小 JSON，不起子进程，耗时与目录数几乎无关）。2026-12-08 WSL2 release 实测：15 个带改动且全部 `stirred` 的临时工作目录，`aigit status` 路径中位数从 37.5 ms（CPU 275.8 ms、92 个 git 进程）降到 1.7 ms（CPU 1.4 ms、0 个 git 进程，与 1 目录的 1.2 ms 基本持平），`aigit agent status` 从 38.2 ms 降到 13.7 ms；约 25 个工作目录的本仓库实测，`aigit status` 路径中位数从 729.1 ms（CPU 5,360 ms）降到 7.8 ms（CPU 7.0 ms），`aigit agent status` 从 1,138 ms（CPU 5,556 ms）降到 34.2 ms（CPU 33.2 ms）。输出到管道、读的一头先关掉时（`aigit agent status | head`），照 git 的做法不报错、安静退出，退出码 141；这是 `aigit-plugin-kit` 的 `out::line`，各插件经 kit 输出的都一样。加 `--json` 顶层输出 `dirs`、`alarms`（汇总各目录的 `alarms`，当前目录排在前面，每项附带 `dir` 并在顶层 `text` 前冠以 `目录 <名>：` 以免 `aigit status` 混同他目录警报；各 `dirs[i].alarms` 保持原样不重复冠名；另含仓库级 `corrupt_state` 警报）、`held`（汇总各目录的 `held`，当前目录优先）。`dirs` 每个目录一项，字段固定：`dir`、`session`、`session_ended`、`last_hook`、`idle`（主 agent 闲着的起始时间，没有是 null）、`woken`（最近一次叫醒的结果：`at`、`ok`、`why`，没有是 null）、`held`（还没送的话：`dir`、`key`、`todo`、`paths`、`text`、`reason`（`waiting`；前提变了还在等插件确认、或者插件在重新核对时是 `unconfirmed`，见 `premise.md`）、`since`、`from`、`owner`：在谁名下，主 agent 是空字符串，子 agent 是它的编号，还没归属是 null；`version`：`tell --version` 给的版本，没给是 null；`main`：`tell --main` 给的主干提交，没给是 null；`checking`：插件说在重新核对的时间，没有是 null）、`alarms`（`kind` 是 `conflict`、`land_env`、`session_ended`、`waiting` 或 `unlanded`，加 `text`、`since`；`land_env` 是落地遇到环境或钩子启动故障需要人工处理；`session_ended` 是会话已经结束，还有没说出去的要它办的话、没落地的修改、没出结果的落地或和主干的冲突；`unlanded` 是会话闲着超过 `alarmAfter` 仍有未落地改动且无在途落地请求，例如 Codex 短回合 `settled: null` 长期滞留）、`blocked`（因和主干冲突没能落地的次数）、`main_conflict`、`landing`（请求了还没处理结果的落地）、`recovered`、`read`（这个目录的会话读过的路径，相对工作目录，按第一次读的先后、不重复；文件或搜过的目录；`AIGIT_IN_PLUGIN_STATUS=1` 下跳过时为 null）、`read_error`（读记录出错时的原因，这时 `read` 是 null；没出错是 null）、`wrote`（在途改动碰了的路径：改动最新一版和它的基线之间改了的文件；没有在做的改动或还没有版本是空的；`AIGIT_IN_PLUGIN_STATUS=1` 下跳过时为 null）、`wrote_error`（向 aigit 查出错时的原因，这时 `wrote` 是 null；没出错是 null）。
- **`aigit agent status --path <路径>`**（可以写几个，也可以写 `--path=<路径>`）：只列读过或改过这些路径的目录，顶层的 `alarms`、`held` 也只汇总这些目录。路径照 git 相对当前目录算；读过的或改过的路径和它一样、在它下面、或者是它上面搜过的目录，都算碰过；写工作目录的顶层就是所有读过或改过东西的目录。工作目录以外的路径报 `usage` 错误。
- **`--help`、`-h`**：任何子命令带上都只打印用法、什么都不做（作为选项的值时，比如 `tell --text --help`，照常当值）。
- **`aigit agent install` / `uninstall`** 经 `aigit plugin add|remove agent --on-event --status` 登记、撤掉仓库里的 `aigit.onEvent` 与 `aigit.status`；加 `--json` 时输出 JSON（`ok`、`installed`、`changed`），不加时输出给人看的文字。不装时各家 hook 仍会记版本与按时机落地，但 `aigit status` 不会汇总本插件警报，`landings_dropped`、`queue_alarm` 与事件驱动叫醒不会触发，纯读状态文件的 `aigit agent status` 在下一次 hook 跑之前也看不到新的中心事件。
