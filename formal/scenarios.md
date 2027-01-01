# 用 Lean 查找错误并在真程序重放

Lean 分别写出预期结果和程序执行的步骤，枚举中断、重试或操作交错的顺序。保留能触发错误的旧规则，再证明修正后的规则满足哪些条件。枚举结论只涵盖列出的组合，任意长度的结论由相应定理给出。

Rust 和 Go 测试读取模型给出的动作与预期结果，在临时仓库、工作目录或数据库里执行，核对文件、Git 历史、数据库和命令返回的事实。下列 66 组场景重放时无需安装 Lean。

## 撤回和重新打开改动（7 组）

按一项改动观察 Git 第一父提交线上的各批记录。假定批次解析正确，每笔落地有唯一的提交号，同一个版本可以有多笔落地。对任意一段已正确核对的历史，从那里往下续算，与从头按每笔落地往后找撤回的结果一致（`resume_from_prefix`）。同一批内先看到撤回或先看到落地都得到相同的生效集合（`batch_order`）。[模型和证明](AigitFormal/Landing/Model.lean)

因已落地关闭的改动，失去原先任意一笔生效的落地就重开。即使该笔的版本还在路上，或同版的另一笔仍然生效，规则也成立（`reopens_iff`）。手动关闭的改动保持关闭。改动开着时，版本早到和晚到的结果一致。历史模型在两笔里只撤一笔时仍保持关闭，`partial_revert` 把两套规则用在完全相同的提交上。见[历史反例](AigitFormal/Landing/Counter.lean)和[内核重放](../crates/aigit-core/tests/shared_r3_core/golden.rs)。

## 远端清理落地草稿后撤回（5 组）

归属机从现状单中移除改动，接收机已同步到清单所指的主干位置，且看到了清单列出的落地。假定 Git 说明行解析与内核一致，撤回只指向同批或更早的落地。按提交号配对的结果与逐批重算相同（`gitLive_eq`）。即使草稿引用已过期，仍能按落地原因关闭，以后失去其中一笔就重开。归属机尚未见到本机的撤回时，先等它同步。

组合一至两笔落地、首版是否在本机、草稿是否过期、直接推进或合并、三种撤回时机。旧规则在 48 种组合中错了 12 种。两种误关均在本机两个临时中心和一个裸远端复现。修正后 48 种都符合预期。缺少关闭依据或可能有新撤回时，程序按区间合批查询 Git，开销随历史和待关改动数增长。[模型和反例](AigitFormal/Multi/Reopen.lean) · [关闭依据](../aigit-pro/aigit-versions/close.go) · [重放](../aigit-pro/aigit-multi/tests/multi_landing.rs)

## 工作目录中途退出（20 组）

观察一次无冲突的同步或跟随。假定各路径独立，Git 历史和安装记录可信，分支引用及暂存区各自能一次替换成功。恢复时分别核对文件和暂存区，只回退还等于那次写入值的条目。仍有疑问时保留现场，阻止自动补记和正常发布。最后一次外部编辑后，恢复再中断任意多次、最后跑完，与直接跑完一样（`preserves_edits`、`unsettled_keeps_scene`、`restart_equivalent`）。[模型](AigitFormal/Workdir/Model.lean)和[证明](AigitFormal/Workdir/Safety.lean)

第一笔碰到相关路径的提交只收下一部分，后面再补齐，仍然缺少一次完整收下的证据。另一组对照让两个目录有相同的文件内容，只有收下同伴改动的目录跟随同伴的撤回，独立写出的内容保留。见[场景](AigitFormal/Workdir.lean)和[工作目录重放](../crates/aigit/tests/workdir_golden.rs)。

直进到同伴提交前中断，只有分支、原提交、分支变动记录、整个工作目录和相关暂存项都对得上才能继续推进。假定变动记录能辨认分支是否动过。`git reset --soft` 可能留下相同的提交、文件和暂存区，分支变动记录能区分这两种情况（`soft_reset_counterexample`）。

