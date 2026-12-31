# 什么时候落地、落地结果与冲突

检查结果来自宿主提供的命令、执行状态和开始版本。后台命令等完成报告。主干测试的留存提醒与本目录的 `landing.check_failed` 分开保存，主干警报本身不会写入该集合。

## 原则：落地宁多勿少，提醒要少

能落就落，让主干尽早拿到改动。落错了靠落地前的检查（`pre-land`）、主干测试
（`aigit-test`）和撤回（`aigit revert`）来纠正，不为少出错推迟落地。时机只认看得见的事实，不猜改动做没做完。

落得多不能变成提醒多：落地成功本身不出声；落地被拒也不在干活中途插话，
只在 agent 自己的边界说。

## 多个主会话共享工作目录

写完文件立即按实际宿主和会话记版本。自动落地前统一检查同目录的其他主会话及其子任务。只读和问答不挡落地。另一方还在写、命令结果无法确定或仍有命令占位时先等，最后一个写入者结束回合时交整个目录。下面四个时机都受这条规则约束，包括 git 提交。显式运行 `aigit land` 照常。

文件只有一份，两个会话的测试和提交会互相影响。独立落地需要 `aigit connect`。检查拒绝按涉及路径找活跃写入者，自动交办同一件事只选一人。

## 四个落地时机与统一入口

所有时机只是触发，统一集中在 `core/landing/`，过 `may_land(actor, event)` 和同一个落地函数
（`landing::decide::land_version` → `land`），不按时机各写一套规则；外部调用方只上报观测到的事实与版本，不能直接改 `DirState::landing` 字段；
目录里有开着的后台任务时，按任务归属决定是否排队（见 [holds.md](holds.md)）。主 agent 和子 agent 都按同一套
规则落地（见 [subagents.md](subagents.md)）。`SessionEnd` 后迟到的同会话事件在入口统一拦截，
只放自身占位，不落地也不复活会话。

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
2. **每次回合结束**：当前 agent 的 `TurnEnd`
   落当前版本，不看 `TurnDisposition` 是否确认、是不是压缩停顿，也不看回合是否出错
   或被打断。宿主报的这些事实决定占位（有后台就留着后台占位）、标不标闲着、能不能续行
   （见 [holds.md](holds.md)）；先做完占位动作，自己的后台任务还开着也落，
   不管宿主说不说在等它；开着的是别的 agent 的任务时不落，它的活还没干完，等它自己的回合结束。
3. **检查命令通过**：shell 进入 `BeforeTool` 时按 `(agent, tool_id)` 记下当前版本（无未落改动时记空串作版本基线，防旧后台结果跨改动误判）；
   命令跑完的 `AfterTool`（转到后台的命令是宿主报它结束的那一次）同时满足前台可证实检查命令
   （内置列表与 `aigit-agent.check`）、执行成功（`ok == Some(true)`）且版本未变
   （纯主干自动并入导致的基线变化除外）时，记为 `checked_version` 并**当场请求落地**，
   不等回合结束；这时另有后台或并发任务还开着，就等最后一个结束的那次 hook 再落。
   检查失败会清掉 `checked_version`。能确定失败范围时，记入 `landing.check_failed`。
4. **主干推进后重排**：某一版在旧主干上被拒后，一旦主干前进（或本目录产生更新版本），
   下一个时机照常再交。

停手去读代码、转去写别处都不算时机。负责人 2026-12-30 去掉了“连续 10 步没改”和“转去改别处”，
配置 `aigit-agent.idleSteps` 一并去掉。两条都靠猜“上一块做完了”，前一条很可能落过半成品，后一条
6 次只猜对 3 次（[数据](../../plan-native/README.md)，“自动落地、暂存与排队”一行）。

- **按拒绝原因判断是否重交。** 同版同主干上的检查拒绝沿用原结论。合并冲突与空改动依赖合并规则，
  即使主干没动，下一个落地时机也由中心重新判断。当前仍有主干冲突时，先按冲突提示处理。
