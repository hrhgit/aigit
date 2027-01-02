# 形式化模型

用 Lean 4（`leanprover/lean4:v4.36.0`，见 `lean-toolchain`）写的参考模型，不用 Mathlib。单独检查，不进 `cargo test`（要装 Lean）：

```
cd formal && ./check.sh
```

`check.sh` 先用 `lake build` 编译证明，再用 `Axioms.lean` 和 `AxiomsBackground.lean` 列出主要定理依赖的公理，有 `sorryAx` 就失败。用到的公理只有 Lean 标准的 `propext`、`Classical.choice`、`Quot.sound`。构建产物放在 `.lake/`。

脚本还会重新计算并核对九份对照文件。队列和多机交换用 `queue-v3-golden.jsonl` 和 `multi-golden.jsonl`。`verify_queue_v3_golden.py` 按内容模型独立复算队列轨迹，`verify_exchange.py` 验证改错多机关键动作或条件后相应证明会失败。其余七份由 [Scenarios.lean](Scenarios.lean) 统一核对。

## 撤回、跨机同步、工作目录恢复、停放、存储、派工和送话

Rust 测试重放 60 组场景，Go 测试另重放新底座的 6 组送话场景。Lean 在旧规则上搜索出错的操作顺序，真程序重放时检查文件、Git 提交、任务结果和消息记录。模型前提、反例、生成与重放命令见[场景验证](scenarios.md)。

[最小影响](AigitFormal/Park/Impact.lean)给出已知条件下最少停多少。[后验检查](AigitFormal/Park/Posterior.lean)证明只看每个候选成败时，确定最优必须查哪些组合、允许一定误差时的最低预算，以及一次失败能排除多个组合的条件。见[历史对照](../docs/plan-native/posterior.md)。

[三条路线](../docs/plan-native/routes.md)按一次失败能揭示的依赖比较。[Routes](AigitFormal/Park/Routes.lean)证明最小暂停范围、验证次数和可复用的工作量。[RouteCost](AigitFormal/Park/RouteCost.lean)比较预付不同层数的成本和共享分析的影响。[Frontier](AigitFormal/Park/Frontier.lean)允许每层重新选择，给出已知频率下的最优选择和频率未知时的最坏额外成本。

## 少说多余的话，又不漏该说的

[Notice/Complete](AigitFormal/Notice/Complete.lean) 给出一种通知不漏的充分必要条件，[Notice/Kinds](AigitFormal/Notice/Kinds.lean) 按代码逐种判断现有通知。[Notice/Base](AigitFormal/Notice/Base.lean) 证明新底座收下的话不漏所需的三条规则，以及回音都清楚时不重复。[Notice/Source](AigitFormal/Notice/Source.lean) 证明按文件记录来源说明时，任意操作顺序下碰到的文件都不漏说，也不说没列出的文件，并给出现行规则漏说的反例。[Notice/Finish](AigitFormal/Notice/Finish.lean) 证明续做派工卡时何时可以只催落地，以及为何不能凭查看命令自动签收结果。规则已证明，程序尚未照它改，没有重放。见[规则、前提和反例](../docs/plan-local/notice-rules.md)。

## 从现成目录复制编译结果（`AigitFormal/WarmCopy.lean`）

[WarmCopy](AigitFormal/WarmCopy.lean) 给出和从头编译结果一致的条件、路径漏记的反例与按项选择的编译成本下界。见[复制现成目录](../docs/plan-native/warm-copy.md)。[WarmCost](AigitFormal/WarmCost.lean) 进一步证明多语言请求共用结果时的最低编译工作量、总 CPU 收支条件、用时下界和预估偏差的影响。[WarmReuse](AigitFormal/WarmReuse.lean) 进一步给出核对次数、按块写入、并发取回和多语言混合请求的成本下界。[WarmSchedule](AigitFormal/WarmSchedule.lean) 给出依赖关系已知时的最早完成时间、等待与重新编译的取舍，以及缩短并行分支能省的时间上限。模型前提与实际工具的对照见[多语言并发与总成本](../docs/plan-native/warm-cost.md)和[跨目录复用与剩余开销](../docs/plan-native/warm-edge.md)。

## 后台需要多少进程

2027-01-02，三处后台工作按观测次数证明。各模型的前提和实测见对应文档。