普通文件写到一半时，枚举回退开始前和原内容的每个严格前缀。旧程序在回退刚清空文件时再次中断，随后发布了空文件。现在每次回退都记录实际要写的方向，遇到也可能是用户写的前缀先备份。假定最后一次外部修改后文件仍可恢复，之后反复中断、最终跑完能恢复原文（`retry_restores`）。测试用断点和预置字节模拟 Git 半写，核对原文、备份、暂存区和发布的 Git 对象。[半写证明](AigitFormal/Workdir/Partial.lean)

## 停放、修复和放回（本地 7 组，跨机 1 组）

一次停放过程最多停一次、放回一次。落地必须用判过的原提交，父提交必须仍是当前主干。别人先落地就要重新判，后台补记的版本不能当作修复。合并结果、判定结果和参与人由外部提供。修复失败后，主干和参与人各自的版本都没变就继续等。`eventually_restored` 的前提包括修复已主动发布且稳定、当前组合没有失败记录、最终有一轮可以完成合并、判定和推进。[安全性](AigitFormal/Park/Safety.lean)和[重试条件](AigitFormal/Park/Progress.lean)

同样是在中断后作者发布新版，`recheck` 先重启工作进程，看到参与版本变化，重新检查新版。`in-flight` 先让发出的推进请求完成，主干未动时可以落下原先判过的修复。两组都核对主干上的文件和作者目录里的新版。[放回实现](../aigit-plus/aigit-park/src/restore.rs)和[重放](../aigit-plus/aigit-park/tests/golden.rs)

跨机接收时，多机程序只找本机需要占位的记录，停放插件再扫所有停放。假定两边读同一段历史，停放和放回提交有正确配套的说明行。每个仍需本机占位的编号都要得到成功确认，才能推进主干（`outstanding_requires_hold`）。检查截至回调返回，后续占位过期在范围外。见[接收方证明](AigitFormal/Park/Receiver.lean)。

## Native 存储（13 组）

同一文件的写入依次进行，事件号按顺序分配且不溢出。假定对齐的页头字分别保留旧值或新值，成功同步保住此前写入的数据和文件长度。同步先保存完整帧，再确认字节位置 SYNCED，最后发布事件进度 DURABLE。读者固定的快照不随写入改变，对外交出的事件覆盖完整事务，旧同步晚返回不会调低进度，已交出的事件号仍对应原内容（`pinned_snapshot`、`output_whole_transactions`、`reversed_completions`、`issued_not_reused`）。[模型](AigitFormal/Store/Model.lean)和[证明](AigitFormal/Store/Safety.lean)

每帧用原内容和重开时能读到的内容建模。假定校验能识别内容变化，重复使用原位置前旧内容已经清掉。核对停在第一个缺口，确认范围内损坏就拒绝，成功结果总能对应一次保留完整前缀的重启（`first_gap`、`truncated_rejected`、`recovery_refines_reboot`）。`stale_header_witness` 展示事件已保存而进度落后，`changed_payload_witness` 展示等长替换在水位前后分别被拒绝和丢弃。[恢复证明](AigitFormal/Store/Recovery.lean)

回收时把最后的根和全部事件合为一帧，保留原事件进度。假定同目录改名原子生效，目录同步后新名字持久，旧读者手里的页保持可读。临时文件写到任意位置、已验证、刚换名及目录同步后，重开读到相同的根、事件、进度和可交付内容。旧快照迟到的同步不能把旧位置写进新文件（`pack_observation`、`cut_preserves_observation`、`late_sync_after_compact`）。[回收证明](AigitFormal/Store/Compaction.lean)

重放覆盖进度落后时回收再重启、回收后截断新尾帧与无事件写入。重放用两个句柄固定读者、交错同步、强制同步没有新事件的写入、回退页头、截短文件、改写等长事件，并从修复后的状态继续写入。树的字节编码、实际校验和重用残留由 Rust 测试覆盖，硬件的实际掉电行为是模型前提。见[存储重放](../crates/aigit-store/tests/store_golden.rs)和[掉电组合](../crates/aigit-store/tests/power_cuts.rs)。

## 派工、换机和待办回执（派工 3 组，收件 4 组）

