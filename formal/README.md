# 形式化模型

用 Lean 4（`leanprover/lean4:v4.36.0`，见 `lean-toolchain`）写的参考模型，不用 Mathlib。单独检查，不进 `cargo test`（要装 Lean）：

```
cd formal && ./check.sh
```

`check.sh` 先 `lake build`，再用 `Axioms.lean` 列出各条主要定理用到的公理，有 `sorryAx` 就失败，最后核对 `queue-v3-golden.jsonl` 与模型生成的一样，并运行 `verify_queue_v3_golden.py` 按内容模型独立复算每条 `QueueV3` 轨迹。用到的公理只有 Lean 标准的 `propext`、`Classical.choice`、`Quot.sound`。`.lake/` 是构建产物，不进仓库。

## 旧版的（对的是旧版服务器）

从旧版的 `aformal` 原样搬来，对的是旧版服务器（`crates/aigit-server`，现在已经没有了），新内核不能直接用：

- `AigitFormal/Queue.lean`：旧队列的活性 `Queue.eventually_leaves`。按队列顺序验证；有待落地提交时队列不前进；环境超时放回队尾，次数有限；落地恢复连续失败到上限时通知负责人。
- `AigitFormal/Order.lean`：冲突时“谁迁就谁”的次序不成环（`Order.no_cycle`、`Order.someone_free`）。新内核没有这条次序，留着备用。
- `AigitFormal/Parallel.lean`：并行预先验证时，落地的一定是验过的那棵树（`Parallel.safe` 等）。等“一次验证多个候选”要做时再用。

## 多机同步（`AigitFormal/Upstream/`，旧版留下的，不再对着现在的内核）

对应已停用的 `aigit-upstream`（`docs/plus/upstream/`），现留作重做多机参考；模型里的 `request_id`、`asked`、`withdrawn_requests`、`if_request`、`rewound_tips` 等已在格式 2 内核中删掉。模型、定理、前提和没建的写在 [`upstream.md`](upstream.md)。证的是：落地只由服务器做（`Landed.lean`）；信最多跑一次、当前信箱里的不无声地丢、不被杀时会走完（`Mail.lean`、`MailLive.lean`）；本机请求不丢（`Request.lean`）；阶段 B 送出的请求服务器按请求号找得到，退回确实是服务器退的（`Reaches.lean`、`ReachesStep.lean`）；单引用下退回丢掉的提交回不到服务器主干（`Rewind.lean`）；一个改动最多一条在排、每条最多落一次、`state.db` 丢了也不重排（`Once.lean`）；撤回只撤自己（`Withdraw.lean`）；同步过的机器上，服务器的队列不停时每个请求都会结束（`Live.lean`、`LiveRound.lean`）；`pre-land` 放行了取消或不放行的请求不被落地，进了 `withdrawn_requests` 的请求永远进不了队（`no_unwanted_landing`、`withdrawn_never_requester`，`Unwanted*.lean`，见 [`upstream-cancel.md`](upstream-cancel.md)），前提是 `serve` 不在查过之后被杀、`server.db` 不丢（第 24、25 条）。`Counter.lean`、`CounterCancel.lean` 跑出取舍两边和还在的问题。

## 排队的新做法（`AigitFormal/QueueV3/`，对的是 `crates/aigit-core/src/queue/` 与 `docs/core/merge.md`）

照 2026-12-09 定下的新排队做法建模（内核已按此落地，默认级测试 `crates/aigit/tests/queue_golden/` 拿真 `aigit` 程序逐步重放全部 31 条轨迹 / 273 步，验收 #162）：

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

## 多机（`AigitFormal/Multi/`，对的是 `docs/multi/` 与 `docs/plugins/multi-machine.md`）

照 2026-12-10 的新多机方案（`aigit-pro` 系列，哑 git 远端 + 各机照常本机落地 + 同步程序轮转）建模与证明（零 `sorry`、零自定义公理；所有文件按模块拆分，不生成对照轨迹）：

