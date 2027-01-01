# 调度与唤醒

[总览](README.md) · [单目录规则](consistency.md) · [实施与验收](implementation.md) · [锁设计](../locks/README.md)

**主干决定历史顺序，工作目录各自消费。** [命令收尾](../../../crates/aigit/src/session.rs)检查是否需要启动 `queue run`，执行者读取真实主干，公布目标并按目录取任务。每个目录可以从当前基线直接追到新目标。

## 启动前合并

[跟进请求](../../../crates/aigit/src/queue/wake.rs)按主干、分支名、最新目录唤醒号、工作种类和本轮最新到期的检查合并。新接入落后目录和锁释放产生定向请求时，在同一事务里更新 `follow_wake`。新到期检查从已有的 `record_due` 索引取到期范围内最大的 `checked`。核对过的老目录逐个退出待办时，同一批请求仍可合并。

启动前只在交接期间拿 `cli/wake-v1/dispatch.lock`。由[后台底座](../../plugins/daemon.md)接手或本地启动，执行者结束时只清自己的登记。主检出对齐时要等外部命令、四个跟进线程都在回调中或即将做落地检查时先让出登记，其他请求可以再次启动。分支锁忙时在最后探测前让出，确保探测后立刻释放的锁也能由下一条命令接手。独立检查仍用原有检查锁，未直接启动跟进的命令自己交付事件。

## 目标和目录状态

[调度库](../../../crates/aigit/src/follow/db.rs)复用 `<data-dir>/cli/state.db`。只有跟随执行者需要理解下面两张表。

| 表 | 字段 | 含义 |
|---|---|---|
| `follow_target` | `id=1, epoch, round, main, config` | 一个目标。重建时换 `epoch`，主干提交或 `aigit.main` 分支名改变时推进 `round` |
| `follow_target` | `inventory_round, inventory_issues` | 最近完成工作树枚举的轮次，以及该轮是否发现不可达/重复/损坏目录号。不能用它推断目录已追平 |
| `follow_dir` | `dir_id, gitdir, checked, poke` | 目录号、管理目录路径字节、上次检查的轮次、可合并的定向请求号 |
| `follow_dir` | `reason, dependency, wait_id` | 本次尝试的阻挡原因。瞬时锁忙另存可复查的依赖和本次等待号 |

`checked == round` 仍可能同时有 `reason=held` 或 `busy`。目录是否吸收这次落地，要读有效基线、Git 历史和未结写入。调度行不赋予写权限。

## 公布、发现和合并

1. [observe](../../../crates/aigit/src/follow/scheduler.rs) 先读已有目标，再读 `refs/aigit/main`。更新时在事务内核对旧目标，有竞争就重新取样。读到同一目标可复用它，后续仍须按轮次复核。
2. 新接入的工作目录写好登记后复查主干。若 HEAD 等于主干，直接登记为当前目标轮次（不唤醒后台）；若已落后主干则只写 `poke`，无需全量扫描即可追平。
3. [run_pass](../../../crates/aigit/src/follow/spread.rs) 仅在新目标轮次（`inventory_round != round`）、上轮登记记有 `inventory_issues`，或显式校准发现暂缓目录尚未追平时才全量枚举工作树。枚举时只选可达且身份唯一的目录，遇重复号排除所有副本并标记 `inventory_issues`；同时按 `is_gitdir_gone` 清理已确认被 Git 删除或换号、且无未处理 `poke` 的失效目录行（临时不可达/移走但 gitdir 仍在的不删）。
4. 当前轮已枚举、无 `inventory_issues` 且无跟进待办时，后台直接跳过暂缓目录的重新扫描。即使漏记检查到期也保留原有等待号，轮末照常复查解锁。手动 `queue run` 会校准暂缓目录。无需重新枚举时，按 `gitdir` 定位收到 `poke` 的目录。
5. 已分页取到一个新接入请求，但本次枚举未见该目录时，重新查登记。仍无法定位则记 `unavailable`，不对旧路径写文件。目标或任务在处理中变了，由条件复核和轮末查询接手。