假定同一卡的写入依次生效，执行号唯一，指令次序不会回绕，原进程退出后才交接，接手机核对文件齐全再开工，接收和拒绝只能持久记录一种结果。任意时刻至多一方有权回报结果（`one_executor`）。旧执行结果、旧指令和重复交接失效。等待原进程退出时，新停卡指令会取消交接。仅重启执行、指令未变时，之前排好的换机仍然有效。证明约束回报权，进程是否真的退出由运行环境保证。见[证明](AigitFormal/Delivery/Dispatch.lean)和[任务卡重放](../aigit-plus/aigit-card/tests/handoff/golden.rs)。

接手机已写结果时，枚举 156 条至多三步的操作顺序。旧程序只有一条最短反例，原机先同步新进度，旧执行者按卡号提交结果，转发时借用了接手机的执行号。现在转发前核对报告者的执行号。模型一次跟踪一条在途请求，证明任意次同步、重启、重试或投递后旧执行者都不能覆盖接手机的结果。没有执行号的代写仍需在接收时核对观察到的版本。[转发证明](AigitFormal/Delivery/Relay.lean)

旧底座在同一目录里跟踪一个收件人的一整条待办，假定回执号唯一。待办换过或会话结束后，旧回执无法结掉新待办。回执确认宿主写出，模型是否读到另需证据。若在宿主写出前后、记回执之前崩溃，两种现场的本地记录相同。仅靠这些记录选择重发次数，无法同时保证不重不漏（`no_exactly_once`）。见[证明](AigitFormal/Delivery/Inbox.lean)、[收件重放](../aigit-plus/aigit-agent/tests/host_receipts/golden.rs)和[已有问题](../docs/issues/2026-12-28-hook-receipt-redelivery.md)。

## 新底座送话（6 组）

在同一发送者、键、收件会话和子 agent 下，从旧话等待开始。枚举至多三步，先存新话、退出、重试是旧规则下唯一让调用方已收到成功答复、旧话却仍等着发的最短顺序。现在把新话和被替换的旧话放在同一行写入。假定一次写入中断只留下前缀、重开只读完整行。任意多次中断和重试后，只要新话已在表里，旧话就不会重新排队。已经开始送的旧话按真实回执决定送到或丢弃。[搜索](AigitFormal/Mail.lean) · [证明](AigitFormal/Mail/Model.lean)

核对会话记录期间，旧尝试可能已明确失败，下一次又开始发送。枚举至多四步，旧核对结果迟到时曾把新尝试退回等待或标成查不清。现在用原尝试编号核对。假定在途编号各不相同，同一条发送路径有空间容纳原消息，断线后用同一编号重问取回的消息与回执确认的范围一致。查不清时，另一个编号不能主动重发。

Go 重放在新话首次报告时退出子进程，重开原表，核对每步记录和附话。另测一批写入的每个截断点、多收件人、核对期间撤回或过期、引用未发消息的编号，以及旧核对跨过下一次发送。测试使用临时文件和宿主样例。[消息重放](../aigit-plus/aigit-agent-next/message/golden_test.go) · [存储](../aigit-plus/aigit-agent-next/store/table_test.go) · [迟到核对](../aigit-plus/aigit-agent-next/serve/trace_test.go) · [引用编号](../aigit-plus/aigit-agent-next/say_test.go)

## 复查和更新

在仓库根目录运行 `formal/check.sh` 编译全部证明并核对文件。下面的命令在真程序重放，停放重放使用 Unix 脚本。装有 `aigit-run` 时，按[调度说明](../skills/aigit/SKILL.md#4-统一安排编译和测试)在各命令前加 `aigit run --`。

```sh
cargo test -p aigit-core --test all shared_r3_core::golden::
cargo test -p aigit-multi --test all multi_landing::
cargo test -p aigit --test main_recovery workdir_golden::
cargo test -p aigit-park --test all golden::
cargo test -p aigit-store --test store_golden
cargo test -p aigit-test-kit --test handoff delivery_golden
cargo test -p aigit-agent --test all delivery_golden
go test ./aigit-plus/aigit-agent-next/message -run '^TestMailGolden$'
```

修改模型后，在 `formal/` 下运行 `lake build`，再运行 `lake env lean --run Scenarios.lean --write`。核对七份 `*-golden.json` 的差异，再跑证明和对应的重放测试。默认运行 [Scenarios.lean](Scenarios.lean) 只比较文件，遇到差异会报出文件名。
