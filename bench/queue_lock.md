# 队列写锁与连续落地吞吐实测工具

`bench/queue_lock.py` 是独立 Python 3 标准库脚本，按 `docs/plan-local/plan.md` 与 `docs/plan-local/merge.md` 补齐两项实测：
1. 0 / 1 / 32 条等待候选在 `lib` / `no_lib` 两种 Git 模式下的真实 `queue.lock` 持锁时长（基于 Linux `strace`）；
2. 完全无跟踪、每笔提交均经真实 `git` 核验的连续落地吞吐（每秒落地数）。

脚本通过安全隔离加载复用 `bench/queue.py` 的模板构造、环境隔离、快照核验、分位数与机器信息采集，不修改任何产品代码或既有基准脚本。

## 隔离与样本构造

- 全程在 `tempfile.TemporaryDirectory` 内创建独立临时仓库、独立 `HOME`、`XDG_CONFIG_HOME` 与空全局 Git 配置（`GIT_CONFIG_NOSYSTEM=1` + `GIT_CONFIG_GLOBAL`），清空外层 `AIGIT_*` / `GIT_*` 环境变量；退出自动清理，不读取真实仓库、网络、账户或宿主配置。
- **写锁样本**：直接调用 `bench/queue.py` 的 `setup_template_repo` 构造 0 / 1 / 32 条基于 `C0`、主干在 `C1`（强制真实三方合并）、由 `aigit.preLand = bench-hold` 与 `verdict=pending` 稳态驻留队列的候选。双版本对比时，基线与候选各自复制独立副本并默认逐轮交替顺序执行。
- **吞吐样本**：复用同源 `count=0` 模板仓库并移除 `aigit.preLand`，预先构造并 `publish` 多份修改不同文件的 `C0` 版本提交；每轮复制到全新临时仓库，先跑 `tp_warmup` 笔预热落地，再连续计时落地 `tp_landings` 笔。

## `strace` 真实持锁口径与状态机

写锁实测严格使用 `strace -ff -ttt -T -yy`（默认自动探测并启用 `--seccomp-bpf`，可用 `--seccomp auto|on|off` 控制）追踪真实内核事件，**绝不用命令壁钟时间冒充持锁时间**；在非 Linux、缺少 `strace` 或 ptrace 受限时显式报错退出（`--sections throughput` 可脱离 `strace` 单独运行）。

解析器按 Linux **Open File Description (OFD)** 语义还原 `queue.lock` 生命周期：
- **精确获取时刻**：取 `flock(..., LOCK_EX|LOCK_SH) = 0 <dur>` 的返回时刻（`entry_ts + dur`），把阻塞等锁耗时单独记入 `acquire_wait_total_ms`，不混入持锁时长；`LOCK_NB` 返回 `EAGAIN`/`EWOULDBLOCK` 记入 `trylock_failures` 而非持锁。
- **多次上锁**：单次命令内多次获取 `queue.lock`（如 `aigit queue ls --json` 在 1/32 条待审时上锁 2 次）会分别汇总单次命令总持锁（`lock_total_hold_ms`）、最大单段持锁（`lock_max_hold_ms`）以及所有单段持锁分布（`lock_per_acquire_ms`）。
- **复制、继承与最终释放**：完整追踪 `open`/`openat`/`openat2`/`creat`、`dup`/`dup2`/`dup3`、`fcntl(F_DUPFD/F_DUPFD_CLOEXEC/F_SETFD)`、`ioctl(FIOCLEX/FIONCLEX)`、`close`/`close_range`、`unshare(CLONE_FILES)`、`clone`/`clone3`/`fork`/`vfork`（区分共享 `CLONE_FILES` 线程与独立复制子进程）、`execve`/`execveat`（关闭 `FD_CLOEXEC` 描述符）、`exit`/`exit_group`/`+++ exited/killed +++` 以及信号打断产生的 `<unfinished ...>/<... resumed>`；按 `(eff_ts, pid_depth, pid, seq)` 排序后，仅在显式 `LOCK_UN` 或该 OFD 最后一个引用释放时结束区间。
- **样本日志核对（`trace_audit`）**：每次采样都独立统计原始 `strace` 日志中目标 `queue.lock` 的成功 `flock` 次数与 trylock `EAGAIN` 次数，核对与状态机解析结果完全一致、未释放锁为 0、无非预期竞争且持锁不超过追踪壁钟；任一不符即记入 `failures` 并返回非零退出码。

## 负载清单

### 1. 队列写锁负载（`--lock-workloads`）