- **模型**（`Types.lean`、`Dag.lean`、`Ancestry.lean`、`History.lean`、`Kernel.lean`、`Model.lean`）：
  - 只增不减的提交有向无环图（0/1/2 父提交，种类含落地、撤回、双父合并提交、普通 git 提交、版本提交）；内容抽象为文件到版本值的确定三方合并函数 `merge3Tree`（能分清并得上/冲突、撤回后能否并上、同版双落内容合一）。
  - 每台机器含机器号、本机主干、改动表（归属/开关/关闭原因/最新版）、本机已知版本、落地请求日志与可随时清空的临时同步状态 `SyncTmp`（不存别处没有的持久状态）；落地记录从主干历史纯函数重算（`computeLandings`），并照“要补的三样”建了带 `shared` 的 `advance`、按主干可达历史认落地与撤回、后到版本补认。
  - 远端含共有主干（仅快进收下）、每台机器带 `seq` 与 `syncedShared` 的现状单（可缺席或 `forgotten`）、版本引用集。
  - 动作按 `docs/multi/` 命名且均为确定纯函数：本机动作（`localPublish`/`localClose`/`localLand`/`localRevert`/`localGitCommit`）、一轮各小步（`syncAsk`/`syncPull`/`syncComputeMerge`/`syncPush`/`syncAdvanceLocal`/`syncReceiveVersions`/`syncCloseChanges`/`syncReenqueueReverted`）与故障（`killSync`/`setOnline`/`resetRemote`/`forcePushRemote`/`forgetMachine`/`staleSheetArrive`/`remoteDirectCommit`），任意两步之间可交错他机动作。
- **不变式与八条性质（全部直接证明）**：
  - `Invariants.lean`、`InvStep.lean`、`InvSync.lean`、`TrunkInv.lean`、`TrunkAdd.lean`、`TrunkMerge.lean`、`TrunkPush.lean`、`TrunkStep.lean`：状态不变式 `BasicInv`/`FullBasicInv`/`TrunkInv`。
  - **1. 共有主干只往后接**（`Safety.lean`）：`step_shared_append_only`、`run_shared_append_only`、`reach_shared_some`——无强推/换空远端时，共有主干每次变化新提交皆为旧提交的后代。
  - **2. 靠拢**（`ConvergeAux.lean`、`Converge.lean`）：`one_round_converges_or_decreases`（不被打断走完一轮主干同步，要么 `m.main = remote.shared`、要么只在本机的未撤回落地数严格减小、要么因本机冲突的普通 git 提交报 `mainConflict`）、`converge_one_machine`、`converge_all_machines`（任意有限台在线未注销机器，有限轮后主干提交号与树内容完全一致，除非某台遇 `mainConflict`）。
  - **3. 落地不丢**（`NoLoss.lean`、`ReenqueueAux.lean`）：`local_landing_stays_in_history`、`landing_live_or_reverted`、`sync_revert_reenqueued_on_converged`——每次本机落地始终留在历史里，要么仍在生效、要么被撤回，且同步程序做的撤回在进入共有主干并靠拢后必为其版本补发一次落地请求。
  - **4. 定局不动**（`Committed.lean`、`CommittedLive.lean`）：`committed_not_in_localOnly`、`committed_not_reverted_by_sync`、`shared_firstParentChain_extends`、`committed_version_stays_live_step`、`committed_version_stays_live_run`——进了共有主干的落地同步程序永不撤回；只要无人手动撤回该版，其版本在共有主干上始终生效（采用修复后的首父步进判活规则，避免同版双落抢输误撤定局）。
  - **5. 重做一轮不多做事**（`Restart.lean`）：`killSync_preserves_persistent`、`sync_revert_not_reenqueued_before_shared`、`sync_revert_not_reenqueued_by_other`、`sync_revert_reenqueued_at_most_once`、`killSync_trunk_steps_idempotent_when_synced`——`killSync` 不丢任何持久状态；同步撤回进共有主干前不补请求、仅创建机补请求、且每次同步撤回对同一版至多补请求一次；已靠拢时被杀重跑幂等。
  - **6. 各台认的一样**（`Safety.lean`）：`cached_landings_eq_computed`、`agreed_landing_records`、`late_version_recovers_landing`——落地记录恒等于主干历史算出的结果；靠拢后两台都有的版本落地记录一致；落地先到、版本后到收下后即补认。
  - **7. 改动的开关跟着它自己的机器**（`Owner.lean`）：`missing_sheet_keeps_open`、`resetRemote_keeps_open`、`stale_sheet_ignored`、`forgotten_closes_all`、`landing_entry_closes_when_live`、`landing_entry_reverted_stays_open`、`change_open_follows_owner`——整张现状单不在或换空远端时不关任何改动；旧 `seq` 现状单被拒；注销即全关；`landing` 在落地生效后关为 `landed`、被撤回时保持打开；已跟上 `syncedShared` 且无未消化撤回时跟随归属机关闭。
  - **8. 一直往前走**（`Live.lean`）：`push_race_progress`——任意列表的机器按任意顺序与任意 `lostAnswer` 标志抢推，只要至少一台就绪，共有主干必严格往前走。
