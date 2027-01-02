# 自动跟进时在进程内处理普通文件

2027-01-02，卡 1378a497。负责人允许把跟进时的 Git 操作移入进程内。沿用自动跟进程序和原来的写入日志，没有新增长驻程序，也没有改变内核的请求。下面的适用范围和取舍是本次实现选择。

## 下限依赖哪些条件

[上一步](follow-write.md)固定现有外部命令，N 个目录中 K 个能合并写入和刷新时，需要 5N − K 次 Git 启动。允许在进程内实现以后，仍需核对本地文件、写工作目录、安装暂存区、移动分支。每一步能否省掉外部命令，取决于能否在调用者里完成同样的工作。

[FollowInside.lean](../../formal/AigitFormal/FollowInside.lean) 先给出检查条件和反例，再算成功路径的启动数。

- `scan_complete`、`missed_addition`、`skip_excluded`、`forced_add_visible` 要求覆盖新文件和已跟踪文件。只看主干差异、只看暂存区，都会漏掉新增。忽略项也可能已被强制暂存。
- `late_edit`、`checked_only_writes`、`exclusive_creation` 区分第一次扫描和写前检查。若用户抢先创建同名文件，连内容相同也要保留。
- `undo_untouched`、`undo_edited`、`undo_completed_prefix` 说明知道写入范围时如何撤回。`undoing_unwritten_add_loses_file` 给出按整批目标撤回误删用户文件的例子。
- `reuse` 要求真实暂存区原件等于基线、候选暂存区完整等于目标，且安装时核对原件没有变化。否则可能覆盖用户暂存，或把未暂存的修改一并放入。`defer_scratch` 允许延后写副本。`refreshed_boundary` 要求在推进索引时间前读取此前难以分辨的内容。
- `same_tip_wrong_branch`、`both_histories`、`partial_log_retry_duplicates` 检查分支名、旧值、工作目录和共享分支的两份历史。只写一份后直接重试会造成重复。`same_recovery` 说明给定相同候选和相同恢复判断时两条路径结果一致。
- `lower_bound`、`attainable`、`cost` 固定四个步骤中必须交给外部程序的步骤，逐项计数。省去安装时的额外 Git 调用后，每个目录依次还有 3、2、1、0 次启动。这里按原先可合并为一次暂存写入的情形计。另按 `shared_identity`、`unknown_identity`、`batch_cost`，同一来源的缺省姓名和邮箱可以合问一次，每份日志用各自时间。
- `batch_minimum` 还允许各目录情况不同。如果未知身份只能用 Git 查询，查询一次只能得到一个独立来源的结果，并且没有旧答案，整批下限为各目录必须交给外部的步骤总数，加上需要补全的不同身份来源数。先按来源去重达到这个数。允许根据先前答案动态选择下一次查谁也不能再少。这里的身份查询与其他外部操作分开计，已能由外部更新分支直接处理的身份不另计。

证明以文件检查、忽略判断、索引解析和恢复判断可靠为前提。它没有证明 Rust 和 Git 的全部行为，也没有证明最后一次文件检查和改名之间不会发生外部写入。对程序实际行为用下面的对照和并发测试核对。零次外部 Git 启动仍有一个跟进程序和遍历、读写、算内容标识的 CPU 开销。

## 哪些步骤可以复用

