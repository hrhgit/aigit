# 怎么做，怎么换

2027-01-02 · 第七步把 [Go 底座](../../aigit-plus/aigit-agent/) 接入默认安装。原 Rust 底座、两份宿主库和原示例已移除。真实机器由主持方安排[分批切换](../plus/agent/README.md#真实机器切换)。

## 先后

每一步都能单独验收。

| 步 | 做什么 | 做完的样子 |
|---|---|---|
| 1（已做完） | 服务、事件、条件、Claude 适配器、录样例和重放、每次一启的插件、崩溃恢复和崩溃记录 | 临时仓库里开一个真实 Claude 会话，事件齐全，附话、拦下、改写各成功一次。服务中途被杀，会话照常，后台查得到这次崩溃 |
| 2（已做完） | Codex、`agy`、`dsh` 适配器 | 四家过同一套测试，各跑一次真实会话。见[宿主实测](hosts.md#四家现在能做到什么) |
| 3（已做完） | 送话 | 插话、排队、挂在文件上、轮末、叫醒都走 `say`。见[送话](messages.md)、[七种通知实测](../plan-local/aigit-autoland.md#通知的复测)和[从外面送话](hosts.md#四家怎样从外面送话) |
| 4（已做完） | 脚本规则、长开的插件 | [scripts.md](scripts.md) 的规则例子照原文能跑，`why` 能说清每次结果的来由。另写了一个长开的 Go 插件和一个 shell 插件，在 [`examples/agent-plugins/`](../../examples/agent-plugins/)，只用公开接口。[速度](service.md#规则和长开的插件)已在 Linux 上量过 |
| 5（已做完） | 启动、续开、停下，查记录、模型、额度 | [会话和查询](interface.md#会话)四家过同一套测试。三家真实会话停下后同号续开，Claude Code 未登录。四家模型和额度已与旧版[逐项对照](hosts.md#启动和查询实测) |
| 6（已做完） | 流程、定时 | [审查例子](scripts.md#流程)在两个真实 Codex 会话上走完，审查中途重启服务，只有一次审查启动。见[第 6 步实测](#第-6-步实测) |
| 7（已换代码） | 换过去，删旧的 | [验收记录](#怎样算做完)，含未达标项 |

负责人 2026-12-31 定：第 1 步在有 Claude 登录的机器上做，做完就把另外三家的适配派出去。原先排在第 5 步，提前以后，各家的差异在送话和规则动工之前就看得清楚。

派出去的三家只各加一个适配器目录、样例和一行登记，照 `claude/` 的样子写。事件格式、宿主接口不够用时停下来提，由主持的一方改，不各自加。

## 第 6 步实测

2027-01-02 在 macOS 的临时仓库里跑 Codex CLI 0.180.0，两个会话只在这次启动时加载新 hook。作者用 `apply_patch` 新建 `api/add.go`，流程从这一轮的改动挑出这个文件，启动一次审查。审查者第一次调用工具时杀掉服务，下一次 hook 拉起服务，同一个审查者继续读文件并回复“通过”。核对了进程号、宿主启动记录、会话号和流程的三步结果。另一次在已经存好回复、脚本还没结束时重启，也只启动一次。

[flow_test.go](../../aigit-plus/aigit-agent/flow_test.go) 从文档读原脚本，用替身走完提意见、交回作者、再审通过的七步。每一步在调用前、调用后和存好结果后分别杀服务，逐例核对一次启动、两条送话和七份结果。另测命令发出后回执不明、脚本换版、并行等待、取消和排队。定时在选定到期时间、写出事件、记完结果后各杀一次，重发登记仍只得到一条事件。[周期测试](../../aigit-plus/aigit-agent/serve/timer_test.go) 另查跨过多个时刻后补哪次和下次的时间。

## 旧功能对应到哪

| 旧的 | 新的 |
|---|---|
| `steer`、`queue`、`note`、`tell`、`tell --next-tool`、自动叫醒 | `say` |
| `tell --version`、`--main`、`--checking` | 送之前问发送者，`check: true` |
| `tell --to-writers`、`--to-responsible` | 不提供。发送者用 `files` 查出人选，自己决定 |
| `turnStart`、`onWrite` 登记 | 登记 `turn.start`、`tool.start` |
| `sessions`、`turns`、`recent`、`models`、`quota`、`stop-reason`、`whoami`、`start`、`hosts` | 同名 |
| `status` 里读过和改过的文件 | `files` |
| 启动后中断、结束和贴标签 | `stop`、`stop --end`、`tag`，另有 `tasks` 查未结束的工具和任务 |
| `host queue`、`host steer`、`wake-token` | 收进适配器，不再公开 |
| `install`、`uninstall`、`settings`、`status` | 同名 |
| `context` | 不属于底座，另开任务 |

第 5 步的对应表由 `aigit-plus/aigit-agent/control_test.go` 覆盖。`TestControl` 和 `TestQueries` 每家跑一遍，前者用替身核对启动参数和进程，后者把各家通知送进真实服务。`TestSwitchInSameProcess` 分别检查换号和换号后的读取记录。`claude/reason_test.go`、`codex/models_test.go` 分别核对跨摘要和队列的额度报错、不同格式的模型列表。`codex/reason_test.go` 只认所查一轮的最终错误，`agy/reason_test.go` 核对会话号和报错时间范围。

不在新底座里的：记版本、占目录、落地、冲突和同伴提醒、文件来源提醒、`aigit who`、测试排队、编译错误比对。

## 换过去的条件

2027-01-02 负责人确认第 5、6 步与公共底座拆分并行。第 7 步（`d73f2069`）等流程和定时、自动落地、通知、修复以及公共底座汇合验收（`4066f414`）都完成再切换。[任务依赖](../plan-local/scheduling-split.md) · [通知规则](../plan-local/notice-rules.md)

`aigit-autoland` 接下记版本、占目录、检查结果和落地时机。`aigit-notice` 管来源、冲突等附注，`aigit-fix` 跟进修复，`aigit-run` 订阅 `tool.ask` 处理自动排队。`aigit-who` 根据 `autoland.recorded` 查 Git 对象写文件历史。派工模型清单和过期后续开派工会话分别由 `dispatch` 和 `card` 接手。

**[每种通知](../plan-local/notice-rules.md#新底座上每种通知归谁)也要先有去处。** 26 种逐条核对，还有标着“没人管”的就不删。2027-01-02 已没有“没人管”的，[七种共用通知](../plan-local/aigit-autoland.md#通知的复测)已在四家核对。旧底座 `tests/host_receipts.rs`、`host_receipts/delivery_gaps.rs` 和 `landing_reverted/authors.rs` 里的中断、离开再回来、写出失败，见新底座的 `TestNotices`、`TestNoticesSurvive`、`TestNoticesUnwritten` 和 `TestNoticesLateAck`。

宿主限制沿用[实测表](hosts.md)。Codex、agy 直接执行检查时缺退出码，现暂缓落地，按提示排队重跑后能识别实际成败。四家已用[真实会话验证空闲叫醒](hosts.md#四家怎样从外面送话)。Codex 的命令仍缺读写路径，agy 用下次调模型代替工具结果附话，自行启动时缺会话结束通知。

撤回时按落地记录中的作者和收件人分别生成提示。原作者离开后，其他人碰到相关文件只收到一次中性提示。原作者回来仍收到给自己的那条。两种先后顺序都要核对，并复跑 `no_prose_match`。[旧底座按提示文字判断收件场景的问题](../issues/2027-01-02-agent-revert-prose.md)

同机一次换完。安装程序已给底座[登记五种内核事件](interface.md#内核事件)，`setup --check` 核对是否齐全。

1. 用到旧命令的插件改成新操作。查到的有 `card`、`web`、`test`、`dispatch`、`message`、`crosscheck`，以及经共用库使用的 `bigfile`、`multi`、`server`、`park`、`issue`。先改 Go 和 Rust 两份共用库，再改各插件。
2. 四家的安装包换成新的 hook 命令。Codex 要重新信任一次。
3. 旧的待送消息不转换。换之前先让会话做完手上的一轮，还没送出的列给人看。核对任务和回执后，迁出有用的记录，删除已失效的通知和可重建的缓存。
4. 删除旧目录、旧 Claude 示例、两份 Rust 宿主共用库和对应文档。

## 怎样算做完

2027-01-02，卡 `d73f2069`，macOS Apple M2。测试目录均为临时仓库。默认包离线验收和速度由主持方复核。

| 验收项 | 证据 |
|---|---|
| 功能齐全 | [四家入口](../../aigit-plus/aigit-agent/switch_test.go) 的 `TestFreshSetup` 各从只有 Git 初始提交的目录连续安装两次，查五个插件状态和唯一的 `aigit-run.before.autoland=v1`。故意删掉 reverted 后能发现缺项，再登记。写文件后查 who、轮末原生回复及 delivered，最后从主干读回各家的不同正文。宿主通知使用样例替身。默认组合四项全部通过。另有安装库 45 项、升级重绑和失败重试等 8 项通过。 |
| 接口够用 | `TestRulesFromTheDocument`、`TestLongRunningExample`、`TestShellExample` 和 `TestExternalHost` 通过。第[五家](../../aigit-plus/aigit-agent/examples/demo-host/README.md)由配置接入，报告开工、接话和结束，核对原生 continue 和送达记录。 |
| 不认名字 | `TestNamesNoPlugin` 扫描生产代码，`TestWhoDependsOnWhom` 检查依赖。两项均通过。 |
| 经得起中断 | `TestKilledAtEveryStep`、`TestAckLeftInAFile`、`TestNoticesSurvive`（收下前后、回答前后、确认前后）、`TestNoticesUnwritten`、`TestNoticesLateAck`、`TestReviewFlow`、`TestTimerRestart` 均通过。`TestDaemonRestart` 从 .git 调 _tick 恢复服务，并核对卸载。结果不明的外部操作仍要核实，见[回执](messages.md)。 |
| 旧问题 | 下表逐项核对。撤回两种先后顺序在四家 `TestNotices` 中通过，`no_prose_match` 2 项通过。 |
| 速度 | [双机各 220 次](service.md#第-7-步复测)。Mac 单会话、200 KiB、十会话分别为 3.58、5.15、11.07 毫秒，Linux 为 5.21、9.07、37.93 毫秒。两机并发、Linux 单会话超标。Windows 待测。 |

### 汇合复测

2027-01-02，主持卡 `3df1e978`。Mac 隔离仓库实跑打包、离线安装、升级、退回和卸载。升级和退回用同批程序打两个版本号，检查程序的增减和入口切换。Windows amd64 的 Go 程序交叉编译通过。两台日用机器的旧队列另列私有清单，换装前要重新读取。

- [真实通知](../plan-local/aigit-autoland.md#通知的复测)和[空闲叫醒](hosts.md#四家怎样从外面送话)已在 Linux Claude 与 Mac 另外三家核对。四家各多一轮，核对了送达方式和第二轮实际回复。
- 全仓 Go 测试、vet、errcheck 和 exhaustive 通过。[取消命令的子进程回收](../issues/2027-01-02-run-cancel-child-visible.md)曾失败一次，整组复跑通过。Rust 按组复跑，命令行插件 143 项，任务卡 36 项、跨机事实 11 项、等待 8 项、派工 57 项、停放 48 项、测试调度 207 项、留底 7 项、网页 52 项、多机消息 18 项、大文件 54 项和交叉检查 105 项通过。
- 复测了命令改完文件后补开卡、子会话分别收到自己的待办、交回修复时主干推进、真实消息在网页按目录展示。网页只列本仓库发出的消息，收件人换了目录时跟随收件人。
- 当时 Rust 全仓未全绿。速度和 Windows 实测见上表。

### 换装后复测

2027-01-02，卡 `37262f9a`。Mac 和 Claude 主机已换到 `dev.812`。两机旧队列共 62 条，核对关卡结果、文件附注、问题提醒和回执，保留仍需核对的事项。旧请求和事件另存为本机可读记录，沿用 who 写入历史。

- [双机设置登记](../issues/2026-12-30-setup-five-tests-red-on-main.md)和安装复测 7 项、[跨机编译来源](../issues/2026-12-30-multi-compiler-review-empty-origin.md)及共享结果 5 项、[重启后结果对照](../issues/2027-01-02-card-restart-golden-result.md)及交接重放 3 项均通过。Lean 全套验证通过。这次按组复测。
- [桌面漏收](../issues/2026-12-31-codex-hooks-all-fail.md)在隔离配置里复现，换包后原桌面进程仍加载旧命令。新进程已验证，日用桌面待完全退出并重开。
- 清理临时服务目录时，迟到的回调可能重建目录。服务发现自己用的锁文件已消失就退出，已有用例覆盖。取消命令和审查流程两项偶发失败分别连跑 25 次、3 轮通过。

### 功能对应表的回归入口

- 即时、下一次、按文件、轮末、空闲分别查 `TestInterrupt`、`TestNextAndFile`、`TestTurnEnd`、`TestWake`、`TestRefusedThenTaken`。`TestCheckedBeforeSending` 核对发送前复查，`TestPickByCondition` 和 web 的 `a_note_for_a_dir_goes_through_agent_say` 核对人选。`TestEndedAndRevived` 核对会话重开。
- `TestControl`、`TestQueries`、`TestSwitchInSameProcess`、`TestOperationsAndSchema` 核对会话、标签、启动、停止、请求历史、模型、额度和查询入口。`TestLaunchEvidence` 查启动失败、重复启动和拿到会话号后的拒绝原因。多机 `remote_models_follow_the_publishing_machine_and_keep_efforts_per_model` 通过。
- `TestRecord`、`TestQueueDecision`、`TestRunReceipt`、`TestIntercept`、`TestDirectCheck` 分别覆盖事件、落地、排队结果和四家直接执行。`TestRecordedHistory`、`TestHistory`、`TestShards` 核对绝对路径、空记录、重复写入、删除、跨目录排序、同组碰撞、半行和旧文件保全。卡片 `active_edits_reach_the_session_once_and_do_not_invalidate_the_running_attempt` 核对事件和文件条件。
- `TestFreshSetup` 默认只编本次涉及的五个插件。按发行版备齐其余默认程序后，设置 `AIGIT_TEST_SETUP_BIN` 为这批程序所在的绝对路径，测试会在隔离目录执行无筛选项的 `aigit setup`。本次两种方式均通过。WSL 桥接在 Mac 用替身核对 UNC 目录、补丁路径、事件名和 `codex` 参数，未在 Windows 上执行。

```sh
aigit run -- go test -count=1 ./aigit-plus/aigit-agent/... ./aigit-plus/aigit-who ./aigit-plus/aigit-run ./aigit-plus/aigit-autoland ./aigit-plus/aigit-notice
AIGIT_TEST_SETUP_BIN="$PWD/target/debug" aigit run -- go test -count=1 -run '^TestFreshSetup$' ./aigit-plus/aigit-agent
aigit run -- cargo test -p aigit --test no_prose_match
```

### 旧问题复测

2027-01-02 复跑五项旧问题。四项已由修复和定向回归处理，首次普通 Edit 仍因首次加载 Git 配置和主干规则启动两个 Git 子进程，记为未解决。

| 记录 | 结论 |
|---|---|
| [跨目录送话](../issues/2026-12-30-todo-stuck-in-other-dir.md) | fixed，TestFollowsTheSessionAcrossDirectories |
| [换号后读取](../issues/2026-12-29-agent-reads-after-session-switch.md)、[换号后叫醒](../issues/2026-12-29-wake-switch-session-id.md) | fixed，TestSwitchInSameProcess |
| [自己停卡](../issues/2026-12-30-card-own-stop-reported-back.md) | 原已 fixed，stopping_your_own_remote_card_is_not_reported_back 核对本人和他人两种结果及重试 |
| [失联警报](../issues/2026-12-31-missing-hooks-alarm-stays.md) | fixed，TestSilentHooks 从 Codex 原始记录发现完全漏收，排除接入前和后续同目录已恢复的历史记录 |
| [回执中断](../issues/2026-12-28-hook-receipt-redelivery.md) | fixed，TestUnconfirmedHookAnswer、TestRetryAfterDoubt、TestNoticesLateAck |
| [撤回提示](../issues/2027-01-02-agent-revert-prose.md) | fixed，按作者和收件场景选提示 |
| [Claude 额度](../issues/2026-12-31-claude-stop-reason-turn-not-found.md) | fixed，TestLimitAcrossSummaryAndQueue 使用原两轮时间戳 |
| [agy 端口](../issues/2026-12-28-agy-wake-port-reuse.md) | fixed，替身保持监听并明确拒收 |
| [空闲预期](../issues/2026-12-30-agent-idle-test-expectations.md)、[落地基准](../issues/2026-12-31-agent-landing-bench-expectations.md) | fixed，TestChildrenAndTasks、TestRunnerKeepsItsHoldAcrossLanding 和 TestWokenWhileBackgroundRuns |
| [首次编辑启动 Git](../issues/2026-12-29-agent-edit-cold-git.md) | wontfix，负责人接受约 102 ms 的一次性冷启动读取；TestFirstEditGitProcesses 要求首次各读取一次配置和规则，服务已启动后 Git 0 次 |
| [跨目录检查](../issues/2026-12-30-exec-receipt-other-dir.md) | fixed，TestNarrowedCheckInAnotherWorktree 核对 -C、cd 到别的目录与 cd .，先前失败均保留到原范围真实通过 |
| [多包编译提示](../issues/2026-12-31-compiler-hint-multi-package-flaky.md) | fixed，TestCodexCompilerHintForAllFailingPackages 用真实 Cargo JSON 核对 app 和 peer 同时报错只提示一次，改 peer/README 后不提示 |
| [子会话身份](../issues/2027-01-01-codex-subagent-card-hook-owner.md) | fixed，TestCodexChildWorktreeOwnership 核对 Codex 子编号、独立目录、版本作者、卡片和落地 |
| [来源漏文件](../issues/2027-01-01-origin-note-drops-files.md) | fixed，TestOriginAfterLanding、TestOriginDuringWork、TestOriginDuringConflict 覆盖 14 个文件、同目录新改动和冲突中另一个文件 |

另核对新底座的[长路径](../issues/2027-01-01-codex-test-socket-path.md)与[脚本编译](../issues/2027-01-01-agent-next-links-build.md)，均已 fixed。高负载下的强杀放行、即时查询和审查流程偶发问题保留原记录。安装双机同步登记见[已有问题](../issues/2026-12-30-setup-five-tests-red-on-main.md)。

## 主要风险

- **常驻服务成了单点。** 它坏了，所有会话的规则都不起作用。所以第 1 步就要做完放行、重起和补记，并把[强杀试验](service.md#出问题时agent-照常干活)写成长期跑的测试，加上卡死、磁盘写满和断电。每杀一次都要核对[有没有记下来](service.md#崩溃都记在后台)，恢复了却没有记录算不通过。
- **宿主会变。** 叫醒 `agy` 和 Claude 用的都不是公开接口。做成单项能力，坏了只丢这一项。
- **流程写起来有规矩**，不经 `f.` 的动作重跑时会再做一次。流程里不提供不带 `f.` 的动作，从根上避免。
- **旧底座里有些行为没写进文档。** 对照真实事件重放，两边结果不同的逐条看。
