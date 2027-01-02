# 什么时候记版本、占目录、落地

2027-01-02 · e1c43c14 · [拆分进度](scheduling-split.md) · [调度方案](scheduling.md) · [插件接口](../plan-agent/interface.md)

Go 程序 `aigit-autoland agent-serve` 由新底座按仓库长开。第 7 步才切换。这里只在临时中心登记。

## 听什么

- 工具获准才看 `tool.start`。命令、多文件写入先占目录，记下检查前的版本和提交。读和普通单文件编辑不用另起进程占目录。工具结束时，知道路径就只记这些路径，明确没写就跳过，不知道就核对整个目录。失败也按实际文件记。迟到的事件只留在底座。
- `task.start/end` 和 `actor.start/end` 按会话、调用、任务和子 agent 编号接续占位。工具转后台时先保留占位。回合结束还报有后台工作，同样保留。由底座补齐没报的结束，不从安静了多久猜任务做完。
- 提交、同一版本检查通过、回合结束是落地机会。按本卡要求，同目录还有后台任务、子 agent 或并行写入时暂存机会，最后一方结束再核对。回合结束全量记一次，包括工具漏报的文件。只向中心排核对过的确切版本，由命令行处理跟上主干，内核处理合并。
- 排队的结果听内核事件 `aigit.landed`、`noop`、`rejected`、`canceled` 和 `reverted`，由底座转来。底座要先[登记内核事件](../plan-agent/interface.md#内核事件)。
- 成功时无话。落地遇到同处冲突，到回合结束才交给后落地的会话，用底座 `say` 的稳定请求号去重。未落地的两份草稿相撞不提醒。

## 没落上时怎么说

规则由负责人 2027-01-02 定，见[调度方案](scheduling.md)。哪个原因归谁，按内核给的错误码查表，写在 [unlanded.go](../../aigit-plus/aigit-autoland/unlanded.go) 的 `remedies`。不认识的错误码给人看。

| 情况 | 怎么办 |
|---|---|
| 会自己好：排着队、主干刚动过、别的进程占着 | 不说。1 分钟后再核对，间隔翻倍，最长 1 小时。超过 `aigit.queueAlarm`（默认 30 分钟）还没好就转成警报。排队太久由中心自己报警 |
| 会话能处理：检查没过、落地前的检查没放行、目录里有没做完的合并、版本没接上、排队被取消 | 等它停下，几个原因合成一条，同样的原因只说一次。还没送出就落上了的，撤回 |
| 会话处理不了：磁盘满、落地前的检查程序自己坏了、不认识的错误 | 不告诉会话，`aigit status` 里出现警报，好了就消失 |
| 该告诉的会话已经找不到 | 转成警报 |

**落地被别人撤回。** 另一条，说一句事实，不叫醒。原会话下一轮开头看到，离开了就等它回来。它不在时，第一个碰到相关文件的别的会话收到一次中性提示，整个仓库只提示一次。自己撤的不说，被 `aigit-fix` 停放的由它说。谁撤的、谁写的都读提交里的记号，不看提示文字。

取舍由实现时定，未另请负责人确认：排队被取消也告诉会话一次，因为这一版不会再自动落。中性提示只给一个人，不按目录各给一次。

## 中断后

在公共 git 目录的 `aigit/autoland/` 保存各工作目录的占位、写入者、检查、待落版本和冲突交接信息。每次更新整份替换。进程被杀，底座重送没答的事件。按同一个键占放，按内容记版本；重发前核对目录、改动、版本、上次队列记录和主干，带 `expect.queue` 排队。已排、已落、已取消的不重排。状态读坏先尝试记文件，保留原件并报错。

要说的话先存下编号再交给底座，重发用同一个编号，不会说两遍。撤回记在 `aigit/autoland/reverted.json`，作者还没收下前一直留着。状态格式现在是 2，不读格式 1，遇到就报错并保留原件。

## 开工前计时

Mac arm64，已装 aigit 0.4.0 (0cbbb370)，临时中心、一个接入目录、改同一个已跟踪文件，隔离 HOME 和 Git 配置。Python 在写文件之后到子进程返回计时，先热身 5 次再取 30 次。单独 `publish --agent-on-change --path f --json` 中位 30.23 ms、P95 50.35 ms，旧 Claude PostToolUse Edit 中位 41.08 ms、P95 153.67 ms。此次单独记版本就超过 28 ms，先把新流程的单文件路径控制在一次 publish。


## 旧行为逐项对照

旧用例在 [aigit-agent/tests](../../aigit-plus/aigit-agent/tests/)，新用例在 [integration_test.go](../../aigit-plus/aigit-autoland/integration_test.go) 和 [rules_test.go](../../aigit-plus/aigit-autoland/rules_test.go)。表中按旧测试文件和行为归并。同一条规则在多个宿主上的重复样例留给底座做事件转换测试。

| 旧用例和行为 | 新验证或不搬的原因 |
|---|---|
| landing_turn_end、landing_signals 的单文件、读、命令、漏报、失败写、反复 Stop、无提交标题 | TestRecord 检查中心事件数、主干文件和标题。读不记，失败后有差异照记，轮末核全目录 |
| record_backfill 的补记、插件状态损坏 | TestBackfill、TestBrokenState。已有版本接着落，坏文件原样保留，先记版本再报错 |
| landing_commit 的提交、还有未提交文件、组合命令、无预告提交、自动跟上主干 | TestCommit 覆盖提交后继续改、多个标题和失败后提交。预告齐时比较 HEAD，缺预告只认拆出的 git commit。主干及合并提交不拿来作标题 |
| landing_merge_finalize 的多个本地提交和纯合并 | 用 git log 排除主干、基线和合并提交，首条作标题，其余进正文。TestCommit 核对两条说明。旧版解析宿主波次和格式化插件的分支不搬，底座负责事件顺序，排队前的检查由中心安排 |
| landing_check_failed、landing_check_kinds 的失败范围、跨会话保留、并发编辑、重跑、未知退出、混合命令、工作区和包 | TestChecks、TestCheckScope、TestCommit、TestBackgroundFailure。只认检查前后同一版。失败不能归到具体一类时不据此阻挡。提交可以单独触发 |
| 同上，缩小范围和本地分块检查 | TestReceipts、TestLocal。只按新回执实际跑到的范围判断，跳过、旧回执、别的目录或基线不能作通过凭据 |
| 继承的失败、编译诊断、失败后首次读文件提醒 | 归因归 aigit-test，附话归 aigit-notice。此处只使用可见的检查结果，见[分工](scheduling-split.md) |
| landing_external_hold 的外部定时占位、进程占位、手工落地 | TestWritersAndExternalHold。只推迟自动申请，进程占位由命令自身管理。手工落地仍直接走 CLI，TestConflict 用另一目录手工落地 |
| multiple_sessions、landing_session_switch 的多个写者、只读者、换会话、同名工具、取消和拒绝 | TestWritersAndExternalHold、TestChecks、TestQueueDecision。按会话和调用分开，认中心的改动、版本和队列状态。忽略文件、未跟踪文件、编辑又复原都由 publish 判断，不在插件里再算一次树 |
| holds、holds_edges 的命令执行前占位、结束释放、迟到不重占、跨目录补丁 | TestCommit、TestRecord、TestVisitor。只处理同一仓库，跨目录写入按绝对路径分组占放并记录，目标目录按自己的回合落地 |
| holds_task_isolation、holds_open_task、turn_holds 的转后台、多个任务、释放顺序和后台检查 | TestChildrenAndTasks、TestBackgroundFailure。覆盖 task.start 在 tool.end 前后、重启后逐个结束。占位沿用 foregroundHold 与 backgroundHold 的秒数、上限及 0 关闭语义。任务是否完成看事件，不用占位过期猜 |
| subagent_turn 的同目录和独立目录、子任务还有后台 | TestNoEarlyChildLanding、TestChildrenAndTasks。按事件的目录和 actor 分开。父回合已结束时等最后一个任务，父还在写时子结束不代替父收尾 |
| holds_codex_unpolled、holds_codex_replay、holds_replay、holds_command_dir 的宿主日志、目录提示、拒绝、任务编号、结束补报 | 新底座统一报告 dir、actor、call、task、inferred、late，插件不再读宿主日志或猜任务是否结束。只给不透明目录提示时无法转到另一个目录，继续按事件目录保护。没有发到本仓库的外部会话事件也无法据此占位 |
| holds、landing_turn_end、landing_commit 允许在自己的后台任务运行中落地 | 本卡明确要求后台和子 agent 在跑时不误落，改为先记版本，再等结束。TestChildrenAndTasks 同时检查主干和实际占位 |
| landing_outcomes/requests 的请求前、中心已接受、答复丢失、重复调用、取消、换版、已关闭 | TestHostRestart 在真实底座里分别于 publish 返回前、enqueue 送出前、中心处理完尚未回信时杀插件。TestQueueDecision 核对当前队列。旧版请求档案、按时间重试和轮询提醒不搬，重问时重查当前版本、已落记录和队列，排队带条件 |
| landing_outcomes/merge_rules 的同主干规则变化、noop、旧主干拒绝、冲突 | TestQueueDecision、TestConflict。冲突和 noop 允许重核，已取消不再排。同版同处冲突消息只交一次，换版按新事实处理 |
| landing_outcomes、landing_env_fault、turn_wait_lock 的旧拒绝、缺插件、等待和迟到答复 | 等待时核条目号、改动和版本。长开程序顺序处理，不搬旧宿主并发写同一状态文件的锁和过时报错清理。拒绝和环境错误的提醒见[没落上时怎么说](#没落上时怎么说)，由 notices_test.go 的 TestTellsDeniedLanding、TestTellsUnrecorded、TestAlarmsBrokenEnvironment、TestAlarmsBrokenCenter、TestQuietWhileQueued、TestStuckBecomesAlarm 核对 |
| core_turn、landing_signals、multiple_sessions 的整轮结束和冲突归属 | TestConflict、TestHostRestart。轮中不说，轮末一律用 say，底座在同一次停下里让它接着做，收件人取版本作者，缺失时取收尾会话。旧的提交提醒、草稿互撞、整文件覆盖拦截均按调度方案去掉 |
| landing_reverted、authors 的撤回、归因、叫醒及回执 | 停放归 aigit-fix，消息投递与回执归底座。普通撤回由 TestRevertedTellsAuthor、TestRevertedWhileAway、TestRevertedSilently、TestRevertedTogether 核对，两种先后都有 |
| turn_start、core_turns 的原话、回复、宿主重试、插件登记、日志和增量查询 | 底座负责记录和分发，插件仅消费事件。TestHostRestart 用真实 hook 验证登记和重问 |

## 通知的复测

四家共用 [notices_test.go](../../aigit-plus/aigit-agent-next/notices_test.go) 的场景，真实的 aigit、底座和两个插件，只有宿主是替身。[恢复测试](../../aigit-plus/aigit-agent-next/notices_recovery_test.go) 在收下、存好、交给宿主前后、宿主回答后各杀一次底座。写不进宿主时，要它动手的改从外面叫醒再说，看看就行的下一轮再说。新通知正在送时再交旧通知的成功和失败回执，核对新通知仍等自己的回执。

```sh
aigit run --full "四家通知" -- go test -count=1 -run 'TestNotices|TestKernelEvents' ./aigit-plus/aigit-agent-next
aigit run --full "通知插件" -- go test -count=1 -run 'TestTells|TestAlarms|TestReverted|TestQuietWhileQueued|TestStrayedIntoMainCheckout' ./aigit-plus/aigit-autoland ./aigit-plus/aigit-notice
AIGIT_LIVE=codex aigit run --full "临时会话" -- go test -count=1 -v -parallel 2 -run TestLiveNotices ./aigit-plus/aigit-agent-next
```

最后一条开真实会话，花额度，平时不跑。换成 `agy`、`dsh` 或 `claude` 可单跑一家。[实跑](../../aigit-plus/aigit-agent-next/notices_live_test.go)用临时仓库和临时 hook 配置，核对收件会话、底座的送达记录、宿主自己的会话记录和模型复述。Codex 和 dsh 用临时配置目录，agy 和 Claude 借用本机登录，在临时项目中指定 hook。Mac 上 dsh 用 `magpie-responses/codex/gpt-6.2-sol`，agy 用 `gemini-4-neon-low`。

2027-01-02 在 Linux 上用 Claude Code（haiku）跑，7 个场景都通过：

| 场景 | 会话实际看到 |
|---|---|
| 检查没过、落地前的检查没放行、没记下版本 | 停下时各收到一条，写着原因和怎么办，并照原样复述 |
| 落地环境出错 | 会话没收到任何话，警报里有 |
| 排队过久后被拒 | 排队时没说，被拒后在下一轮开头收到 |
| 被撤回，别人先碰文件 | 别人读文件时收到中性的一句，原作者回来时收到“你落地的……被撤回了” |
| 误写到主检出 | 附在那次写文件的结果里 |

外部叫醒另用持续接收输入的真实会话验证，见[四家实测](../plan-agent/hosts.md#四家怎样从外面送话)。

2027-01-02，任务卡 `65d1b955` 在 Mac 上逐家实跑。Claude 登录过期，Mac 复测用替身，表中 Claude 的真实会话依据是上面的 Linux 结果。每家另用替身验证作者仍在时别人不收、作者离开后两种顺序、再次碰文件不重复。

| 通知 | Claude Code | Codex | agy | dsh |
|---|---|---|---|---|
| 非冲突原因未落地 | 拒绝后轮末说 | 同左 | 同左 | 同左 |
| 没记下版本 | 轮末说 | 同左 | 同左 | 同左 |
| 落地环境出错 | 只报警 | 同左 | 同左 | 同左 |
| 排队过久 | 排队时安静，被拒后续开时说 | 同左 | 续开后停下时说 | 续开时说 |
| 检查没过阻止落地 | 认出失败 | 直接跑暂缓，排队认出失败 | 直接跑暂缓，排队认出失败 | 认出失败 |
| 普通撤回 | 别人读文件、作者回来各一次 | 别人用补丁写文件、作者回来各一次 | 别人读文件后调模型、作者回来各一次 | 别人读文件、作者回来各一次 |
| 误写主检出 | 随工具结果 | 随补丁结果 | 下一次调模型 | 随工具结果 |

对照用的 `make check` 退出 1。Mac 真实 Codex 和 agy 各跑两次。直接跑时没有结构化退出码，会话收到“检查结果未知”，用 `aigit run -- make check` 跑时收到“最近一次检查没过”。两次都核对主干未变。只认同一目录、会话、原命令和版本下这一次实际执行的结果。缩小范围只算实际跑到的部分，跳过、回执不全或重复执行不能证明通过。四家遇到落地前检查明确拒绝时都能拦住。Codex 的 Bash 不报读写路径，实测用 `apply_patch` 触发文件提示。agy 的工具结束不能附话，且自身不报会话结束，实跑由底座管理进程，退出时补记离开。

**接一家新宿主：** 在 `noticeHosts` 加上名字，在 `after` 里写它报工具结果的原文，再在 `liveHosts` 里写怎样开一轮、怎样接着原来的会话。场景和预期不用改。

## 复测

在仓库根运行 `aigit run -- go test -count=1 ./aigit-plus/aigit-autoland`。测试用临时 Git 仓库和独立的底座目录，注入杀进程的脚本用 sh，仅在 Unix 上跑。另在 Mac 用 DSH headless、临时加载新底座 bridge、模型 `magpie-responses/auto/gpt-6.2-sol` 开真实会话，写入 f。核对工具开始、结束、轮末、会话结束，以及 `refs/aigit/main:f` 为 `e1c43c14-live`。中心各有一次 version、enqueued、landed，含初始提交共两次提交。

同一台机器，预热和样本数同上。每轮按轮换顺序交替跑，完整入口包含启动 hook 到返回，未提前回话。每组核对 105 次改动、105 个版本，最后主干为最后写入的文件。数字为中位数 / P95，单位毫秒。

| 轮次 | 直接 publish | 旧 Claude Edit | 新底座 + 插件 Edit | 长开插件直接处理 Edit | 新底座 + 插件 Read |
|---|---:|---:|---:|---:|---:|
| 交替测量 | 27.36 / 32.19 | 31.27 / 42.84 | 32.64 / 38.35 | — | — |
| 分段测量 | 21.00 / 29.04 | — | 25.69 / 43.29 | 21.24 / 24.39 | 4.67 / 13.91 |
| 加入跨目录处理后 | 21.20 / 31.99 | 25.14 / 30.99 | 27.40 / 37.46 | — | — |

最后一轮中位数在 20–28 毫秒内，比旧入口多约 2.26 毫秒。各轮有波动，尚不能保证一直在目标内。分段看大头是一次 publish，插件处理含这次调用，两个中位数相差 0.24 毫秒。完整入口还要启动 hook、经底座收发事件，Read 是这段开销的参照。第 7 步切换前需在实际负载下复量。这里没有跑全仓、其他系统和旧版所有宿主日志回放。
