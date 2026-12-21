# 内核、CLI 与主干的锁设计

[锁总览](README.md) · [aigit-agent](agent.md) · [实施与验收](implementation.md)

## 内核请求

[Center](../../../crates/aigit/src/center/handle.rs) 已删除进程内全局请求锁。并行执行目录跟随或事件投递时，每个工作线程独立打开中心，自己持有连接和缓存。Native store 串行提交内核写事务，资源锁与 Git 引用旧值检查各自保护对应的更新。

[LockContext](../../../crates/aigit-core/src/platform.rs) 只向工作线程和外部程序传递本调用链需要的锁上下文。回调经 `AIGIT_LOCKS` 识别会等待自己的调用，遇到可识别的自等待立即返回 `nested`。兄弟线程各自打开的目录不应被判成重入。验收见[嵌套调用](../../../crates/aigit/tests/nested_locks.rs)和[并发回调](../../../crates/aigit/tests/follow_parallel_callbacks.rs)。

## 队列与检查

[请求入口](../../../crates/aigit-core/src/request/mod.rs)在 `queue.lock` 下核对主干、执行相应写请求和推进队列。主干提交按旧值更新，外部检查在内核锁外进行，冲突刷新也在释放队列锁后处理。

事件落盘在释放 `queue.lock` 后按水位同步日志。队列锁内的工作也经过缩减。

1. **首次合并锁外预计算**。取 `queue.lock` 前，[prepare_land_merge](../../../crates/aigit-core/src/queue/candidate.rs) 只读预计算候选树。取锁后复核主干、规则与队列，命中时随候选一起提交合并缓存。剩余缓存留在锁外写入。
2. **复用当前配置与规则**。首轮 `pass_locked` 复用开场已经刷新的配置和合并规则。落地时原子删去的 `cand/<id>` 引用记入主干变更，结算时跳过重复删除。
3. **关闭句柄前显式解锁**。[LockGuard::drop](../../../crates/aigit-core/src/platform_locks.rs) 调用 `file.unlock()`，避免多线程进程在 `fork..execve` 窗口内把 `flock` 泄漏到释放之后。

[CLI 派发](../../../crates/aigit/src/queue/checks.rs)以 `runner.lock` 保护短暂的选择，并以条目锁覆盖重读、调用 `pre-land`、重问和写回。不同条目可并发，同一条目仍按原顺序处理。进程退出后后续调用可接手未完成工作。

旧 SQLite 内核把 WAL 自动检查点移到了队列锁外，当时的同机对照见[历史实测](measurements.md#队列持锁时间)。若现有请求无法表达并发前提，列出具体出错顺序、第二个用途和可复用的请求，由主持方按内核接口三问决定。

## 冲突重算

[refresh](../../../crates/aigit-core/src/conflict/refresh.rs) 试取 `refresh.lock`，主动刷新遇忙直接算，顺手补算遇忙让出。合并计算在存储写事务外。写回核对主干与规则，只消费计算开始时已存在的 `stale` 记录，保留后来新增的工作。

下一步比较全仓等待和按输入合并重复计算的成本。试验需覆盖同一对版本、不同主干或规则、迟到的旧计算和单项失败。结果不完整时不能显示成无冲突。若按输入重算造成大量重复，先检查缓存命中和实际计算次数，再决定是否要按键限制并发。

## 分支与主检出

[mirror](../../../crates/aigit/src/mirror/align.rs) 判断主分支位置、普通提交接入和主检出阻挡。[branch::advance](../../../crates/aigit/src/mirror/branch.rs) 负责分支推进。处理主检出时先拿目录锁，必要时再拿 `branch.lock`，按旧值核对引用和相关记录。禁止持分支锁等待目录锁。

跟随线程发现工作树已切到主分支时，在已有目录锁下复用 `mirror::follow_main_checkout`。无主检出、主检出不可达、原生 Git 移动分支和主检出文件有独有修改，都要按[主分支规则](../../core/main-branch.md)处理。当前每轮先尝试对齐，再枚举普通目录，慢主检出的影响需另测。

## 目录写入、只读状态和占位

[工作目录](../../../crates/aigit/src/workdir/mod.rs)对恢复、文件、索引、引用和本地记录使用同一把 `aigit-work.lock`。`followCommand` 可以改变实际文件，因此回调期间仍保持独占。本目录的其他命令可能等待。自动跟随取不到目录锁时先让出，注册瞬时依赖，后续按[双向复查](../follow/scheduling.md)重试。

`status` 的 `open_readonly` 跳过写盘恢复，仍会等待目录锁。在锁内取本地记录、未完成写入、检出位置、主干、追赶状态、分支镜像和 hook 现场，放锁后按已取的提交和记录遍历历史、生成报告。[状态并发回归](../../../crates/aigit/tests/status_lock.rs)在历史遍历时放行同目录的 `land`，核对报告仍对应先前的快照。

`land` 等前台等待入口用进程占位阻止自动写入。等待期间可释放目录锁，恢复时再核对主干、版本和现场。单独执行 `hold --release` 只改变本地占位。若没有新的命令触发，不能保证外部 Git 解锁或占位到期会立即被发现。