- [CrosscheckFloor](AigitFormal/CrosscheckFloor.lean) 证明按合并步更新历史窗口的顺序和最坏读取次数。[Attribution](AigitFormal/Attribution.lean) 证明三种归因结果、查到首个匹配的必查前缀、已有结论时的复用和最坏次数。[交叉检查](../docs/plus/crosscheck.md#自动检查的名字归因)
- [EventWait](AigitFormal/EventWait.lean) 证明主干单独存放和打包存放各需观察几处，给出回退和等待位置的反例。[多机等变化](../docs/plan-native/multi-local-wait.md#空等时每步至少查几处)
- [DiskFloor](AigitFormal/DiskFloor.lean) 证明完整指纹所需的链接目标查询次数和输入顺序。[磁盘计量](../docs/plus/disk/perf.md#只为链接补完整路径)

[Background.lean](AigitFormal/Background.lean) 把同一目录的目标与独立检查、逐条通知分开，证明在调度时可以共用一个进程，其他目录等待时仍能接活。另证每项最多一份在跑、一次待做，真正需要独立进程时的数量、累计工作量和瞬时占用的条件上界。现行程序的重复启动、内置 Git 对照和模型前提见[后台进程与开销](../docs/plan-native/background.md)。

[DaemonReuse.lean](AigitFormal/DaemonReuse.lean) 核对仓库隔离、换版和重启失效、完整对象号的读取条件与收尾顺序。见[后台复用实测](../docs/plan-native/daemon-reuse.md)。

[FollowCost.lean](AigitFormal/FollowCost.lean) 证明同一批跟进最少读多少个独立结果，给出两份暂存区按路径筛选忽略规则的条件和反例。对普通跟进的 11 步计算外部 Git 启动下限，见[跟进读取与开销](../docs/plan-native/follow-cost.md)。

[FollowWrite.lean](AigitFormal/FollowWrite.lean) 核对跟进时合并私有暂存写入和刷新所需的条件、并发修改、中断恢复与启动下限。见[写入步骤和对照](../docs/plan-native/follow-write.md)。

[FollowInside.lean](AigitFormal/FollowInside.lean) 核对[进程内跟进](../docs/plan-native/follow-inside.md)的扫描范围、暂存复用、并发修改、部分写入撤回、分支与两份历史，以及外部 Git 启动次数。

## 整仓清理与重编成本

[Cleanup](AigitFormal/Cleanup.lean) 证明了共享数据的最大可回收量、占位保护和中断恢复的条件、预留写入量时的总上限，以及计量至少要读哪些项。沿用 WarmReuse 的多语言编译成本，给出已知请求时可执行的最优方案，并证明连续按预测选择最多多花多少。[条件、反例和定向检查](../docs/plan-native/cleanup.md)

[SinglePass](AigitFormal/Cleanup/SinglePass.lean) 证明同一份数据下，合并发现缓存、项目计量和中心文件统计可以做到每个目录只读一次。项目与中心分开去重，目录占用只进项目账。观察成本固定时，任何给出精确项目用量的算法至少要付出这一遍的读取成本。[证明的条件](../docs/plan-native/cleanup.md#一轮里能省几遍)

[Incremental](AigitFormal/Cleanup/Incremental.lean) 证明跨轮明细准确的充要条件是重查范围覆盖每一处变化。即使系统漏报，只沿用经本轮独立核实的明细、其余取实测值，合计和扣除同期预留后的余额仍与本轮实测一致。另核对扫描中写入、改名和硬链接、漏记后扩大范围、整代替换和拒绝旧结果。若两项成本固定，查变化和找缓存并行至多省掉其中较短一项的时间。系统能否报告所有变化仍要[实机对账](../docs/plan-native/cleanup-incremental-mac.md)。

[Statistics](AigitFormal/Cleanup/Statistics.lean) 验证按批累计、免排序的条件。[Ordered](AigitFormal/Cleanup/Ordered.lean) 验证保留原遍历顺序时，一次取数也能同时得到首个私密文件与依赖顺序的核对结果。需要确认无私密文件时，所有可能含有它的目录都要查。

[PathGroups](AigitFormal/Cleanup/PathGroups.lean) 验证同套规则下各组路径可合并查询，按每组的条数找回各自首个命中。只通过匹配程序得知结果时，有路径最少查一次，空输入无需调用。

## 测试怎么排（`AigitFormal/TestSchedule.lean`）

还没实现的方案，先证道理。证了固定槽位一定挡得住短任务，不设槽位时等待的上限，长任务什么条件下一定跑完，以及合并相同测试、缩小范围各要什么前提才不出错。只证模型，没有对照文件。指标和实测见[测试怎么排](../docs/plan-native/test-scheduling.md)。

[TestScheduleRun.lean](TestScheduleRun.lean) 把各方案写成可执行的规则，按真实记录算耗时，结果见[各方案耗时](../docs/plan-native/test-scheduling-designs.md)。

## 旧版的（对的是旧版服务器）

从旧版的 `aformal` 原样搬来，对的是旧版服务器（`crates/aigit-server`，现在已经没有了），新内核不能直接用：

- `AigitFormal/Queue.lean`：旧队列的活性 `Queue.eventually_leaves`。按队列顺序验证；有待落地提交时队列不前进；环境超时放回队尾，次数有限；落地恢复连续失败到上限时通知负责人。
- `AigitFormal/Order.lean`：冲突时“谁迁就谁”的次序不成环（`Order.no_cycle`、`Order.someone_free`）。新内核没有这条次序，留着备用。
- `AigitFormal/Parallel.lean`：并行预先验证时，落地的一定是验过的那棵树（`Parallel.safe` 等）。等“一次验证多个候选”要做时再用。

## 多机同步（`AigitFormal/Upstream/`，旧版留下的，不再对着现在的内核）

对应已停用的 `aigit-upstream`（`docs/plus/upstream/`），现留作重做多机参考；模型里的 `request_id`、`asked`、`withdrawn_requests`、`if_request`、`rewound_tips` 等已在现在的内核中删掉。模型、定理、前提和没建的写在 [`upstream.md`](upstream.md)。证的是：落地只由服务器做（`Landed.lean`）；信最多跑一次、当前信箱里的不无声地丢、不被杀时会走完（`Mail.lean`、`MailLive.lean`）；本机请求不丢（`Request.lean`）；阶段 B 送出的请求服务器按请求号找得到，退回确实是服务器退的（`Reaches.lean`、`ReachesStep.lean`）；单引用下退回丢掉的提交回不到服务器主干（`Rewind.lean`）；一个改动最多一条在排、每条最多落一次、`state.db` 丢了也不重排（`Once.lean`）；撤回只撤自己（`Withdraw.lean`）；同步过的机器上，服务器的队列不停时每个请求都会结束（`Live.lean`、`LiveRound.lean`）；`pre-land` 放行了取消或不放行的请求不被落地，进了 `withdrawn_requests` 的请求永远进不了队（`no_unwanted_landing`、`withdrawn_never_requester`，`Unwanted*.lean`，见 [`upstream-cancel.md`](upstream-cancel.md)），前提是 `serve` 不在查过之后被杀、`server.db` 不丢（第 24、25 条）。`Counter.lean`、`CounterCancel.lean` 跑出取舍两边和还在的问题。

## 排队的新做法（`AigitFormal/QueueV3/`，对的是 `crates/aigit-core/src/queue/` 与 `docs/core/merge.md`）

默认级测试 `crates/aigit/tests/queue_golden/` 用真 `aigit` 在临时仓库里重放 61 条轨迹、570 步（验收 #162）。前 31 条（273 步）是 2026-12-09 的固定规则模型。后 30 条（297 步）是[合并规则变化方案](../docs/plan-local/merge.md)的验收目标，内核与模型是否一致由 `cargo test -p aigit --test kernel_and_queue queue_golden::` 单独检验。

### 固定规则模型

- `Types.lean`、`Model.lean`：主干拆成引用（`refChain`）和库记录（`dbChain`），建出“引用动了、库还没记就死机”的窗口；队列（`wanted`）按排上先后存三种想落（`land`/`revert`/`rollback`），各带编号、排上时刻和候选（候选提交 + 做它时的主干）；结论表（`verdicts`）按（检查名，提交）记 `pass`/`fail`/`pending`，后写盖先写，`verdict` 带 `none`（JSON `null`）撤掉自己说过的话；要的检查（`required`）是配置，可随时改；`closed` 记已关掉的改动，对关了的改动 `enqueue` 落一版不排、状态不变（说明 `closed`），`revert`/`rollback` 不看 `closed`；结束的想落记入 `outcomes`，主干上的落地与撤回记入 `landings`/`reverted`。合并是确定的纯函数 `MergeFn`（返回 `ok`/`conflict`/`noop`，不同（主干，想落）产不同候选、父提交是给定主干）。对手每步任选 `enqueue`、`cancel`、`cancelChange`（关改动）、`verdict`（写或撤掉结论）、`advance`、`setChecks`、`reconcile`，或在引用已动、库未记的节点死机（`CrashPoint`）；会引出落地的写后紧跟确定函数 `pass`（核对 1–4 步，落一条立即回到队首重扫直到不动）。没有时钟（重问和报警在内核外面）。
- `Invariants.lean`、`MutHelpers.lean`、`Inv*.lean`、`Mono.lean`、`Recorded.lean`：状态不变式 `Inv`（含 `closed_no_active_land`，`reachable_inv`）、主干/结局/落地/已关改动单调性（`Steps_mono`）和已落候选补记不变式（`reachable_dbCandsRecorded`）。
- `Safety.lean`、`Closed.lean`：
  - `live_version_unique`、`version_lands_at_most_once_without_revert`：同一版本不会同时有两条未撤回落地（未撤回时最多落一次）。
  - `ref_cand_recorded_after_reconcile`、`recorded_stays_recorded`：引用指向过的候选，死机后经一次 `reconcile` 即补记进库且不再丢失。
  - `passScan_landing_sound`：落地那一刻，每个要的检查都对候选或版本说了 `pass`、无人说 `fail`，候选父提交即当前主干。
  - `unrelated_verdicts_irrelevant`、`verdict_unrelated_no_landing`：改与某条候选和版本无关的结论不改变该条去留，也不会在静止队列上引发落地。
  - `outcome_unique`、`outcome_immutable`、`canceled_never_lands`：每条想落至多一个结局且永不改变；已取消的想落之后永不落地。
  - `closed_change_no_new_landings`、`after_close_no_new_landings`：关了的改动之后不会有新的落地（除非关前已落），也不会再有活跃的 `land` 想落。
- `Idem.lean`、`IdemVerdict.lean`、`VerdictClear.lean`、`IdemDirty.lean`、`IdemEnqueue.lean`：`cancel_idemp`、`cancelChange_idemp`、`verdict_idemp`、`verdict_crash_retry`、`verdict_clear_idemp`、`verdict_clear_crash_retry`、`advance_idemp`、`advance_crash_retry`、`enqueue_idemp`、`enqueue_crash_retry`，合为总定理 `step_idemp`（同一写连做两遍状态不变）和 `stepCrash_retry`（死机后重做同一写与未死机完全一致）；另证 `verdict_clear_entry_same_as_never_spoken`、`verdict_speak_then_clear_pass`、`verdict_clear_pass_same_as_never_spoken`、`verdict_pending_then_clear_eq`（撤掉结论后再看一遍，条目的去留与从没说过一样；静止状态下说 `pending` 再撤回精确还原原状态）。
- `Live.lean`：`pass_lands_ready_version`（版本级结论全放行且总能并上时，即使前面有别的条目先落，下一次 `pass` 也必落该条）、`pass_lands_ready_cand`、`pass_lands_ready_fresh`、`verdict_cand_completes_and_lands`（静止队列上收齐候选结论即落）。
- `Counter.lean`：`candidate_verdict_starves`（只对候选说话且主干持续外面前进时，对任意 `n` 轮都落不了）、`version_verdict_lands_after_advance`（同场景改对版本说放行，下一遍即落）、`behind_lands_first`（排在后面的 `#2` 先收齐结论时先于 `#1` 落地）。
- `Trace.lean`、`ContentModel.lean`、`GoldenJson.lean`、`Golden.lean`、`queue-v3-golden.jsonl`、`verify_queue_v3_golden.py`：给模型带上观测记录并证明每一步就是模型的一步（`stepL_model`、`stepL_step`、`runL_reachable`）；生成器用 `ContentModel.lean` 的文件表三方合并函数 `contentMergeFn`（按 `docs/core/merge.md` 算 `land`/`revert`/`rollback` 与有效基线，证了 `contentMergeFn_empty_rollback_noop`、`contentMergeFn_ext_rollback_ok`、`contentMergeFn_revert_superseded_conflicts`、`contentMergeFn_runL_inv`），生成 31 条轨迹（19 条定向覆盖全部规则、撤掉结论、关改动、空退回、不存在的 `expect.main` 与死机恢复 + 12 条固定种子随机，共 273 步），`check.sh` 核对输出一致并用 `verify_queue_v3_golden.py` 按内容模型独立复算每步结局与主干次序。

`queue-v3-golden.jsonl` 每行一条轨迹，顶层字段：`seed`（编号/种子）、`name`（场景名）、`required`（初始 `aigit.preLand` 检查表）、`merge_rules`（专门造 `conflict`/`noop` 的声明，每项含 `main`/`kind`/种类字段/`outcome`）、`steps`（动作序列）、`obs`（与 `steps` 等长的步后观测）。

- `steps[i]`：按 `docs/plugins/kernel-interface/README.md` 的请求名编码：`op` 为 `enqueue`（带 `change`+`version`、`revert` 或 `to`+`expect.main`，另带 `at`）、`cancel`（`entry` 与可选 `expect.version`）、`close`（`change`）、`verdict`（`by`/`commit`/`decision`，其中 `decision` 可为 `"pass"`/`"fail"`/`"pending"`/`null`）、`advance`（`ext_id` 与可选 `expect.main`）、`set_checks`（`required`）、`reconcile`；可选 `crash`（`pass_at:<idx>`、`pass_before_at:<idx>`、`advance_ref`）。
- `obs[i]`：`main`（库主干符号提交）、`ref_main`（引用主干，死机未核对前与 `main` 不同）、`required`（当前配置）、`closed`（已关掉的改动号列表）、`queue`（按先后排的活跃想落，每项含 `entry`/`kind`/种类字段/`enqueued`/`state`（算出的 `queued` 或 `waiting`）/`candidate`/`main`/`rebuilt`（本步候选是否重做）/`checks`（每项 `by`/`decision`/`about`））、`ended`（已结束想落，含 `state`/`candidate`/`main`/`landed_commit`/`reason`/`detail`）、`landings`（主干落地次序，每项 `commit`/`change`/`version`/`reverted`）、`reverted`（已撤回提交列表）、`step_note`（请求处置记号，含 `closed`/`already_closed`/`changed_expect` 等）、`used`（`verdict` 回答里的 `used`）。

重放时模型与真程序的对应造法：

- 符号提交（`init`、`v:<c>:<v>`、`ext:<id>`、`cand:<id>:...`、`bogus:<n>`）：重放器维护“符号提交 → 真实 git SHA”表；每次发布版本、外部提交或看到新候选时记下映射，后续 `verdict`/`revert`/`rollback`/`expect.main` 按表换成真 SHA，`bogus:*` 用不存在的 40 位 hex 或游离提交（放在 `expect.main` 时内核报 `changed`，对应 `step_note: "changed_expect"`）。
- 文件内容与 `merge_rules`：每个普通版本 `v:<c>:<v>` 都以 `init` 为基线、只把改动 `<c>` 自己的独立文件设为版本 `<v>` 的内容；每个 `ext:<id>` 改自己独立的文件。`main: null` 的 `conflict` 规则用 `pre_init -> init` 两笔初始提交造（版本基于 `pre_init` 与 `init` 改同一冲突文件）；`main: ext:<id>` 的 `conflict` 规则由版本（基于 `init`）与 `ext:<id>` 改同一冲突文件造；`noop` 规则的版本基于 `init` 且不改任何文件（空差异）。
- 关了的改动（`close`）：发 `{"op":"close","change":<c>}`（默认关闭原因非 `landed`，之后撤回它的落地也不会重开）；之后再遇到该改动的 `enqueue` 落一版，若该版本在关前已发布则直接发 `enqueue` 并核对报错 `closed`（若未发布则 `publish` 已报 `closed`），状态不变；撤回它之前的落地照常发 `enqueue`（`revert`）并正常落地。
- 撤掉结论（`verdict` 带 `decision: null`）：直接发 `{"op":"verdict","by":<名>,"commit":<真 SHA>,"decision":null}`，清掉该检查对该提交的记录；核对返回 `used`，若原为 `pending` 则对应条目的 `state` 回到 `queued`、`checks` 里该项的 `decision`/`about` 回到 `null`。
- `set_checks`：重放前改仓库 `git config aigit.preLand`；`at` 仅作排上序号/时间戳对齐。
- `crash`：用 `AIGIT_FAILPOINT`（`pass_at:0`、`advance_ref` 等）在 `update-ref` 移动主干引用之后、提交 SQLite 事务之前中止进程，再由下一步 `reconcile` 或重发同一请求触发核对。死机后未核对的中间步（`main != ref_main`），对照测试直接核对 SQLite 表，不发 `op: "queue"`（因为 `queue` 请求会先核对主干并推进队列）。
- 被取消、被拒条目的候选号差异：模型里被取消、被拒的条目还留着候选号（`ended[*].candidate`），内核实现里非落地结局一律清掉了 `queue.candidate`（为 `null`，其中 `rejected/hook` 的候选号留在 `detail.candidate`），对照测试按这个差异核对。

重放时故意不重放的部分及原因：

- 检查程序本身、超时、重问定时器与排队报警：新设计里这些全部移出内核、归命令行与外部程序管，不在内核状态机中，另由集成测试覆盖。
- `verdict` 的展示字段（`message`/`paths`/`auto`/`infra`）、事件序号与 `request` 之外的 `changes` 视图：不影响内核排队转移，由协议与事件测试单独核对。
- 非规则触发的 `git reset` 强行改写主干历史（`main_advanced.rewritten`）：模型前提主干只往前加；异常绕过 aigit 改引用属于告警/人工恢复路径，不进队列重放。

### 合并规则变化（`QueueV3.Rules`）

`Rules.lean` 复用 `State`、入队顺序、结论优先级和从主干补记的函数，另建带合并规则和候选内容的 `World`。`RulesGolden.lean` 在原轨迹后追加种子 200–229 的 30 条定向轨迹、297 步（含种子 220–229 对版本提交 `verdict` 的冲突反例、提前复核与不同版本/未变规则/`revert` 对照）。`verify_queue_v3_golden.py` 和 `queue_v3_content.py` 从输入独立复算每步。单跑这组真程序重放用 `cargo test -p aigit --test kernel_and_queue queue_golden::queue_v3_changing_rules_match_kernel`。

- 顶层 `file: "f"` 表示所有改动都从 `init` 的 `0` 一行出发，版本 `v` 把这一行写成 `v`，`empty_change` 指定的改动把文件清空。生效的上一版可成为新基础。冲突时 union 把我方行放在主干行前。清空文件遇上主干改行时，开 union 得到主干原内容，关掉则冲突，可双向验证旧 `noop` 与旧冲突。撤回与退回读取原提交保存的内容。
- `set_union` 只切换临时库 `.git/info/attributes` 的 `f merge=union` 与默认规则。`set_checks` 只改 `aigit.preLand`。`main` 是普通读，引用领先数据库时先补记。`queue` 显式跑一遍队列。重放器在这些新轨迹里只按脚本发请求，步间直接核对 SQLite 和 Git，避免观测偷偷推进队列。
- 同一主干、同一请求重试时，用当前规则筛选仍适用的冲突或空结果，只在查询时过滤，原记录保留。重复命中在排条目、换版、新排都触发 `pass`。每次扫描按当前主干、条目与版本材料重新求值，同一候选保留提交号与已有结论。`verdict` 在主干已对齐时，先单独复核命中该提交的在排条目（匹配当前候选或 `land` 的版本提交，对齐 `crates/aigit-core/src/queue/pass.rs` 的 `recheck_target`），再判 `used`、写结论，最后跑 `pass`。两项检查改成一项后立即改口拒绝或撤销放行，能检出抢先落地。先撤回再让后排条目合上的轨迹能检出提前拒掉后排条目；而对后排 `land` 的版本提交发结论时会先复核该条目并令 `used=false`，对不同版本发结论则不动该条目。
- 新观测 `union` 记录规则，`attempts` 按条目号从 1 起列出累计构建次数，`built` 按构建顺序列出本步新候选及 `f` 的各行。重放核对 Git 属性、候选引用、文件 blob、提交号、结论与冲突路径。`rules_crash` 在 `pass_at:0` 后关掉 union，验证先按已移动的引用补记。

证明范围如下。

- `RulesHistory.lean` 的 `terminal_immutable` 证明已分配编号且已离队的条目，在任意后续动作序列中，其结局列表和主干引用链上属于该编号的提交列表都保持原样。以原 `Inv` 为前提，`canceled_never_lands` 证明主干已对齐时成功取消的条目永不落地，`recover_after_crash` 证明引用领先数据库一笔候选时，核对后补记该候选的落地结局且之后始终可查。
- `RulesSafety.lean` 的 `historical_match` 验证历史复用的必要条件。`retry_ended` 证明主干已对齐、队列空且旧冲突或空结果仍适用时，同版本重排保持状态。`reuse_current`、`queue_quiescent`、`retry_active` 覆盖材料一致时复核、静止等待队列的重复读取和同版本重排。`target_eq_prepare`、`target_unmatched` 刻画 `Inv` 下 `verdict` 目标复核的唯一匹配与未匹配情形：`conflict_unused` 证明候选合不来时，迟到候选结论返回 `used=false` 且不落库并清旧候选结论；`version_conflict_unused`、`version_noop_unused` 证明在排 `land` 变为冲突或空改动时，针对其版本提交的结论在写入前结束该条目并返回 `used=false`，但仍保留写入版本提交本身的结论；`version_current_used` 证明规则与材料未变时对版本提交的结论复用候选（不增构建次数）且 `used=true`；`other_version_unused` 证明未命中任何在排 `land`（不同版本、不同改动或 `revert`/`rollback`）的版本结论在 `target` 阶段不动在排条目且 `used=false`。另有 `candOnly_version_conflict_counterexample`、`candOnly_target_before_pass_counterexample`、`other_version_control_concrete`、`unchanged_rule_control_concrete` 给出旧版仅看候选 `target` 的可执行反例与对照。
- `scan_landing_sound` 证明扫描推进引用时，合并成功、候选基于当轮主干、每项必需检查对候选或版本有放行且两者均无拒绝。`ready_progress` 是局部活性结论，主干与规则稳定，前面的条目都在等，目标候选仍适用且必需检查已全部放行时，下一次扫描推进该候选。检查最终作答和调度继续扫描是环境前提。

扩展只模拟单文件的一个差异块，冲突路径固定为 `f`，提交说明与身份由测试固定。`clean_unique` 证明给定三方内容时这两种规则若都产生候选，内容相同。候选实质变化由换版或父提交改变覆盖。一般多文件冲突明细、同输入产生不同干净树的自定义驱动、外部配置与引用并发写、对象回收、权限、数据库迁移和锁竞争留给真实仓库专项测试。固定模型的 `reachable_inv`、全动作幂等和崩溃重试等定理仍以原 `Step` 为范围，扩展没有证明所有可达状态都满足 `Inv` 或任意交错下最终落地。

## 多机交换与并推（`AigitFormal/Multi/`，2026-12-15）

- `Exchange.lean` 把每个改动投影到现状单序号、最新版本、所需基线和暂停开关。已知位置追上后再应用。另核对测试机、提交、定义与环境，以及是否超时和核实。主干模型把本机一段落地按冲突位置切成生效前缀和退回后缀。检查结果绑定候选及其父位置。
- `Schedule.lean` 将读、带父位置发送、中断、空转分成动作。固定有限批次，允许任意交错。批次号指代固定的 Git 提交。每次成功追加都减少缺少的批次数，所以远端最终稳定。`converges_pending` 只要求尚缺的批次能用当前读取或重新读取的父位置完成尝试。已发完的可以休眠，见 `finite_service`。保留旧条件下的 `converges` 和两方的 `fair_pair`。`race_recovery` 核对并推、抢输、中断和重发的具体步骤。
- 2027-01-02 补充 [多机同步的条件和下限](../docs/plan-native/multi-proof.md)。`Progress.replicas` 把并推与各机追平连起来，`Wake`、`Latency`、`Ready` 核对唤醒与调度，`Joint` 与 `Cost` 处理查询、发送和传输量。`Pipe` 分开传输回执和本机处理。`Pending` 证明了按来源只保留一个已核对的目标、再分批处理的条件与等待上限。`Trials` 导出五种订阅计划，`check.sh` 对照[实测记录](../docs/plan-native/multi-measurements.md)复算，结果在 `.lake/multi-summary.txt`。这一步只读仓库里的样本，无需连接其他机器。
- `Golden.lean` 生成五种分叉，`aigit-pro/aigit-multi/tests/exchange_model.rs` 用真程序重放。每次调整模型后从 `formal/` 运行 `lake env lean --run AigitFormal/Multi/Golden.lean > multi-golden.jsonl`，核对差异，再跑 `./check.sh` 与重放测试。
- `verify_exchange.py` 逐个替换动作、删除条件，检查 Lean 的结构化错误落在指定定理中。模型的适用范围、尚需真程序验证的部分见 [验证](../docs/multi/testing.md)。旧模型的补请与回目录假设见 [历史复审](../docs/multi/model-findings.md)。

## 多机历史模型（`AigitFormal/Multi/`，第二轮）

这一轮对重开的判断保留作历史对照。一个改动有两笔生效的落地，只撤回其中一笔时，旧模型仍将它标作已落地。现行内核按 R-11 重开它。两套规则在同一段提交历史上的结果见 [Landing.Counter.partial_revert](AigitFormal/Landing/Counter.lean)，现行证明见 [Landing](AigitFormal/Landing/Model.lean)。

照 2026-12-10 新多机方案与第二轮规则改法（抢输改退回、补请须主干已合上共有主干、撤回统一提交级、落地不关改动、现状单 `changes` + `landed` 与 `forgotten seq`、持久化 `acceptedSheets`、`site`+CAS 与 `pre-land` 挡退回）建模与证明（45 个模块文件 + `Multi.lean`，零 `sorry`、零自定义公理、零 `native_decide`，`Axioms.lean` 核验全部 117 条 `Multi.*` 声明；这一轮不生成对照轨迹）：

- **模型**（`Types.lean`、`Dag.lean`、`Ancestry.lean`、`History.lean`、`Kernel.lean`、`SyncTrunk.lean`、`Model.lean`）：
  - 只增提交 DAG（含 `land`/`revert`/`rollback`（单提交多 `reverts`）/`merge`/`git`/`version`）；内容为确定三方合并函数 `merge3Tree`；内核落地不关改动，`publish` 拒收已关改动，撤回请求统一按提交级 `isCommitLive` 判资格，按 `store/trunk_step.rs` 首父批步进判活（`liveVersionStep`）。
  - 每台机器含不可变 `site`、本机主干、改动表、已知版本、请求日志 `reqLog`、持久收单表 `acceptedSheets`（不被 `killSync` 清空）、本次看见的表 `seenSheets`、本地 `sheetSeq`/`selfSheetSeen` 与易失 `SyncTmp`；`preLandBlocksRollback` 建出 `pre-land` 挡住退回。
  - 远端含共有主干（快进）、带 `seq`/`site`/`changes`/`landed` 的活跃现状单与带 `seq` 的 `.forgotten seq`、版本引用集。
  - 动作均为确定纯函数：本机动作（`localPublish`/`localClose`/`localLand`/`localRevert`/`localRollback`/`localGitCommit`）、同步微步（`syncAsk`/`syncPull`/`syncComputeMerge`/`syncPush`/`syncAdvanceLocal`/`syncReceiveVersions`/`syncCloseRemote`/`syncReenqueueReverted`）与故障/身份动作（`killSync`/`setOnline`/`setPreLandBlock`/`resetRemote`/`forcePushRemote`/`forgetMachine`/`reinstallMachine`/`deliverStaleSheet`/`dupSitePush`/`loseSelfSeq`/`remoteDirectCommit`）。
- **八条性质与身份保护（按实际证到的程度与前提照实列）**：
  - **1. 共有主干只往后接**（`Safety.lean`，全称无界）：`step_shared_append_only`、`run_shared_append_only`、`shared_append_only_after_reset`、`reach_shared_some`。前提：无 `resetRemote`/`forcePushRemote`（`Act.noForcePush`）；换空/强推后一旦共有主干重新非空，后续 `noForcePush` 步骤仍成立。
  - **2. 靠拢**（`RollbackProg.lean`、`ConvergeAux.lean`、`Converge.lean`、`ConvergeFair*.lean`、`ConvergeFull*.lean`，全称无界）：
    - 精确停止出口（`converge_one_machine`、`converge_all_machines`）：`TrunkInv`（`Act.isNormal`，不含换空/强推/伪造）下，在有限在线未注销且无同号冲突机器上，不靠拢的唯二出口是 `(mergeBase..main]` 含人做的提交/撤回/退回（`hasHumanCommitInSegment = true`）或 `preLandBlocksRollback = true`。
    - 任意公平交错（`converge_fair_trunk`）：在 `FairClean`（无人类提交挡路、无 `pre-land` 挡退回、未共享分枝互不相交）下，对**任意**允许跨机微步交错、任意 `killSync` 与任意 `lostAnswer = true` 的公平调度器 `sched`，有限步内全员 `main = shFin` 且树一致。
    - 含补请求的完整闭环（`converge_all_full_rounds`）：在 `FairClean` 加 `LandedReconciled` 下，先经任意公平调度靠拢主干，再经一轮有限补请求加快进扫过全员，到达全员同 `shFin` 且 `doSyncReenqueueReverted` 为不动点。
  - **3. 落地不丢**（`NoLoss.lean`、`ReenqueueAux.lean`，全称无界）：`local_landing_stays_in_history`（`Act.isNormal`）、`landing_live_or_reverted`（任意 `DagWf`）、`sync_revert_reenqueued_on_converged`（结论绑在步后态 `s'`，要求改动未关且本机 `main` 已包含 `lastShared`；`Witnesses.lean` 另证把补请求换成空操作时该结论在具体可达态上为 `False`）。注意：`resetRemote` 叠加冲突时会打破本条（见 `F05RemoteReset.lean`）。
  - **4. 定局不动**（`Committed.lean`、`CommittedLive.lean`，全称无界）：`committed_not_in_localOnly`、`committed_not_reverted_by_sync`、`shared_firstParentChain_extends`、`committed_version_stays_live_step`、`committed_version_stays_live_run`。前提：`Act.isNormal`、`noUnsharedHumanRevertOf s.dag oldSh ch ver`（允许曾被人工撤回又重落回共有主干的版本），多步定理允许序列中对**其他版本**做人工 `localRevert`/`localRollback`（只排除了对本版的人工撤回/退回）。强推覆写会打破本条（`F05RemoteReset.lean`）。
  - **5. 重做一轮不多做事**（`Restart.lean`，全称无界 + 有限穷举）：全称证了 `killSync_preserves_persistent`、`sync_revert_not_reenqueued_before_shared`、`sync_revert_not_reenqueued_before_main_caught_up`、`sync_revert_not_reenqueued_by_other`、`sync_revert_reenqueued_at_most_once`、`killSync_trunk_steps_idempotent_when_synced`、`killSync_closeRemote_no_extra_close`（任意状态被杀重跑关改动不多关）、`killSync_preserves_stale_sheet_protection`（被杀不丢持久化 `acceptedSheets` 序号高水位）。非靠拢中途任意位点被杀后“树内容与无崩溃一致且不丢落地”由 `Exhaustive.lean` 75 条穷举覆盖（注：核对的是靠拢、最终树内容一致与 `noLostLandingsFor`，而非提交号逐一相同）。
  - **6. 各台认的一样**（`Safety.lean`、`LateVersion.lean`，全称无界）：`cached_landings_eq_computed`、`agreed_landing_records`（任意可达态含全部故障，同 `main` 且双方有该版即一致）、`late_version_recovers_landing`（落地先到、版本后到，在改动未关闭且版本仍在远端引用里时补认）。
  - **7. 改动的开关跟着它自己的机器**（`Owner.lean`、`OwnerSheet.lean`、`OwnerLive.lean`，全称无界）：`missing_sheet_keeps_open`、`resetRemote_keeps_open`、`stale_sheet_ignored`、`reinstall_overrides_forgotten`（`forgotten` 带 `seq`）、`forgotten_closes_all`、`landing_entry_closes_when_live`、`landing_entry_unseen_or_unsettled_stays_open`、`unseen_revert_blocks_close`、`f03_live_landing_never_misclosed_plain`、`change_open_follows_owner`（重写于 `Reach {} isNormalNoFake` 可达态，无空前提与未证假设）、`change_eventually_closes`（同可达态下归属机关闭后对端按主干是否仍有生效落地精确关为 `.landed`/`.closed`）。
  - **8. 一直往前走**（`Live.lean`、`Converge.lean`、`ConvergeFull.lean`，全称无界）：`push_race_progress`（单波抢推，至少一台就绪）、`race_round_progress_with_losers`（含冲突抢输退回的回合）、`multi_round_race_progress`（连续 `k` 回合 `sh + k ≤ shFin`，前提每回合环境暴露至少一台无人类提交与 `pre-land` 阻挡的就绪未靠拢机器）。
  - **同机器号撞号与 CAS 保护**（`Identity.lean`，全称无界）：`dup_machine_stops_all_sync`、`dup_machine_detected_no_overwrite`、`dupSitePush_rejected_by_cas`、`loseSelfSeq_cas_protects_and_pull_recovers`。
- **非空实例见证**（`Witnesses.lean`）：为上述主要全称定理提供具体可达状态见证并直接调用对应定理，另证 `sync_revert_reenqueued_fails_on_noop`。
- **小规模穷举补充**（`Exhaustive.lean`、`ExhaustiveFaults.lean`，带界：2 机、每机至多 2 笔初始落地，共 653 条轨迹，5 条内核 `decide` + 10 条编译期 `#guard`）：
  - `Exhaustive.lean`（501 条）：5 场景 × 70 种微步交错（350 条）、连带抢输全流程 25 位点 × 3 种杀法（75 条，核对靠拢、同终态树与 `noLostLandingsFor`）、5 场景 × 8 种抢推序/丢回答（40 条）、`(n0,n1)∈{0,1,2}² × 2 × 2`（36 条）。
  - `ExhaustiveFaults.lean`（152 条）：微步间穿插本机新落地（36 条，含推后未推进窗口）、微步间穿插人手动 `localRevert`/`localRollback`（28 条）、全位点 `resetRemote` ± `killSync`（26 条）、注销/重接 + 旧 `.active`/`.forgotten` 单 + `killSync`（20 条）、`pre-land` 挡退回全位点切换 ± `killSync`（18 条）、`dupSitePush` 与 `loseSelfSeq`（24 条）。
- **反例与对照**（`Counter.lean`、`CounterQuestions.lean`、`CounterRound2.lean`、`F05RemoteReset.lean`）：
  - 五条必留反例（`Counter.lean`）：反例 1 证留孤立合并提交并嵌入 `k(k-1)/2` 个多余合并（`k=2` 时共 3 vs 2，非死循环）；反例 2 除 3 轮 `decide` 外另证无界归纳 `keep_first_parent_never_converges`（`∀ n` 永不靠拢且合并数 `+ n`）；反例 3、4、5 同旧版配单开关对照。
  - Q1–Q4 对照（`CounterQuestions.lean`）、第二轮规则与审查反例（`CounterRound2.lean`：旧版逐个撤回 Path 3a/3b 无故障卡死 vs 退回靠拢、F-02 未跟上共有主干提前重落、规则 6 字面说法的三处反例 R6-1/R6-2/R6-3 与 F-03、F-04 旧 `forgotten`、F-06 撞号与丢 `seq`、F-07 `pre-land` 挡退回）与 `F05RemoteReset.lean`（换空/强推后哪些性质成立、哪些被打破的 4 条反例与干净恢复）。
- **模型未建与需实现兜底的**：真实 git 合并细节（改名、合并驱动与 `.gitattributes` 跨文件冲突）、限速与重试退避、墙钟时间与超时报警、多远端、远端门口认人与防伪造说明行。

## 设计要补的（旧版留下的，不再对着现在的内核）

以下第 1–26 条均为停用前的多机同步（`docs/plus/upstream/`）与已替换的旧版队列（`QueueV2`）的历史记录，留作参考，不再对着现在的内核与 `QueueV3`：其中提到的 `queue.request_id`、`asked`（`request/asked.rs`）、`withdrawn_requests`、`if_request`、`rewound_tips`、旧格式请求号、内核兜底重问与 `eventually_leaves` 等均已删掉或移出内核。

旧版多机同步（`docs/plus/upstream/`，已停用）。第 1–9 条都定了，怎么定的见 `docs/plus/upstream/gaps.md` 同号的一条，这里只留和模型的对应：

1. ~~信箱的“只跑一次”记在哪里。~~ 定了：先记后跑、最多一次，中断的报 `aborted`（`gaps.md` 第 1 条）。模型已改，见 `Mail.lean`。
2. ~~请求号只保存 7 天。~~ 定了：内核把请求号永久记在队列条目上，插件按请求号认，先记 `sending` 再送（第 2 条）。模型已改，见 `Reaches.lean`；第 16 条已修，内核侧还有第 17 条。
3. ~~本机原位换版本。~~ 定了：请求号带上版本，是另一个请求（第 3 条）。是模型的前提。
4. ~~本机取消。~~ 定了：转给服务器，晚了报警（第 4 条）。建了（`CounterCancel.lean`），第 19、20 条已修。
5. ~~结果存在哪里。~~ 定了：存在本机 `state.db`（第 5 条）。丢最后写入的情形用 `Cfg.dbLoss` 建了。
6. ~~事件读到哪里记在哪。~~ 定了：位置只当记号（第 6 条）。是模型的前提。
7. ~~本机不落地靠什么。~~ 定了：`aigit.preLand` 加上服务器不收（第 7 条）。见 `server_main_landings`。
8. ~~本机 `main` 分支上的提交服务器并不进去时。~~ 定了：报警并停下，带落地说明行的不收（第 8 条）。见 `server_main_landings`、`local_landing_refused`。
9. ~~服务器主干被 git 退回。~~ 定了：记着见过的服务器主干，本机带着退掉的提交时不送不跟（第 9 条）。见 `no_push_dropped`、`dropped_stays_out`；插件原来的做法和这条有出入，见第 14 条。

旧版队列（已由上面的 `QueueV3` 替换，原 `docs/core/merge.md` 第 4 节已改名为“落地前看结论与排队的后台程序”）：

10. ~~还要等的请求不会自己重问。~~ 定了，已落地：答还要等的程序在等的事办完时自己调 `aigit queue retry`；内核兜底：上次答话已经过了配置时长（默认 10 分钟，0 不兜底）的 `waiting` 请求，命令结束时拉起处理程序，处理程序在每个请求之前把它放回排队、从第一个 hook 重新问。没有命令在跑就不重问。
11. ~~内核的队列没有报警规则。~~ 定了，已落地：按排队时间报警，从排上队到现在超过配置时长（默认 30 分钟，0 不报）还没离开队列，就给它报警，只报一次；不再按“第几次答还要等”报。
12. ~~报警可能报在前面的请求上。~~ 定了，已落地：每个请求各算各的排队时间，报在它自己身上（`eventually_leaves`）。
13. ~~原位换版本会把问的次数清零。~~ 定了，已落地：原位换版本不清零问的次数，排队时间也不重算。模型里换版本是对手每步都能做的事，不再是前提。

多机同步，模型新找出的：

14. ~~接受了退回之后 `seen` 不跟上。~~ 插件原来只在服务器主干包含 `seen` 时才移 `seen`，同步停在拉回之后、跟上之前，或者人 `reset` 之后，第二次退回会被撤掉（`rewind_undone_by_old_seen`、`git_reset_undone_by_old_seen`）。已修：`mainline.rs` 的 `note_server_main` 本机没带着退掉的提交时移到拉回的主干，带着上一次拉回的主干丢掉的提交时（直接 `git reset` 过）退回 `prev`；`aigit upstream reset` 同时设 `seen`；服务器记 `rewound_tips` 并在 `main_in` 拒收，`main_in` 带 `base`，基不在服务器主干上时报 `rewound`。upwire 后 `seen` 删了、只剩一个引用，原来的反例删了（`upstream.md` 删掉的表）；模型照现在的做法证了 `no_push_dropped`、`dropped_stays_out`、`push_keeps_base`、`alarm_before_ref`。
15. ~~`state.db` 丢了 `sending`。~~ 原来 `new` 只认还在排的请求，服务器上那条已经被退回时会再排一次（`db_loss_old_queued_twice`）。已修：内核把请求号永久记在队列条目上（`queue.request_id`），`up/requests/mod.rs` 的 `already_asked_landing` 按请求号认下，不论状态；`sending` 的行还按请求号翻服务器的整个队列。upreq 后没有行了，反例删了，由 `db_loss_queued_once` 排除。
16. ~~`new` 的行只看最后一条请求。~~ 原来删 `state.db` 或丢 `sending` 后被他机盖过且过 7 天会重排。不再适用：客户端没有每请求的行了（upreq），阶段 B 按请求号问服务器（`entry` 带 `request_id`），内核按 `asked` 认得出所有拿到过条目的请求；`db_loss_queued_once` 证了 `state.db` 怎么丢，一个请求最多是一条的请求者、最多一次落地是它要的。原来的反例删了。
17. ~~并进别人那条的请求丢了回答。~~ 原来 `queue.request_id` 只记最先那个请求，回答丢了、那条被退回、过 7 天再排一次。已修：内核 `asked` 永久记下每个拿到这条的请求（`request/asked.rs`），模型里 `entryOf` 先按 `who` 找；`lost_answer_merged_found` 认得出，`Cfg.firstOnly` 放回旧做法作对照（`lost_answer_merged_requeued`、`lost_answer_merged_in_7_days`）；`db_loss_queued_once`、`request_settles` 的前提是 `firstOnly` 关。
18. ~~回退被服务器退回掉以后，收尾判成“撤回了”。~~ 已修，现在在阶段 C（`outcome.rs` `settle_action`）：条目已落、服务器主干上没有这一版、本机主干已跟上时才判撤回；服务器主干上还落着就等，`reset` 后已落地（`rewound_revert_kept_by_check`，不再有开关）。没有一般定理。
19. ~~取消并进了别人那条的请求，那一版照样落地，没人知道。~~ 不再适用：取消只撤这一个请求（`if_request`、`mark_withdrawn`），别的请求者还在、条目照常落，全撤完且没开始才取消（`withdraw_keeps_others`、`cancel_keeps_others`、`merged_cancel_keeps_other`、`merged_all_withdraw_cancels`）。合单的机器自己撤了，它的条目取消是对的。
20. ~~删了 `state.db` 以后，取消 `new` 的行只在本机取消。~~ 不再适用：没有行了，取消总是 `hello` 后按请求号问服务器（`land.rs` `confirm_cancel_on_link`），`cancel_ends_request` 证了服务器答办完后请求哪里都不再活跃。剩下的漏洞见第 21、22 条。
21. ~~过了会话检查的晚写，取消之后进队落地，没人知道。~~ 原来送出的写在取消的 `hello` 之前过了检查、之后才写进内核，取消查不到、本机条目取消，晚写进队落地（`late_write_lands_unseen`）。已修（`59416c13f`）：服务器每台机器一把写锁，查和写在锁里一起做，`hello` 也拿这把锁；取消查不到时内核记进 `withdrawn_requests`，之后这个请求号的 `enqueue` 一律拒。由 `no_unwanted_landing`、`withdrawn_never_requester` 排除；原来的反例改在 `noLock` + `noFence` 下跑。
22. ~~阶段 B 重送已被判太旧的请求。~~ 原来阶段 B 不看 `denials`，记了 `older` 的请求在那一版被退回后又送进队，`pre-land` 不放行、服务器照样落地（`older_resent_lands_denied`）。已修（`6e18bfb0b`）：`send_missing_requests` 有 `denial_for` 的不送。由 `no_unwanted_landing` 排除（`older_not_resent`）；原来的反例改在 `resendDenied` 下跑。
23. ~~清警报的 `client_alarms` 过了会话检查后才写，抹掉新报的 `apart`。~~ 原来查和写之间夹着 `hello` 和一次被拒的推（`alarm_clear_wipes_new_alarm`）。已修（`2a5fa82d0`）：查和写在写锁里一起做。由 `push_alarm_stales_writes`（报出 `apart` 的推换了会话，路上的旧写都过期）、`stale_alarm_clear_refused` 排除（`alarm_clear_kept_by_lock`）；原来的反例改在 `noLock` 下跑。
24. **`serve` 在查过之后被杀，没经服务器的取消之后，孤儿写进队落地。** `serve` 拿着写锁、请求过了会话检查，交给它起的 `aigit request` 子进程写；`serve` 被杀，锁跟着放掉，子进程之后才写。这中间服务器上还查不到这个请求，三种取消都不经服务器、不进 `withdrawn_requests`：下一次同步的阶段 B 再送被判太旧、记 `older`，`pre-land` 凭这条不放行落地（`orphan_lands_after_denial`），或取消阶段凭它直接放行（`orphan_lands_after_denied_cancel`）；同步拿着 `pass.lock` 时来的取消记进 `want_cancel`，阶段 B 查不到，只在本机取消（`orphan_lands_after_wanted_cancel`）。孤儿写落下后请求进队落地，本机条目已取消或不放行。经服务器的取消内核会拒掉孤儿写（`orphan_write_fenced`、`withdrawn_never_requester`）。没有写锁、查和写分两步时一样（`unlocked_lands_after_denied_cancel`）。代码：`server/mod.rs` `handle_in_session`（写锁随 `serve` 进程放掉，子进程照写）、`land.rs` `pre_land_cancel`（有 `denial_for` 即放行，不连服务器）、`up/requests/reconcile.rs` `send_one`（有 `want_cancel` 时 `cancel_local_entry`，不问服务器）。代码已按统一作废入口（`up/requests/mod.rs::retire_request`，全部作废路径与旧格式请求号一律先向服务器发 `cancel {if_request}` 了结后再写 `denials`）改（upfinish），模型待重证。
25. **`server.db` 丢了以后会话号从 1 重来，旧连接的写和新会话撞号。** 旧连接还开着，拿着丢之前的会话号；丢了以后同一台机器 `hello` 又从 1 数起。比较是 `<` 时，号比新会话大的旧写都过（`stale_alarm_after_loss_lt`）；upwire3 改成 `≠` 后挡住这些（`stale_alarm_after_loss_ne`），号正好相等的照样过：旧的清警报抹掉新报的 `apart`（`stale_alarm_after_loss_ne_equal`）。阶段 B 只在本机办的取消靠同步的 `hello` 让路上的写过期，撞号后旧的送出照样写进去，请求落地（`wanted_cancel_lands_after_loss`，`<`、`≠` 都是）。代码：`server_state.rs` `next_session`（没有记录时 `VALUES(?1, 1, ?2)`）、`server/session.rs` `check_session`（只比 `epoch == cur`，不看 `instance_id`）、`up/requests/reconcile.rs` `send_one`。代码已按每次 `hello` 生成随机 128 位会话号取代顺序计数器（`server_state.rs::next_session`、`server/session.rs::check_session`，升级时旧连接一律算过期）改（upfinish），模型待重证。
26. **阶段 B 只在本机办的取消，`canceled` 拒绝丢了以后请求又被送出。** 同步拿着 `pass.lock` 时来了取消，记进 `want_cancel`；阶段 B 在服务器上查不到这个请求，先清 `want_cancel`，再 `cancel_local_entry`：写 `canceled` 拒绝、再经本机链接取消。在写下拒绝之后、本机取消之前断电，`state.db` 丢了后写的拒绝、留下先写的清除：本机条目还在等，`want_cancel`、拒绝都没了，服务器上也没有记录（`withdrawn_requests` 里没有，不是哪条的请求者），下一次同步的阶段 B 把它当成新请求送出，落地（`deny_cancel_lost_unseen`）。阶段 A 经服务器办的取消没有这个问题：服务器记着，下一次同步重写拒绝（`deny_cancel_lost_redone`、`cancel_redone`）。upreq2 之前（`envCancel`）同一处是当场取消，模型里没有这个窗口。代码：`up/requests/reconcile.rs` `send_one`（`clear_want_cancel` 在 `cancel_local_entry` 前）、`up/requests/mod.rs` `cancel_local_entry`（`set_canceled_denial` 后才 `op: cancel`）。代码已按 `retire_request` 先经服务器 `cancel {if_request}` 了结、再在单笔事务（`State::record_settled`）里删 `want_cancel` 并写 `denials` 改（upfinish），模型待重证。