- **任务开着时只有提交和回合结束落地**：目录里有开着的后台任务或未闭合的并发命令时（`hold::has_open_task`），
  同一主会话内提交照落，回合结束按上面第 2 条落；命令可能一直不结束（比如开发服务器），等它就会漏落。
  其余时机不排队，后面还有机会。占位仍挡住主干并进工作目录（内核 `aigit hold` 让 `spread` 与
  `mirror::align` 跳过被占目录）；只有本目录上次落地的内容还没跟上、这次又要落时，才在一次
  `publish --release-hold <键>… --catch-up` 里让开占位、跟上主干，再按剩余时间占回去
  （`hold::publish_past_open_tasks`）。这一步会改到正在跑的命令看见的文件。提交被外部占位挡成 `Landing::Held` 时不算提交边界，不把未送待办翻到下一轮交。当前结束的工具或回合先放自身占位，再看是否仍有别的
  开着的任务。真正要请求落地时再读一次 `aigit hold --list --json`。外部定时占位也返回
  `Landing::Held`，放开后等下一次落地时机。进程占位和 [`aigit test exec` 的独立占位](holds.md#命令在哪个目录运行)只阻止主干自动并入工作目录，落地判断略过它们。自身占位沿用任务规则。
  上一笔本目录落地还没跟上时，若 `publish --catch-up` 返回 `busy` 且查到 `exec` 占位，回合结束先单独记版本，待释放后再补跟。
  显式 `aigit land` 照常运行。自动落地的标题沿用分支上未落地的本机提交标题，没有则写 `<目录名>：<文件清单>`。
- **检查失败按范围记，未清前不自动落**：检查命令沿用内置列表与 `aigit-agent.check`，
  匹配到哪个前缀就是哪一种检查（如 `cargo test`、`cargo clippy`、`pytest`），剥离行内
  环境变量赋值、`env`/`timeout`/`nice`/`time`/`command`/`exec` 包装与重定向，跳过引号与 `#`
  注释。同一有效版本上，前台简单命令或 `&&` 链全部成功（`ok == Some(true)`）时，链中**每一个**
  匹配到的检查范围（如 `cargo test && cargo clippy` 或互换顺序、`cd sub && cargo test && cargo clippy`）
  都已证实通过，逐一从 `landing.check_failed` 清掉（重复范围去重）；前序 `;`/换行语句里的检查不计入通过。
  整条命令失败（`ok == Some(false)`）时，只有最后一条语句的**全部段都归属同一种检查**
  （如单条 `cargo test`、`RUST_LOG=1 cargo test` 或 `cargo test -p a && cargo test -p b`，
  且前序语句未开启 `set -e`/`errexit`）才把该链的候选失败范围逐项记入 `landing.check_failed`
  （随目录状态持久保存，换会话不清零）；复合命令失败（如 `cargo test && cargo clippy`、
  `cargo fmt && cargo test`、`cd sub && cargo test`）仅知道整条失败、无法证实具体哪一段失败，
  此次清掉 `checked_version`、不触发检查通过落地，但不把未经证实的种类写入
  `landing.check_failed`（已证实的旧失败仍保留）。含管道（`|`）、逻辑或（`||`）、后台 `&`、
  分组／命令替换／条件语句（`(...)`、`{...}`、`` `...` ``、`!`、`if`/`for`/`while`/`case`）、
  heredoc（`<<`）、未闭合引号、未知命令或退出状态不明（`ok == None`）的调用均不作为可证实检查信号，
  既不清除也不新增 `check_failed`，保留回合结束与显式提交等其他时机。缺少 `BeforeTool` 版本快照或
  启动版本已被后续改动／切换改动覆盖的过期后台检查（不论成功或失败）均不改变新版的
  `check_failed` 与 `checked_version`。集合非空时，回合结束
  与其他范围检查通过等时机返回 `Landing::CheckFailed`、不排队，也不强行续行；
  没跑过检查的版本照常在各时机上落，agent 自己提交照常落。所有失败范围通过
  （复合链一次通过或分开重跑均有效）、后续成功落地、改动关闭或回到与主干一致时清零。
  挡住自动落地时，在该版本改动的文件上挂一次性核心附注（`check-failed`，`once: true, keep: true`），
  在 agent 首次读到或改到其中任意文件时送出一句“最近一次检查失败，这一版先不自动落，提交或检查通过后落”，
  同一件事只说一次。

## 哪次检查能消除失败

- `cargo test -p a` 失败后，`cargo test -p b` 成功只证明 b 通过。简单的 `-p`、`--package` 和 `--package=` 按包分别记录。`cargo test --workspace` 可覆盖同种裸命令和简单包检查，`check`、`build`、`clippy` 同理。裸命令可能只覆盖默认成员。带筛选、特性、工作目录、环境赋值、包装命令等上下文时要求范围指纹一致。`pytest -q`、`pytest --quiet` 视为普通 `pytest`。
- `aigit test exec -- …` 按里层能识别的检查判定。范围被[自动缩小](../test-narrow.md)时，按回执里实际跑的命令算，没跑测试就不算通过。Cargo 检查按包分别记，后来多测了几个包，也能解除先前那个包的失败。`aigit test local` 要核对[工作目录回执](../test-local.md)，逐块处理，同次运行中通过的块也能解除本块的失败。预览、未执行、结果重叠或过期均无法证明成功。
- 主动检查失败后，后台按原基线和同一检查范围核对。编译错误用[本机与远程诊断](../test-fast.md)。测试失败用 `aigit-test.report` 或测试块的 `report`，支持从工作目录根目录直接运行检查、使用 `aigit test exec` 或只运行一个块的 `aigit test local`。hook 只取检查开始后新写的 JUnit 报告（合计最多 5 MB），把失败用例的 `class`、`name` 和可用的 `file` 保存给后台。报告缺失、无失败、无法归到一次检查和同一个测试块，或同时有多个检查可能写报告时，沿用原来的失败结论。
- `aigit-test` 按 `class` 与 `name` 各自核对主干 `failures` 中状态为 `failing`、来源提交在原基线里的记录。缺少归因时，配置了 `rerun` 才在独立目录补跑并逐条找来源，每次最多补查 10 条，已查结果可复用。`flaky` 的用例继续挡住。见[逐条归因与重跑](../test-failures.md)。
- 后台用同一规则决定是否放开该范围。版本、改动或配置变了就保留原状态，测试对照结果还要核对所用的主干。放开时从 `check_failed` 和 `review` 移出该范围并撤掉对应提示，`checked_version` 仍由主动检查写入，其他范围按各自的检查结果处理。

  | 对照结果 | 处理 |
  | --- | --- |
  | 有错误对不上，或任一来源是当前改动或本目录 | 继续挡住 |
  | 每项都来自他人，主干仍有这些失败 | 放开，仍坏的范围记入 `landing.unverified` |
  | 主干已修复其中的失败 | 把原版本合到最新主干，编译重跑原命令，测试只重跑已修好的用例 |
  | 补测全通过 | 放开，仍被其他主干失败挡住的范围继续标“没验证” |
  | 需要的补测缺失或有一项未通过 | 继续挡住 |

- 记入 `landing.unverified` 的范围再改出新版本后仍保留，直到该范围主动检查通过、改动落地成功或改动关闭时清掉。请求落地时标题不变，标题后空一行写 `没验证：<范围>（主干 <短号> 的错挡住）`（多项用顿号隔开）；`aigit agent status` 在目录状态里列出 `unverified`。
- 放开最后一个失败范围且当前版本正是此前因 `CheckFailed` 跳过的 `skipped_version` 时，后台在同一把目录锁里按 `Ask::Timing` 补请求一次落地；遇到开着的任务或外部占位返回 `Held`，等下一次时机。

## 一次落地请求从发出到确认

`core/landing/decide.rs` 的 `land` 在统一入口判断是否要交。没有改动、树相同、已有生效落地、同版正在排、
人工取消和同主干同版的检查拒绝都省去新请求。占位、欠补跟和检查失败沿用上面的规则。
需要交时，`core/landing/request.rs` 在目录锁内按改动查目录号，把原请求写进
[`landing.pending`](state.md)，保存成功才发 `enqueue`。

| 收到的回答 | 处理 |
|---|---|
| `queued`、`waiting` | 确认中心已收下，清除未决记录。轮末只等当前版本的活动条目 |
| `landed`、`noop` | 当场收尾。外部直接落地的 `landed` 可以是 `entry: null` |
| `rejected`、`canceled` 或明确的命令拒绝 | 结束本次请求。当前版的队列拒绝按下节结算，命令错误见 `agent status` |
| 超时、断连、可能发生在写入后的故障、回答残缺或改动和版本对不上 | 保留原请求，按下节核实 |

### 请求结果不明

1. 用 `changes` 按完整改动号核对 `dir`、`latest`、`queue`、`last_landing` 和 `landings`。
   只认同一改动和确切版本的 `land`。条目号相同也可能已换版，上一轮主干上的旧拒绝也可能
   仍是最近一条。首次发送前若已出现同版本的合并冲突或 `noop` 旧记录，记为前序条目并继续
   交由中心按当下规则重判（不覆盖人工取消、在排条目或同主干检查拒绝）；对照发出前的条目号、
   版本与已落提交，确认中心已接收时按上表收尾。
2. 只有查清原目录仍接着该改动、发送时的最新版仍在、原请求没有送达且仍满足落地条件，
   才在这次 hook 重试一次。再次丢回执再查一次。重试原样使用保存的版本、
   `message` 和 `files`，不重新拍工作树。
3. 无法核实时保留原因。后续相关 hook 和落地事件按现状核对，允许落地的主 agent 在工具结束、
   最后一个任务结束或轮末可以再试。新版本到了落地时机可直接取代旧请求。目录换人、改动结束、
   目标已被替代、撤回或发现取消就停止。没有后续调用时没有定时重试。
4. 提交或轮末仍未确认时，每条请求在 stderr 诊断一次，带上目标版本。状态里列出原因，
   成功后自动撤掉。传输故障不挂待办、不叫醒也不续行。

请求带上最近所见的落地条目，见 [`expect.queue`](../../plugins/kernel-interface/writes.md)。
若核实后有人先排上又取消，或在同一条目上换版，中心会在持锁时拒绝旧条件。
插件重新查证当前结局。旧内核不认识此条件时会返回 `usage`，需要把命令行和 `aigit-agent` 一起升级。
`queue retry` 只重问已有的 `pending` 结论。

## 落地后说什么（`landing::settle`）

所有入口（hook 刷新、`on-event` 经单次 `aigit dirs --status --json` 批量取状态、
边界等待 `settle_waited` / `settle_boundary`）共用 `core/landing/outcome.rs` 里的同一个幂等函数
`landing::settle(state, place, view, SettleAt)`：

- **成功落地不出声**：落成或 `noop` 后自动撤掉旧失败话与过期 `queue-alarm:*`，
  不往工具结果或标准错误里放话；可在 `aigit agent status` 与 `aigit status` 查看现状。
- **被拒只在 agent 自己的两个边界说（`SettleAt::Boundary`）**：
  - 两个边界是：**提交工具调用**，和**回合结束**（含 `turnEndWait` 超时、会话已进入
    空闲后由 `on-event` 触发的延迟回合结束叫醒，见 [wake.md](wake.md)）。
  - 到了边界，直接从内核现状（`LandingView`）现算：这个改动的**最新版本**是否仍被
    `kind == "land"` 拒掉（只在被拒的版本仍是最新版本、未被 `last_landed` 覆盖，且
    合并冲突拒绝未在同次内核快照里证实主干冲突已清零时算数；已发更新版本、已落地、
    规则变化清掉冲突、或别人 `revert` 被拒均不算）。有就挂 `land-failed:<entry>`
    待办（挂在 `detail.paths` 或该版本改动的文件上），全文说一次。
  - **落地被拒在非边界不挂待办也不送话（`SettleAt::MidTurn`）**：包括中途时机（检查通过）、
    忙碌期间的 `on-event` 刷新及其他非边界 hook；这些时候被拒只在
    `aigit agent status`（`rejected` 字段与文字行）和 `aigit status` 里看得到，
    下一个时机版本变了就照常再交。状态里不另存触发来源，只看此刻是不是边界和内核现状。
- **落地被撤回**：CLI 给出按撤回提交从新到旧排的 `reverted` 和 `reverted_total`。插件在活动会话中挂为一次性文件提醒（`todo: true, once: true`），碰到被撤文件就说（不经 `last_files` 插话无关调用），后台任务挂着时（含提交被 `Landing::Held` 挡住）等回合结束再交，其余在提交或回合边界交付，空闲时叫醒；`SessionEnd` 及会话结束后挂为普通文件附注（`todo: false, once: true`），留到下个会话碰到被撤文件时说。消息给出原因、文件和 `git show <落地提交>`，本轮新撤回超出窗口时指引 `aigit status --all-reverted`。四个自动落地时机只在有尚未跟过的自身落地（`missed_landing`）时先经 `publish --catch-up` 补跟，主干上别的无关提交不挡落地；补跟受阻时挂 `publish-failed` 待办（措辞与撤回判断见 [delivery.md](delivery.md)），回合边界照常结算。
- **环境故障（`detail.infra == true`）照旧**：不挂阻塞待办；`land_env` 警报由内核现状
  现算，边界上按 `reported_env_entry` 每条只在 stderr 提示一次后放行。
- **回合结束等待**：活动条目经 `aigit queue wait --settled --json` 最多等 `turnEndWait`
  （默认 4 秒，整秒）；放锁等待前先放掉本轮该放的占位（见 [holds.md](holds.md)），
  在锁外单次读取 `aigit status --json` 后重锁按字段合并（保留并发 `tell` 与更新的主干冲突），
  再核对改动、版本、条目和生效落地，避免把等待期间已被新版覆盖的拒绝交给作者，也避免
  等待期间因同伴先落产生冲突后与后续 `on-event` 发出双重冲突指令。

## 主干并入与队列告警

- **主干自动并入（`caught_up`）**：按 `(agent, 路径)` 合并挂 `caught-up` 附注，休眠判断与
  `status` 顶层 `held` 过滤共用 `DirState::is_idle_without_work`，详见 [delivery.md](delivery.md)
  与 [state.md](state.md)。
- **队列告警（`queue_alarms`）**：不再订阅 `queue_alarm` 事件，改为在 hook 刷新时读取
  `aigit status --json` 的 `queue_alarms`，给所属工作目录挂不阻断的 `queue-alarm:<entry>`
  附注，用普通 git/代码措辞说明等待时长与瓶颈，条目结束后自动撤回。排队超时不再单独
  叫醒闲着的会话（会话下一次动时看到，`aigit status` 和网页照常显示）。

## 冲突告诉谁

- **和主干冲突**：挂 `main-conflict` 待办，全文送出一次即完成；
  回合结束冲突仍在且本轮未被续行时，挂不挂文件的 `main-conflict-again`。
  整文件覆写盖掉的主干内容仍不在时同样挂 `overwrote-again`，落地不等它处理（见 [delivery.md](delivery.md)）。
  每个落地时机仍冲突就记一次数，满 3 次经 `alarms::compute` 现算 `conflict` 警报。
- **和另一个未落地改动冲突**：挂知道就行的附注，只告诉后开始的那一方；经 `PerFile`
  按文件记录 `told`，同一个文件只说一次，新冒出来的重叠文件只说新的；先落地的另一方
  随后转为和主干冲突。
