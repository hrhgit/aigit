# 内核队列热路径实测工具

`bench/queue.py` 是独立 Python 3 标准库脚本，用于量化对比 `docs/plan-local/plan.md` 与 `docs/plan-local/merge.md` 中 0 / 1 / 32 条等待候选下的队列读取温热性能、Git 进程数与 `merge-tree` 次数。

## 隔离与数据构造

- 每次运行只在临时目录（`tempfile.TemporaryDirectory`）内创建独立仓库、独立 `HOME`、`XDG_CONFIG_HOME` 与空全局 git 配置（`GIT_CONFIG_NOSYSTEM=1` + `GIT_CONFIG_GLOBAL`），并清空外层 `AIGIT_*` / `GIT_*` 环境变量；退出时自动清理，不接触真实用户中心、全局配置、agent 宿主或远端。
- 构造步骤仅使用真实 `git` 指令与 `aigit` CLI/JSON（`protocol: 2`）：
  1. 以 SHA-1 初始化临时仓库，在 `main` 上先提交基础提交 `C0`，再推进一笔主干改动提交 `C1`（`aigit init` 启动于 `C1` 并执行一次 `aigit queue run` 对齐稳态）。
  2. 设置 `aigit.preLand = bench-hold` 与 `aigit.reaskAfter = 0`。
  3. 构造 `N`（默认 `0, 1, 32`）条基于 `C0` 的独立文件版本提交，经 `publish`、`enqueue` 与 `verdict(decision="pending")` 留在队列中。因为 `base(C0) != main(C1)`，每条候选都需要真实三方合并而非平凡捷径，且每条均有确切的 40 位十六进制 `candidate` 提交号。
  4. 构造完成后先连续两次 `aigit queue ls --json` 核验候选列表、提交号与 `attempts` 不漂移，且无后台 `queue.log`。
- 对照两版二进制时，每个 `(count, mode, binary)` 各自复制同一份模板仓库，避免两版之间互相改写 `state.db` 或缓存。

## 口径与三类读取负载

所有耗时均按**端到端壁钟毫秒**（`timing_scope: "end_to_end"`）报告，不伪装成内核锁内时长：
- 在不修改内核的前提下，外部无法直接采集 `queue.lock` 实际持锁时长；且 `op: "queue"` 的 `opening_reconcile_unlocked` 使用非阻塞 `try_take_lock("queue.lock")`，外部轮询 `flock` 可能撞锁导致跳过 `pass_locked`、造成误测，因此明确不做外部锁探针。

脚本覆盖三种队列读取路径（可通过 `--workloads` 筛选）：

| 负载 | 实际命令 | 环境 | 含义 |
|---|---|---|---|
| `queue_ls` | `aigit queue ls --json` | 默认（不设 `AIGIT_NO_RUNNER`） | 普通真实 CLI 读（含 `prepare_with_align` 与 `finish`） |
| `request_queue` | `aigit request`（`{"protocol":2,"op":"queue"}`） | `AIGIT_NO_RUNNER=1` | 单次内核 JSON 读（剥离 `mirror::align` 与 `probe_queue_work`） |
| `stream_queue` | `aigit request --stream`（逐行 `op: "queue"`） | `AIGIT_NO_RUNNER=1` | 温热常驻进程读（去除起进程与开库开销，每次仍执行 `Store::done()` 清单次缓存，最接近内核热路径） |

- 每种负载同时覆盖有库（`lib`）与纯 `git` 进程（`no_lib`，即 `AIGIT_NO_LIB=1`）两种模式。
- `GIT_TRACE2_EVENT` 统计在计时轮之外单独单次运行，不混入耗时；其中 `merge_tree_processes` 为 `git merge-tree` 进程数，`merge_tree_ops` 为 `incore_nonrecursive` 合并操作次数（区分 `--stdin` 批合并）。`stream_queue` 通过干净运行 2 次请求与 1 次请求相减得到单次温热请求增量。
- 每次采样都会在停表后核验返回 JSON 的 `ok`、条目数、确切 `candidate` 提交号、`attempts` 与 `state`；每组结束后核验 `refs/aigit/*`、`refs/heads/main`、工作区干净及未生成 `queue.log`。任意异常记入 `failures` 并以非零退出码返回。

## 用法

```sh
# 单版本快速自检（小样本）
python3 bench/queue.py /abs/path/to/aigit --warmup 1 --rounds 2 --iters 5

# 双版本正式对照（默认：counts=0,1,32，modes=lib,no_lib，warmup=5，rounds=5，iters=20，交替顺序）
python3 bench/queue.py /abs/path/to/baseline/aigit /abs/path/to/candidate/aigit --out /tmp/queue-bench.json
```

常用参数：
- `--counts 0,1,32`：等待候选条数列表。
- `--modes lib,no_lib`：Git 访问模式。
- `--workloads queue_ls,request_queue,stream_queue`：测试负载子集。
- `--warmup N` / `--rounds N` / `--iters N`：预热次数、轮数、每轮采样次数。
- `--order alternate|fixed`：双版本轮次顺序（默认每轮交替 `A/B` 与 `B/A`）。
- `--out PATH` / `--compact`：额外写入 JSON 文件 / 输出单行 JSON。

## 输出 JSON 结构

顶层字段包括 `ok`、`schema_version`、`timing_scope`、`measurement_notes`、`environment`（平台、Python/Git 版本、CPU、负载、UTC 时间）、`config`、`binaries`（路径与 `--version`）、`cases` 与 `failures`。

`cases` 每项对应一个 `(count, mode, workload)`，包含 `baseline`（以及双版本时的 `candidate` 与 `comparison` 差值）：
- `sample_count`、`failed_samples`、`median_ms`、`p95_ms`、`min_ms`、`max_ms`、`samples_ms`
- `trace2`：`git_processes`、`merge_tree_processes`、`merge_tree_ops`、`git_commands`
