# 跟进时合并暂存写入与刷新

2027-01-01，卡 d79cce0c。[前一次计量](follow-cost.md)把五个写入步骤各算一次外部 Git。现在普通目录只替换一个已跟踪文件时，改暂存条目和刷新文件信息共用一次调用。保留原来的写入日志与检查顺序。

## 五步各自做什么

普通跟进在目录锁内执行。以下只计成功路径中需要 Git 的五步。额外的忽略检查、文件转换程序、冲突、回退和主检出另计。

| 步骤 | 写到哪里 | 锁、失败与恢复 |
| --- | --- | --- |
| 1. `add -A` | 临时索引和对象库，收集本地改动 | Git 锁临时索引，成功后才采用快照。失败不开始写工作目录。先用快照和来路决定能否跟进，另存真实暂存区原件。 |
| 2. `read-tree -m -u` | 工作目录和私有快照 `aigit-index` | 先记文件写入意图，Git 锁私有索引。转换失败或中断可能已写部分文件，按日志核对实际内容。主检出另有提前取真实索引锁的路径。 |
| 3. `update-index -z --index-info` | 独立的 `aigit-index.edit.*` 副本，先删后写 | Git 锁副本。失败停止安装。不能直接采用上一步的快照，它可能含用户尚未暂存的内容。 |
| 4. `update-index -q --unmerged --ignore-submodules --refresh` | 同一副本的文件信息 | Git 锁副本，刷新允许脏文件。失败时真实索引仍未安装。分离索引另核对布局。 |
| 5. `update-ref` | 分支或 HEAD 与引用日志 | 安装后重查 HEAD 和分支，先保存移动意图与证据，Git 锁引用并核对原值。移动失败或被抢先时，按实际提交和日志判定结果。 |

第 4 步和第 5 步之间取 `index.lock`，比对原件身份、时间、权限和全部字节。原件有变就停止。先准备 `aigit-index.install`，再记回退条目，最后原子改名。中断时准备文件还在，说明尚未安装。安装后若有新提交已收下改动，按实际历史判定。无法判定时保留现场。[恢复细节](../core/workdir.md)

## 合并条件与下限

[实现](../../crates/aigit/src/workdir/write/apply.rs)只在自动跟进、普通索引重算的树等于基线、恰好替换一个已有普通文件时采用 `git update-index --cacheinfo <模式>,<对象>,<路径> -q --unmerged --ignore-submodules --refresh`。目标条目来自已核对的计划。刷新只检查工作目录，用户这时又改文件也不会把新内容暂存。没有用 `--add` 或 `--replace`。新增、删除、多路径、特殊索引、手动同步、回退和关闭内置库仍走原路径。空清单只刷新。

Git 2.56.1 实测 `--index-info` 后接 `--refresh` 返回 129，要求前者排在最后。先刷新再写会让新条目缺少文件信息。把整批清单搬到命令参数会受系统参数长度限制，且要处理删除与文件目录互换，卡 d79cce0c 选择保留原来的 NUL 分隔输入。若有同样支持长清单、先删后写再刷新的接口，可重新核对合并条件。

[Lean 模型](../../formal/AigitFormal/FollowWrite.lean)用一个受影响路径表示文件、真实索引、HEAD、写入日志、私有条目与刷新结果。它假定两种调用得到相同目标条目、观察到同一份文件，且失败时停止安装。Git 的实际行为另行对照。模型把日志判定结果作为输入，完整判定见[恢复代码](../../crates/aigit/src/workdir/write/step_verdict.rs)。

