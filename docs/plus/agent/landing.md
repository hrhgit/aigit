# 什么时候落地、落地结果与冲突

## 原则：落地宁多勿少，提醒要少

能落就落，让主干尽早拿到改动。落错了靠落地前的检查（`pre-land`）、主干测试
（`aigit-test`）和撤回（`aigit revert`）来纠正，不为少出错推迟落地或删掉落地时机。

落得多不能变成提醒多：落地成功本身不出声；落地被拒也不在干活中途插话，
只在 agent 自己的边界说。

## 六个落地时机与统一入口

所有时机只是触发，统一过 `may_land(actor, event)` 和同一个落地函数
（`hook_land.rs` 的 `land_version` → `timing::land`），不按时机各写一套规则；
目录里有开着的后台任务时，这个函数一律不排队（见 [holds.md](holds.md)）。`Helper`（同目录子 agent）
永不落地；`SessionEnd` 后迟到的同会话事件在入口统一拦截，只放自身占位，不落地也不复活会话。
独立工作目录里的子 agent 角色为 `Lead`，按同一套规则落地（见 [holds.md](holds.md)
与 [subagents.md](subagents.md)）。

1. **做了一次 git 提交或完成并入收尾**：每次放行的 hook 直接读 `.git` 记下该 agent 上次看到的
   HEAD（不起 git 进程），`BeforeTool` 同时按 `(agent, tool_id)` 记下命令开始时的 HEAD。
   前台调用或后台命令跑完补来的 `AfterTool` 时：
   - 若 HEAD 相对开始时（或上次所见）移到了本目录新的非合并提交上（且未被 `last_commit_head`
     处理过），即使工作区还有未提交的改动也当场用该提交标题请求落地；
   - 若 HEAD 移到了一个新的合并提交（如一次调用里完成 `aigit merge`、解冲突、`aigit sync`，
     或 `git merge` + `git commit`；排除纯后台自动并入），且它带着本目录尚未落地的自有提交，
     同样算落地边界当场落，标题沿用未落地自有提交的标题，不用合并提交的 `"Merge ..."` 或
     `"aigit: 并入主干 ..."` 标题。用 `Aigit-Catch-Up: <main>` trailer 与 `caught_up_from`
     区分纯后台自动并入。
2. **每次回合结束**：主 agent（或独立工作目录的 `Lead` 子 agent）的 `TurnEnd`
   落当前版本，不看 `TurnDisposition` 是否确认、是不是压缩停顿，也不看回合是否出错
   或被打断。宿主报的这些事实决定占位（有后台就留着后台占位）、标不标闲着、能不能续行
   （见 [holds.md](holds.md)）；先做完占位动作，仍有开着的后台任务就不落。
3. **检查命令通过**：shell 进入 `BeforeTool` 时按 `(agent, tool_id)` 记下当前版本；
   命令跑完的 `AfterTool`（转到后台的命令是宿主报它结束的那一次）同时满足检查命令
   （内置列表与 `aigit-agent.check`）、执行成功（`ok == Some(true)`）且版本未变
   （纯主干自动并入导致的基线变化除外）时，记为 `checked_version` 并**当场请求落地**，
   不等回合结束；这时另有后台或并发任务还开着，就等最后一个结束的那次 hook 再落。
   检查失败清掉 `checked_version` 并记下检查失败状态，不落。
4. **转去写新的地方（信号 4）**：写入与当前批次无关的新目录或新类别（代码／文档；
   测试文件不单独算新地方，同一次 `BeforeModel` 批次内的并行多文件编辑不拆开）时，
   当场落改新地方之前的那一版（`step.before`），把新地方的改动留在后面。
5. **连续 N 步没再碰写过的文件（信号 5）**：有尚未排队的改动时，连续
   `aigit-agent.idleSteps`（默认 `10`）步工具调用未改动文件，即落当前版本。
6. **主干推进后重排**：某一版在旧主干上被拒后，一旦主干前进（或本目录产生更新版本），
   下一个时机照常再交。

- **同一版本不重交**：某一版在当前主干被拒后，只要版本没变、主干也没动，
  以上全部时机都不再为它排队（`timing::land` 按内核 `last_entry.rejected_main()` 去重）。
- **任务开着不落地**：目录里有开着的后台任务或未闭合的并发命令时（`hold::has_open_task`），
  上述时机都不排队，占位同时挡住主干并进工作目录（内核 `aigit hold` 让 `spread` 与
  `mirror::align` 跳过被占目录）；当前结束的工具或回合先放自身占位，再看是否仍有别的
  开着的任务。自动落地的标题沿用分支上未落地的本机提交标题，没有则写 `<目录名>：<文件清单>`。
- **检查失败按种类记，未清前不自动落**：检查命令（沿用内置列表与 `aigit-agent.check`，
  匹配到哪个前缀就是哪一种检查，如 `cargo test`、`cargo clippy`、`pytest`；`&&` 串接时按
  最后决定退出码的检查段算）失败时，把这种检查记入状态集合 `landing.check_failed`
  （随目录状态持久保存，换会话不清零）。只有同一种检查通过才从集合里清掉这一种
  （不含已被新改动覆盖的旧后台检查）。集合非空时，回合结束、信号 4（换地方）、信号 5（连续只读）
  与信号 3（其他种类检查通过）等时机信号返回 `Landing::CheckFailed`、不排队，也不强行续行；
  没跑过检查的版本照常在时机信号上落，agent 自己提交（信号 1）照常落。所有失败种类通过、
  后续成功落地、改动关闭或回到与主干一致时清零。挡住自动落地时，在该版本改动的文件上挂一次性
  核心附注（`check-failed`，`once: true, keep: true`），在 agent 下一次改到这些文件时送出一句
  “最近一次检查失败，这一版先不自动落，提交或检查通过后落”，同一件事只说一次。