1. **确认没有本地修改。** [自动跟进的快照](../../crates/aigit/src/workdir/snapshot/index.rs)读取已有私有索引，首次缺少时用已有准备流程。`git add -A` 只在[逐项检查](../../crates/aigit-git/src/repository/tree/files.rs)通过时省略。私有索引和真实暂存区都要是普通格式，分别从全部条目算出的树都要等于 HEAD。只接受内置库支持的 SHA-1 仓库，索引限 v2/v3，核对校验和、顺序、模式、标记和扩展。逐目录查找可能的新增，已跟踪文件逐项比对文件信息，时间接近或长度记为零的读回内容。对无跟踪后代的目录或额外文件，只认能确认的[正向忽略规则](../../crates/aigit-git/src/repository/tree/files/excludes.rs)。有否定规则或未能确认时仍让 Git 处理。
2. **写入文件。** [计划和原件](../../crates/aigit/src/workdir/write/index_guard.rs)随这次检查传递，不跨目录复用。写入前仍检查挡路的忽略文件。[普通写入](../../crates/aigit/src/workdir/write/checkout_index.rs)限 v2、普通非可执行文件的替换和已有目录下的新增。先检查完整目标树，核对并准备全批内容，逐个写入前再查父目录、属性和原文件。替换用改名，其他硬链接仍指向旧文件。新增用硬链接独占创建。用已打开的文件读取写后信息。检测到部分写入失败时，只把已写路径记入撤回范围。进程突然退出、已写范围未知时，仍按原日志和现场恢复。
3. **安装真实暂存区。** 原件留在内存，确需 Git 编辑时才把旧字节和原时间写入副本。进程内生成的索引采用扫描开始和写入文件时间的较早值。由 Git 写工作目录时，若私有索引格式匹配且重算的整棵树等于计划目标，也能直接采用。否则仍按原计划编辑副本和刷新。提交安装前仍取真实暂存区的锁，比对原件身份、时间、权限和全部字节。用户中途暂存时不覆盖。
4. **移动分支。** [进程内移动](../../crates/aigit-core/src/inside/checkout_ref.rs)只用于自动跟进的附加工作目录、已存在的普通松散分支 `refs/heads/aigit/*` 和两份已有日志。锁住 HEAD 和分支，再查名字与旧值。向共享分支和当前目录 HEAD 日志各追加同一条记录，最后改名。打包引用不使用加锁前的缓存。第一次追加后若出错，交给现有证据和恢复流程判断，不盲目重试。主检出仍交给 Git。
5. **只共用稳定结果。** [同一批目录](../../crates/aigit-core/src/git/tree_changes.rs)共用同一仓库同一对树的比较。缺少身份时，按共享目录和已知姓名、邮箱合并 `git var GIT_COMMITTER_IDENT`，只取姓名与邮箱。按分支或目录变化的配置不走此路。没有把身份跨批缓存，也没有猜邮箱或替用户修改 Git 配置。

特殊索引、属性转换、非 ASCII 文件名、新建目录、删除、模式变化、相关钩子或特殊引用按各步骤的条件交给 Git。关闭内置库时沿用原路径。只有能保持相同结果时才复用。若以后能可靠取得更细的文件变化依据，或能直接复现 Git 补全身份的规则，再考虑减少遍历和最后一次查询。

## Mac 对照

Apple M2，8 核，Git 2.56.1，Rust 1.100.1，release。旧程序源码对应 `bfd7083ee`，新版基于 `8411c7423` 加本次改动。这两份基线的 CLI、内核源码和 Cargo 依赖一致。临时仓库，`PATH=/opt/homebrew/bin:/usr/bin:/bin`，关闭系统配置，隔离全局配置，模拟 10 项传输设置（`GIT_CONFIG_COUNT=10`），`AIGIT_NO_RUNNER=1`、`AIGIT_NO_SERVICE=1`。

[复测脚本](trials/follow_inside.py)只计一轮 `queue run`，Git Trace2 统计启动次数。CPU 为进程和已回收后代的用户与系统时间之和，等候为实际经过时间。每轮逐一核对 26 个目录的 HEAD、修改内容、暂存树、干净状态和应保留的忽略文件，并另测空跑。预热组两版各跑一次后，按旧新、新旧、新旧、旧新交替，取各列中位数。机器上还有其他构建，等候有波动。

| 每个目录和操作 | 每版轮数 | Git 启动 | CPU 秒 | 等候秒 |
| --- | ---: | ---: | ---: | ---: |
| 3,000 个短文件，替换 1 份，身份完整，预热 | 4 | 104 → 0 | 2.863 → 0.806 | 1.943 → 1.287 |
| 3,000 个短文件另含忽略规则和子目录，改 2 份增 2 份，缺邮箱，预热 | 4 | 130 → 1 | 2.599 → 0.755 | 1.445 → 1.229 |
| 3,000 个短文件，替换 1 份，身份完整，每轮重建 | 3 | 104 → 0 | 7.788 → 2.352 | 2.697 → 1.120 |
| 项目 2,999 份文件加 1 份测试文件，替换 1 份，缺邮箱，预热 | 4 | 104 → 1 | 5.447 → 1.638 | 2.750 → 1.523 |

每轮重建组顺序为旧新、新旧、旧新，重新建工作目录，不清系统磁盘缓存。项目组导出 `0cbbb370`，将 `.aigit/config` 改名避免使用项目运行设置。项目组和混合组启用 `core.autocrlf=input`，姓名已知，邮箱由 Git 补全。只有一次启动的各轮，实际命令均是 `git var`。上述各组空跑均为 0 次。项目组整轮 CPU 降低 69.9%，实际等候降低 44.6%。这是所测跟进任务的用量，不能直接推算整机负载或其他命令。
另外用同一批 26 个目录把检查拆开计时，读取索引约 0.001 秒，解析约 0.014 秒，重算树约 0.026 秒，逐项列目录并读文件信息约 0.701 秒，完整检查约 1.350 秒。当时没有共用的批量读取接口，未在 Git 库里另写一份平台代码。文件库拆出后的复测见下。