| 负载 | 实际命令 | 环境 | 预期锁行为与核验 |
|---|---|---|---|
| `queue_ls` | `aigit queue ls --json` | 默认 | `count=0` 为 0 次上锁；`count=1/32` 经非阻塞 `LOCK_EX\|LOCK_NB` 多次上锁（当前实现为 2 次），校验快照与仓库不变 |
| `request_queue` | `aigit request`（`op: "queue"`） | `AIGIT_NO_RUNNER=1` | `count=0` 为 0 次上锁；`count=1/32` 为 1 次 `LOCK_EX\|LOCK_NB`，校验快照与仓库不变 |
| `request_verdict` | `aigit request`（`op: "verdict"` 写 `pending`） | `AIGIT_NO_RUNNER=1` | `0/1/32` 均至少 1 次阻塞 `LOCK_EX` 写入，幂等不改队列状态 |
| `request_enqueue` | `aigit request`（`op: "enqueue"` 新候选） | `AIGIT_NO_RUNNER=1` | 追踪外预 `publish`、追踪内阻塞 `LOCK_EX` 入队建候选、追踪外 `cancel`+`close` 恢复队列与打开改动数 |

### 2. 无跟踪连续落地吞吐负载（`--tp-workloads`）

| 负载 | 实际命令 | 说明 |
|---|---|---|
| `enqueue_land` | 逐笔 `aigit request`（`op: "enqueue"`，`AIGIT_NO_RUNNER=1`） | 含单次进程启动与内核原子落地的持续吞吐 |
| `stream_land` | 常驻 `aigit request --stream` 连续发送 `op: "enqueue"` | 剥离进程启动开销的内核连续落地吞吐（每笔仍执行真实合并、写提交、移动引用与 `Store::done`） |

每轮停表后，均使用纯 `git` 核验：`git rev-list --reverse --first-parent` 提交序列与返回 `candidate` 一一对应、`git log` 核验逐笔父链及 `Aigit-Change`/`Aigit-Version` trailer、`git ls-tree` + `git cat-file --batch` 逐文件核验树内正文，且工作区干净、无意外 `queue.log`。

## 采样开销与局限

- **ptrace 放大效应**：`strace` 拦截系统调用会带来显著开销。即便启用 `--seccomp-bpf`，由于持锁期间会执行大量 SQLite `fcntl` 与松散 Git 对象 `openat`/`close`，Linux/WSL2 下追踪壁钟通常比无跟踪慢数倍至十余倍。每组都会在追踪轮外执行无跟踪探针，直接报告 `untraced_wall_ms` 与 `strace_overhead.wall_ratio`。
- **正确解读方式**：`lock_*_hold_ms` 仅代表同一 `strace` 采样条件下的相对对比、上锁次数、0→1→32 扩展趋势与持锁占比，**不可当作无跟踪生产延迟**；真实壁钟延迟请看 `untraced_wall_ms` 与 `bench/queue.py`，吞吐请看无跟踪 `throughput_cases`。
- **环境与锁类型边界**：写锁追踪依赖 Linux `strace` 及可用 ptrace 权限；当前跟踪 `flock(2)`，若未来某版本改用 `fcntl` 锁操作 `queue.lock`，解析器会显式报错而不是静默忽略。

## 用法

```sh
# 最小轮数同二进制互比（快速验真）
python3 bench/queue_lock.py /abs/path/aigit /abs/path/aigit \
  --counts 0,1,32 --modes lib,no_lib \
  --warmup 1 --rounds 2 --iters 2 --overhead-iters 2 \
  --tp-warmup 1 --tp-rounds 2 --tp-landings 5

# 双版本完整对照（默认 rounds=5, iters=5, tp-rounds=5, tp-landings=20）
python3 bench/queue_lock.py /abs/path/baseline/aigit /abs/path/candidate/aigit \
  --out /tmp/queue-lock-bench.json

# 仅跑无跟踪连续落地吞吐（不依赖 strace）
python3 bench/queue_lock.py /abs/path/baseline/aigit /abs/path/candidate/aigit \
  --sections throughput --tp-rounds 5 --tp-landings 20
```

## 输出 JSON 结构

顶层包含 `ok`、`schema_version`、`measurement_notes`、`environment`（含 `git_version`、`strace_version`、`strace_seccomp_bpf`、`cpu_count`、`loadavg`、`timestamp_utc`）、`config`、`binaries`、`lock_cases`、`throughput_cases` 与 `failures`。

- `lock_cases[]`：每个 `(count, mode, workload)` 报告 `sample_count`、`failed_samples`、`lock_acquires_total`、`lock_count_per_op`、`trylock_failures_total`、`lock_total_hold_ms`、`lock_max_hold_ms`、`lock_per_acquire_ms`、`acquire_wait_total_ms`、`traced_wall_ms`、`untraced_wall_ms`（均含 `sample_count`/`p50_ms`/`p95_ms`/`min_ms`/`max_ms`）、`strace_overhead`、`trace_audit` 及双版本 `comparison`。
- `throughput_cases[]`：每个 `(mode, workload)` 报告 `rounds`、`landings_per_round`、`total_landings`、`verified_git_commits`、`failed_rounds`、`throughput_landings_per_sec`（`sample_count`/`p50`/`p95`/`min`/`max`/`overall`）、`per_landing_ms`、`round_elapsed_ms` 及双版本 `comparison`。