- **落地被撤回后原样内容不自动再落**：和上一条“检查失败先不自动落”是同一类例外。`on-event`
  收到本机目录的 `reverted` 事件时，在 `landing.reverted` 记下这次被撤的落地并立起
  `landing.revert_hold`（随目录状态持久保存，换会话不清零）。标记立着时，自动落地时机
  在 `timing::land` 返回 `Landing::Reverted`、不排队，也不另挂附注（由 `reverted:<落地提交>`
  待办说明）。标记在三种情况下放下：agent 得知撤回后在这个目录里写过文件（任意带写入的工具
  调用）；agent 自己提交（信号 1 照旧绕过拦截）；或者 `landing.reverted` 里记录全部撤掉
  （有了更新的还算数落地，或那些文件已和主干一样）。只拦 `aigit-agent` 自己的自动落地，
  不拦外部直接经内核请求重新排上的落地。

## 落地后说什么（`outcome::settle`）

所有入口（hook 刷新、`on-event` 经单次 `aigit dirs --status --json` 批量取状态、
边界等待）共用同一个幂等函数 `outcome::settle(state, place, view, SettleAt)`：

- **成功落地不出声**：落成或 `noop` 后自动撤掉旧失败话与过期 `queue-alarm:*`，
  不往工具结果或标准错误里放话；可在 `aigit agent status` 与 `aigit status` 查看现状。
- **被拒只在 agent 自己的两个边界说（`SettleAt::Boundary`）**：
  - 两个边界是：**提交工具调用**，和**回合结束**（含 `turnEndWait` 超时、会话已进入
    空闲后由 `on-event` 触发的延迟回合结束叫醒，见 [wake.md](wake.md)）。
  - 到了边界，直接从内核现状（`LandingView`）现算：这个改动的**最新版本**是否仍被
    `kind == "land"` 拒掉（只在被拒的版本仍是最新版本且未被 `last_landed` 覆盖时
    算数；已发更新版本、已落地、或别人 `revert` 被拒均不算）。有就挂 `land-failed:<entry>`
    待办（挂在 `detail.paths` 或该版本改动的文件上），全文说一次。
  - **非边界不挂待办也不送话（`SettleAt::MidTurn`）**：包括中途时机（检查通过、信号 4、
    信号 5）、忙碌期间的 `on-event` 刷新及其他非边界 hook；这些时候被拒只在
    `aigit agent status`（`rejected` 字段与文字行）和 `aigit status` 里看得到，
    下一个时机版本变了就照常再交。状态里不另存触发来源，只看此刻是不是边界和内核现状。
- **落地被撤回走同一条边界路径（`reverted::reconcile`）**：`on-event` 收到 `reverted`
  事件后用 `changes{ids, with:["dir"]}` 认出本机所属目录并记入 `landing.reverted`，所有
  目录照旧标成要刷新；到达边界（回合结束、提交工具调用、空闲叫醒；会话已结束时立即可挂）且
  目录已越过撤回提交后，挂 `reverted:<落地提交>` 待办（挂在被撤落地改到的文件上，送时现算
  标题、撤回说明与文件清单），只说一次。若目录又有了还算数的落地、或那些文件已与主干一致，
  自动撤掉待办并放下 `revert_hold`。
- **环境故障（`detail.infra == true`）照旧**：不挂阻塞待办；`land_env` 警报由内核现状
  现算，边界上按 `reported_env_entry` 每条只在 stderr 提示一次后放行。
- **回合结束等待**：经 `aigit queue wait --settled --json` 最多等 `turnEndWait`
  （默认 20 秒，整秒）；放锁等待前先放掉本轮该放的占位（见 [holds.md](holds.md)），
  重锁后核对 `hook_seq` 与会话号。

## 主干并入与队列告警

- **主干自动并入（`caught_up`）**：按 `(agent, 路径)` 合并挂 `caught-up` 附注，休眠判断与
  `status` 顶层 `held` 过滤共用 `DirState::is_idle_without_work`，详见 [delivery.md](delivery.md)
  与 [state.md](state.md)。
- **队列告警（`queue_alarms`）**：不再订阅 `queue_alarm` 事件，改为在 hook 刷新时读取
  `aigit status --json` 的 `queue_alarms`，给所属工作目录挂不阻断的 `queue-alarm:<entry>`
  附注，用普通 git/代码措辞说明等待时长与瓶颈，条目结束后自动撤回。排队超时不再单独
  叫醒闲着的会话（会话下一次动时看到，`aigit status` 和网页照常显示）。

## 冲突告诉谁

- **和主干冲突**：挂 `main-conflict` 待办（`keep = true`），全文送出一次即完成；
  回合结束冲突仍在且本轮未被续行时，挂不挂文件的 `main-conflict-again`。
  每个落地时机仍冲突就记一次数，满 3 次经 `alarms::compute` 现算 `conflict` 警报。
- **和另一个未落地改动冲突**：挂知道就行的附注，只告诉后开始的那一方；经 `PerFile`
  按文件记录 `told`，同一个文件只说一次，新冒出来的重叠文件只说新的；先落地的另一方
  随后转为和主干冲突。对方改动记着的目录就是本目录时（如被撤回重开的旧改动）不挂不说。
