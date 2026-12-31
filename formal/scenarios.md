# 撤回、恢复、停放、存储和派工的 Lean 验证

Lean 在各模型的前提下证明规则。Rust 测试读取模型给出的动作与预期结果，在临时仓库、工作目录或数据库里执行，核对文件、Git 历史、数据库和命令返回的事实。44 组场景覆盖下面列出的顺序，重放时无需安装 Lean。

## 撤回和重新打开改动（7 组）

按一项改动观察 Git 第一父提交线上的各批记录。假定批次解析正确，每笔落地有唯一的提交号，同一个版本可以有多笔落地。对任意一段已正确核对的历史，从那里往下续算，与从头按每笔落地往后找撤回的结果一致（`resume_from_prefix`）。同一批内先看到撤回或先看到落地都得到相同的生效集合（`batch_order`）。[模型和证明](AigitFormal/Landing/Model.lean)

因已落地关闭的改动，失去原先任意一笔生效的落地就重开。即使该笔的版本还在路上，或同版的另一笔仍然生效，规则也成立（`reopens_iff`）。手动关闭的改动保持关闭。改动开着时，版本早到和晚到的结果一致。历史模型在两笔里只撤一笔时仍保持关闭，`partial_revert` 把两套规则用在完全相同的提交上。见[历史反例](AigitFormal/Landing/Counter.lean)和[内核重放](../crates/aigit-core/tests/shared_r3_core/golden.rs)。

## 工作目录中途退出（10 组）

观察一次无冲突的同步或跟随。假定各路径独立，Git 历史和安装记录可信，分支引用及暂存区各自能一次替换成功。恢复时分别核对文件和暂存区，只回退还等于那次写入值的条目。仍有疑问时保留现场，阻止自动补记和正常发布。最后一次外部编辑后，恢复再中断任意多次、最后跑完，与直接跑完一样（`preserves_edits`、`unsettled_keeps_scene`、`restart_equivalent`）。[模型](AigitFormal/Workdir/Model.lean)和[证明](AigitFormal/Workdir/Safety.lean)

第一笔碰到相关路径的提交只收下一部分，后面再补齐，仍然缺少一次完整收下的证据。另一组对照让两个目录有相同的文件内容，只有收下同伴改动的目录跟随同伴的撤回，独立写出的内容保留。见[场景](AigitFormal/Workdir.lean)和[工作目录重放](../crates/aigit/tests/workdir_golden.rs)。

## 停放、修复和放回（本地 7 组，跨机 1 组）

一次停放过程最多停一次、放回一次。落地必须用判过的原提交，父提交必须仍是当前主干。别人先落地就要重新判，后台补记的版本不能当作修复。合并结果、判定结果和参与人由外部提供。修复失败后，主干和参与人各自的版本都没变就继续等。`eventually_restored` 的前提包括修复已主动发布且稳定、当前组合没有失败记录、最终有一轮可以完成合并、判定和推进。[安全性](AigitFormal/Park/Safety.lean)和[重试条件](AigitFormal/Park/Progress.lean)

同样是在中断后作者发布新版，`recheck` 先重启工作进程，看到参与版本变化，重新检查新版。`in-flight` 先让发出的推进请求完成，主干未动时可以落下原先判过的修复。两组都核对主干上的文件和作者目录里的新版。[放回实现](../aigit-plus/aigit-park/src/restore.rs)和[重放](../aigit-plus/aigit-park/tests/golden.rs)

跨机接收时，多机程序只找本机需要占位的记录，停放插件再扫所有停放。假定两边读同一段历史，停放和放回提交有正确配套的说明行。每个仍需本机占位的编号都要得到成功确认，才能推进主干（`outstanding_requires_hold`）。检查截至回调返回，后续占位过期在范围外。见[接收方证明](AigitFormal/Park/Receiver.lean)。

## Native 存储（13 组）

同一文件的写入依次进行，事件号按顺序分配且不溢出。假定对齐的页头字分别保留旧值或新值，成功同步保住此前写入的数据和文件长度。同步先保存完整帧，再确认字节位置 SYNCED，最后发布事件进度 DURABLE。读者固定的快照不随写入改变，对外交出的事件覆盖完整事务，旧同步晚返回不会调低进度，已交出的事件号仍对应原内容（`pinned_snapshot`、`output_whole_transactions`、`reversed_completions`、`issued_not_reused`）。[模型](AigitFormal/Store/Model.lean)和[证明](AigitFormal/Store/Safety.lean)