又取本机日用版 dev.700（`0cbbb370`）的原样副本，沿用相同项目样本、预热和四轮交替顺序与新版直接比较。日用版还会单独调用一次 `update-index` 刷新每个目录。每轮 Git 启动 **130 → 1**，CPU **5.141 → 1.601 秒**（少 68.9%），实际等候 **3.420 → 1.703 秒**（少 50.2%）。两版空跑都没有启动 Git。
最终交付树重新构建 release 后，用同一日用版 dev.700 和同一项目样本复测 4 轮，仍为 Git **130 → 1** 次，CPU 中位数 **4.807 → 1.612 秒**，实际等候 **2.364 → 1.438 秒**。这轮机器负载不同，所以只作为最终二进制复核，不替换前面固定条件下的百分比。

另用 `AIGIT_NO_LIB=1` 在 2 个目录各 20 个短文件上对照。两版每轮均启动 120 次 Git，空跑均为 30 次，逐目录检查一致。未切换本机安装版。

### 复用共用文件库

2027-01-02，卡 089a4021。自动跟进判断工作目录有没有本地改动时，[Git 库](../../crates/aigit-git/src/repository/tree/files.rs)按目录调用[共用文件库](../../crates/aigit-fs/src/platform/disk_entries.rs)。Mac 沿用清理和测试插件的[批量读取](../../crates/aigit-fs/src/platform/disk_entries/macos.rs)，只在这一用途多读状态变更时间、属主、组和执行权限。普通文件核对完整长度和 Git 记录的全部字段。目录、链接等仍单独查，其他系统保持逐项读取。批量读取中途出错时不能凭已读部分判定干净。仍检查新增文件、回读时间接近的内容，写前重新核对原件。

两份 release 都从 `1d3204aaa` 导出到同一临时目录编译，第二份只加这次文件库和 Git 库改动。沿用上面的 M2、工具版本、环境和交替顺序，每组每版 4 轮，表中为中位数。26 个目录都需要补全邮箱，每轮两版都只启动 1 次 Git，空跑均为 0 次。

| 每个目录和操作 | CPU 秒 | 实际等候秒 |
| --- | ---: | ---: |
| 项目 3,000 份文件，替换 1 份 | 1.139 → 1.064 | 1.008 → 1.024 |
| 同一项目重新建样本再测 | 1.177 → 0.986 | 1.042 → 0.975 |
| 3,000 个短文件另含忽略规则和子目录，改 2 份增 2 份 | 0.655 → 0.534 | 0.926 → 0.894 |

合并两组项目样本各 8 轮，整轮跟进 CPU 中位数少约 12.9%，实际等候少约 5.5%。单组等候从多 1.6% 到少 6.4%，不能保证每次都更快。

### 复现

在本仓库根目录执行，`OLD`、`NEW` 分别为两份 release 主程序的绝对路径。每条单独排队。没有依赖用户的日常仓库状态。项目样本只使用导出副本。

```sh
compare_follow() {
    aigit run -- env PATH=/opt/homebrew/bin:/usr/bin:/bin python3 \
        docs/plan-native/trials/follow_inside.py "$OLD" "$NEW" "$@"
}
compare_follow
compare_follow --implicit --mixed
compare_follow --fresh
compare_follow --dirs 2 --files 20 --no-lib
sample=$(mktemp -d)
git archive 0cbbb370 | tar -xf - -C "$sample"
mv "$sample/.aigit/config" "$sample/.aigit/config.fixture"
compare_follow --seed-dir "$sample" --files 1 --implicit
# 只比较批量读取时，OLD 和 NEW 都已在进程内跟进，分别执行下面两条
compare_follow --seed-dir "$sample" --files 1 --implicit --old-inside
compare_follow --mixed --implicit --old-inside
# DEV700 指向日用版原样副本
OLD="$DEV700" compare_follow --seed-dir "$sample" --files 1 --implicit --old-separate-refresh
```

## 验证范围

[启动次数和 Git 行为](../../crates/aigit/tests/speed/follow.rs)覆盖内容转换、同名不同拼写、文件模式、硬链接、忽略规则、强制暂存、显式索引格式、两份历史，以及不同分支使用不同邮箱。[交错和中断](../../crates/aigit/tests/follow_staged/inside.rs)覆盖同时间等长编辑、换分支、锁竞争、打包、恢复、历史只写一份、用户同名新建和中途暂存。原有工作目录和恢复测试继续执行。

```sh
aigit run -- bash formal/check.sh
aigit run -- cargo test -p aigit --test speed --test workdirs --test main_recovery --test spread_follow -- clean_follow_ follow_staged:: index_stat_refresh:: workdir_sync:: branch_advance_races:: main_checkout_unified:: recover_rollback:: recover_unsettled:: write_step_recovery::
```