**目录验证去重**：[open_if_free_matching](../../../crates/aigit/src/workdir/mod.rs) 锁前只做轻量的 `aigit-dir-id` 单读（确保不在未跟踪普通目录创建锁文件），取到 `aigit-work.lock` 后由 [verify_dir_identity](../../../crates/aigit/src/workdir/worktree.rs) 单趟核对中心、工作树配对和目录号，复核开销从约 14 次 `canonicalize` + 10 次读文件降至约 3 次 `canonicalize` + 5 次读文件。

## 分页和并发上限

[绑定的两个查询](../../../crates/aigit/src/follow/db.rs)在同一份 SQLite 读快照上按 `(checked, dir_id)` 升序取数。各有自己的游标，分别走部分索引。

| 条件 | 含义 |
|---|---|
| `poke IS NOT NULL` | 收到定向请求，即使刚检查过同一轮也要再看 |
| `poke IS NULL AND checked < round` | 尚未检查当前目标 |

两边交替取，某边空了用另一边补足。每边最多读 32 行，合成的一页最多交出 32 行。游标只越过实际交出的行。处理期间落到游标后方的更新靠轮末重新查待办发现。

[Batch](../../../crates/aigit/src/follow/spread.rs) 按第一页大小启动至多 4 个工作线程。一个短时进程内互斥量只保护取下一行和翻页。线程取完任务即释放它，自行打开中心句柄，独立处理目录。第一页还剩一个慢回调时，其他线程可以继续取下一页。开启测试暂停或故障注入时走串行路径，验证并发要用真实回调屏障。

命令仍等待自己启动的线程返回，汇总实际推进过的 `brought`。4 个线程都在回调中时，本进程的后续目录会等待。另一个进程仍可独立取任务。当前没有跨进程并发上限。

## 一次目录尝试

1. 核对扫描所得的路径与任务里的路径，按预期目录号调用 [open_if_free_matching](../../../crates/aigit/src/workdir/mod.rs)。锁前轻量核对目录号避免在普通目录建锁，取锁后单趟复核身份，在恢复写盘记录前检查占位。锁忙立即让出。
2. 持有本目录 `aigit-work.lock`，重新核对调度行、目标、主干引用和跟随配置。过期的尝试不再发起新写入。主检出交 `mirror`，普通目录调用 `catch_up_outcome`。
3. 文件写入、索引和引用更新、恢复，以及该目录的 `followCommand` 仍在目录锁内进行。回调只继承本调用链实际持有的锁。整个过程不持调度数据库事务或分页互斥量。
4. 释放目录锁后，按 `epoch, round` 以及目录的 `dir_id, gitdir, checked, poke, wait_id` 旧值条件写回。本次仍有效才推进 `checked` 并清除对应请求。旧结果匹配不到就放弃，不能清除新请求。

## 释放后的双向复查

遇到瞬时锁忙时，登记 `busy` 和等待号。[依赖探测](../../../crates/aigit/src/follow/progress.rs)对目录锁、分支锁试拿即放，对 Git 的索引或引用锁看文件是否消失。探测时已经没有锁也允许复查。依赖记录只用于安排重试。

| 先后 | 补救者 |
|---|---|
| 释放者退出时尚未登记等待 | [FollowRun](../../../crates/aigit/src/follow/walk.rs) 在本轮工作结束后探测已登记依赖 |
| 登记后锁仍忙 | 释放者在正常命令出口复查，或由下一次命令再探测 |
| 两边都发现 | 只对同一 `wait_id` 且尚无新请求的行写 `poke` |

连续没有进展、仅因瞬时锁释放而重试时，单次调用最多追加 4 轮。轮末还会独立检查主干、待办和分支对齐。若同一进程仍在等别的回调，它的轮末复查也会推迟。外部 Git 解锁、进程退出或本地 `hold --release` 不保证触发命令。需要立即校准时显式运行 `queue run`。

## 故障恢复

主干前进后没有通知，下一次命令仍可从真实引用发现变化。目标或目录表缺失时，重新建表、换 `epoch`、重新发现并检查目录，不清除同库其他游标。SQLite 文件损坏引起的读写错误须明确处理。旧数据不迁移。文件、索引、引用之间的中断按[写盘记录](consistency.md)恢复。