每帧用原内容和重开时能读到的内容建模。假定校验能识别内容变化，重复使用原位置前旧内容已经清掉。核对停在第一个缺口，确认范围内损坏就拒绝，成功结果总能对应一次保留完整前缀的重启（`first_gap`、`truncated_rejected`、`recovery_refines_reboot`）。`stale_header_witness` 展示事件已保存而进度落后，`changed_payload_witness` 展示等长替换在水位前后分别被拒绝和丢弃。[恢复证明](AigitFormal/Store/Recovery.lean)

回收时把最后的根和全部事件合为一帧，保留原事件进度。假定同目录改名原子生效，目录同步后新名字持久，旧读者手里的页保持可读。临时文件写到任意位置、已验证、刚换名及目录同步后，重开读到相同的根、事件、进度和可交付内容。旧快照迟到的同步不能把旧位置写进新文件（`pack_observation`、`cut_preserves_observation`、`late_sync_after_compact`）。[回收证明](AigitFormal/Store/Compaction.lean)

重放覆盖进度落后时回收再重启、回收后截断新尾帧与无事件写入。重放用两个句柄固定读者、交错同步、强制同步没有新事件的写入、回退页头、截短文件、改写等长事件，并从修复后的状态继续写入。树的字节编码、实际校验和重用残留由 Rust 测试覆盖，硬件的实际掉电行为是模型前提。见[存储重放](../crates/aigit-store/tests/store_golden.rs)和[掉电组合](../crates/aigit-store/tests/power_cuts.rs)。

## 派工、换机和待办回执（派工 2 组，收件 4 组）

假定同一卡的写入依次生效，执行号唯一，指令次序不会回绕，原进程退出后才交接，接手机核对文件齐全再开工，接收和拒绝只能持久记录一种结果。任意时刻至多一方有权回报结果（`one_executor`）。旧执行结果、旧指令和重复交接失效。等待原进程退出时，新停卡指令会取消交接。仅重启执行、指令未变时，之前排好的换机仍然有效。证明约束回报权，进程是否真的退出由运行环境保证。见[证明](AigitFormal/Delivery/Dispatch.lean)和[任务卡重放](../aigit-plus/aigit-card/tests/handoff/golden.rs)。

在同一目录里跟踪一个收件人的一整条待办，假定回执号唯一。待办换过或会话结束后，旧回执无法结掉新待办。回执确认宿主写出，模型是否读到另需证据。若在宿主写出前后、记回执之前崩溃，两种现场的本地记录相同。仅靠这些记录选择重发次数，无法同时保证不重不漏（`no_exactly_once`）。见[证明](AigitFormal/Delivery/Inbox.lean)、[收件重放](../aigit-plus/aigit-agent/tests/host_receipts/golden.rs)和[已有问题](../docs/issues/2026-12-28-hook-receipt-redelivery.md)。

## 复查和更新

在仓库根目录运行 `formal/check.sh` 编译全部证明并核对文件。下面六条命令运行这五项的 8 个 Rust 测试，停放重放使用 Unix 脚本。装有 `aigit-test` 时，按[测试调度说明](../skills/aigit/SKILL.md#4-统一安排编译和测试)在各命令前加 `aigit test exec --`。

```sh
cargo test -p aigit-core --test all shared_r3_core::golden::
cargo test -p aigit --test main_recovery workdir_golden::
cargo test -p aigit-park --test all golden::
cargo test -p aigit-store --test store_golden
cargo test -p aigit-test-kit --test handoff delivery_golden
cargo test -p aigit-agent --test all delivery_golden
```

修改模型后，在 `formal/` 下运行 `lake build`，再运行 `lake env lean --run Scenarios.lean --write`。核对五份 `*-golden.json` 的差异，再跑证明和对应的重放测试。默认运行 [Scenarios.lean](Scenarios.lean) 只比较文件，遇到差异会报出文件名。