- `private_cut`、`same_result`、`whole_step`、`failed_edit` 证明两次私有写入之间的中断不改变可恢复现场，合并后成功和失败传给后续步骤的结果相同。
- `dirty_never_staged`、`concurrent_stage`、`concurrent_head`、`keep_user`、`recovery_repeat` 检查再次编辑、原件核对失败、分支先移动、回退保留其他值和重复恢复。
- `files_need_intent`、`snapshot_not_index`、`ref_needs_install` 给出省掉其余边界的反例。先记文件意图，区分快照与真实暂存区，先完成安装再移动分支。
- `least`、`attained`、`total` 枚举五步间的四处边界。固定现有外部命令，保留上述三处检查，每次调用只能覆盖相邻步骤。N 个全部需要五步的目录，K 个可合并时下限是 **5N − K**。改用进程内写入或可在一次调用里执行上述检查的新接口时需重算。
- `cpu` 证明其余开销相同时，只有合并调用的 CPU 小于原两次之和才会省。启动次数不能给出 CPU 秒数的绝对下限。继续减少 CPU 要改变剩余的扫描、文件转换、索引处理或引用更新成本，并按同一输入复测。

## 验证

Mac，Git 2.56.1。用同一份源码改动前后的 release 程序，按旧新、新旧、旧新顺序各跑三轮。每轮新建隔离仓库，26 个目录只改一个文件。无额外宿主配置，关闭后台自动运行。只计 `queue run`，Trace2 统计 Git 启动，CPU 取子进程用户和系统时间之和。每轮核对全部 HEAD、文件、暂存树和干净状态。下表为中位数。

| 每目录文件数和条件 | 每版轮数 | Git 启动 | CPU 秒 | 等候秒 |
| --- | ---: | ---: | ---: | ---: |
| 1，新建 | 3 | 130 → 104 | 1.174 → 0.957 | 1.055 → 0.956 |
| 3,000，新建 | 3 | 130 → 104 | 7.691 → 8.055 | 2.910 → 3.303 |
| 3,000，同一批目录预热 | 4 | 130 → 104 | 2.434 → 2.065 | 1.423 → 1.199 |

每轮少了 26 次 `update-index`。新建 3,000 文件的 CPU 上升约 4.7%，三轮范围为旧版 6.606～8.187 秒、新版 6.698～8.981 秒。预热对照先各跑一次，再按旧新、新旧、新旧、旧新交替。每轮把同一文件改成不同的等长内容。整轮 CPU 降低约 15.1%，其中 `update-index` 的 Trace2 耗时之和从 0.657 降到 0.390 秒。这项耗时包含并发重叠。

另只测 Git，固定同一个 3,000 文件工作目录，每次复制同一份原索引，计时只含写条目与刷新，核对 `diff-files` 和索引字节。每轮各 26 次，交替次序共八轮，CPU 中位数 0.625 → 0.449 秒，八轮均降低。新建目录的整轮波动原因未确定。

另测 SHA-1 和 SHA-256、三种路径（普通、含前导短横线和逗号及制表符与换行、中文含空格）、五种情况（干净、再次编辑、缺文件、索引锁被占用、可执行模式）。30 组旧新退出码、完整索引字节和 `ls-files --stage --debug -z` 一致。锁被占用时两边都失败，原件保留。

Lean 4.36.0 构建通过，21 项 `FollowWrite` 公理核对通过，无 `sorryAx`。Rust 开发版、release 构建及格式检查通过。常规和 `AIGIT_NO_LIB=1` 各运行 95 项定向测试，后者的速度用例按原条件提前返回。另在关闭内置库的三个目录上用两版 release 实测，均启动 158 次 Git，其中 6 次 `update-index`，文件、HEAD、暂存树和干净状态均一致。新增[写完文件后再次编辑](../../crates/aigit/tests/follow_staged/races.rs)和[启动次数](../../crates/aigit/tests/speed.rs)回归。

本机安装版用 `aigit run` 排队。未跑全仓和其他系统，未替换安装版。

```sh
aigit run -C formal -- lake build AigitFormal
aigit run -C formal -- lake env lean Axioms.lean
aigit run -- cargo test -p aigit --test speed --test workdirs --test main_recovery -- clean_follow_needs follow_staged:: index_stat_refresh:: workdir_sync:: branch_advance_races:: main_checkout_unified:: recover_rollback:: recover_unsettled:: write_step_recovery::
```