- **小规模穷举补充**（`Exhaustive.lean`）：2 台机器、每台至多 2 次落地，通过内核 `decide`（`micro_interleavings_count`、`exhaustive_alternating_conflict1_decide`、`exhaustive_push_race_conflict1`）加编译期 `#guard` 跑遍 501 条轨迹：5 类场景（2×2 无冲突、1×1 冲突、1×2 连带撤回、同版双落、2×2 混合）× 全部 `C(8,4)=70` 种微步交错（350 条）；连带双撤回全流程每一步 `0..24` 注入 `killSync 0`/`1`/双杀（75 条）；5 场景 × 2 推序 × 4 种 `lostAnswer`（40 条）；`(n0,n1)∈{0,1,2}² × {无冲突,冲突} × 2 轮序`（36 条）。
- **反例**（`Counter.lean`、`CounterQuestions.lean`，全部 `decide`）：
  - 五条必留反例（`Counter.lean`）：`advance_before_push_*`（先动本机主干再推留下孤立合并提交并污染共有主干）；`keep_first_parent_diverges`（各保各的第一父提交线导致双机永不靠拢）；`close_by_version_ref_wipes_on_reset`（按版本引用存在与否关改动在远端换空时误关全部他机改动）；`sheet_without_seq_regresses`（现状单不带 `seq` 时旧单晚到覆盖新版）；`no_reenqueue_loses_collateral`（撤回后不补请求导致连带撤回的落地丢失）。各配正常配置对照。
  - 四个方案待定问题的反例与修复验证（`CounterQuestions.lean`）：Q1 同版双落按旧规则误撤共有定局（`q1_double_land_naive_reverts_shared`）与首父步进修复；Q2 强推后重并回不错认（`q2_force_push_dropped_pushed_back_ok`）与伪造落地/撤回说明行被误认（`q2_forged_*`）；Q3 进共有主干前补请求成环、他机误补请求、同主干去重在主干移动后重请两次（`q3_*`）；Q4 `landing` 永不关、未确认先省去误关、旧现状单碰上他机撤回误关（`q4_*`）。
- **模型证不了的**：真实 git 三方合并的文本/合并驱动结果（模型里 `merge3Tree` 是给定纯函数）、远端限额与推送频率限制、墙钟时间/通知延迟/超时报警、远端认人与把关（伪造说明行需由远端门口挡住）。
- **下一轮带记录时的真程序造法**：每台机器对应一个带独立 `.git/aigit/` 的临时仓库，远端是一个本地裸仓库；`Act` 逐一对应命令——`localPublish`/`localClose`/`localLand`/`localRevert` 调本机 `aigit request`（`publish`/`close`/`enqueue`），`localGitCommit` 在主检出上 `git commit`；`sync*` 对应 `aigit-multi` 注入的细粒度阶段钩子（或带单步选项的测试入口），`killSync` 对应直接丢弃进程内存状态重启，`lostAnswer` 对应推送钩子放行裸仓写入后人为返回传输错误，`resetRemote`/`forcePushRemote`/`staleSheetArrive` 通过替换裸仓目录、强制更新裸仓引用、双远端镜像回放旧现状单造出；状态观测对照各机 `main`、计算出的 `landings`、`changes` 开关与 `reqLog`（从 `queue` 结局核对）。

## 设计要补的（旧版留下的，不再对着现在的内核）

以下第 1–26 条均为停用前的多机同步（`docs/plus/upstream/`）与已替换的旧版队列（`QueueV2`）的历史记录，留作参考，不再对着现在的格式 2 内核与 `QueueV3`：其中提到的 `queue.request_id`、`asked`（`request/asked.rs`）、`withdrawn_requests`、`if_request`、`rewound_tips`、旧格式请求号、内核兜底重问与 `eventually_leaves` 等均已删掉或移出内核。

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

## 下一步

- 已停用的 `aigit-upstream` 不再生成对照文件或重放测试；等以后按外置服务重做多机同步时再另建模型与对照轨迹（见 `docs/plugins/multi-machine.md`）。
