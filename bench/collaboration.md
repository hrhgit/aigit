# 本机并行协作黑盒回放测量工具

`bench/collaboration.py` 是独立的 Python 3 标准库黑盒回放脚本，配套 `docs/plan-local/plan.md` 的“衡量并行协作是否改善”一节，聚焦工作目录侧的并行协作延迟、吞吐、冲突可见性与释放占位后追平表现。

已有 `bench/queue.py` 专测队列读取热路径，不作修改；本脚本直接 `import` 复用其中的参数校验、隔离环境、命令运行、Trace2 解析、分位数汇总与 JSON 输出逻辑（导入前移除 `bench/` 出 `sys.path` 以避免遮蔽标准库 `queue`）。

## 隔离与黑盒边界

- 每次运行在独立 `tempfile.TemporaryDirectory` 内建立隔离的仓库、工作树、`HOME`、`XDG_CONFIG_HOME` 与空全局 Git 配置（`GIT_CONFIG_NOSYSTEM=1` + `GIT_CONFIG_GLOBAL` + `GIT_TERMINAL_PROMPT=0`），清空外层 `AIGIT_*` / `GIT_*` 环境变量，不设远端，不配置真实插件，不启动真实宿主或模型；`status` 查询带 `--no-plugins`。
- 全程只调用公开的 `git` 与 `aigit` 命令（`init`、`connect`、`publish`、`status`、`hold`、`land`、`sync`、`queue run`），不探锁（不做外部 `flock` 轮询），不直接读写 `.git/aigit/` 或工作树内部状态文件。
- 双版本对照时，每个 `(count, mode, scenario, binary)` 在各自独立的临时仓库与工作树中执行（初始提交使用固定时间戳与相同文件内容），按 `--order alternate`（默认）在各轮之间交替执行基线与候选版，同时覆写有库（`lib`）与纯 `git` 进程（`no_lib`，`AIGIT_NO_LIB=1`）两种模式。

## 四个测量场景

所有延迟指标均按**端到端壁钟毫秒**（`timing_scope: "end_to_end"`）报告，并同时给出吞吐（`throughput_ops_per_sec`）、P50（`median_ms`）与 P95（`p95_ms`）。`GIT_TRACE2_EVENT` 进程与 `merge-tree` 计数在计时轮之外单独单次探针采集。

| 场景（`--scenarios`） | 执行方式（`execution`） | 已接工作目录数 | 测量内容与观测项 |
|---|---|---|---|
| `publish_path_seq` | 顺序（`sequential`） | `count`（默认 `1, 8, 16`） | 预热建立全部目录的改动与快速路径信任后，轮流在各工作目录修改各自独立文件并执行 `aigit publish --path <文件> --json`，每轮 `iters` 次。记录耗时、吞吐、`snapshot_modes`（`paths`/`full`）与测后全部文件内容完整性（`content_intact`） |
| `publish_path_conc` | 并发（`concurrent`） | `count`（默认 `1, 8, 16`） | 每轮运行 `ceil(iters / N)` 波（保证每轮不少于 `iters` 次操作），每波用 `threading.Barrier(N)` + `ThreadPoolExecutor(N)` 让 `N` 个目录同时对同一中心执行 `publish --path` 独立文件改动。单次延迟计各自耗时，吞吐按全波总壁钟时间计算，并校验 `content_intact` |
| `conflict_visibility` | 两方顺序（`two_party_sequential`） | `max(2, count)` | 其余 `N-2` 个目录保持活跃的独立改动；`w0` 与 `w1` 交替构造**同文件相邻行**（`adjacent`，第 4/5 行）与**同文件同一行**（`same_line`，同第 5 行）修改，每次探针前先回到无冲突远距行并核验清零（`cleared_before_probe`）。拆开计时两段：第二方 `publish --path shared.txt --json`（响应中是否立即可查）与对方 `status --no-plugins --json`（`peer_status` 及合计时长 `end_to_end_visible`），并统计各类型可见率与 `warning_count` |
| `hold_release_catchup` | 两方顺序（`two_party_sequential`） | `max(2, count)` | `w0` 持两个占位（`bench-a`、`bench-b`），`w1` 改动并落地 `peer_hold.txt`（`land` 配合 `AIGIT_NO_RUNNER=1` + 前台 `queue run` 同步铺开，避免后台进程竞态），核验其余空闲目录追平而 `w0` 仍落后；先释放 `bench-a` 并核验过边界仍不追平；再执行**最后一次** `hold --release bench-b`，**不发下一笔落地**，对 `w0` 执行下一次安全边界 `publish --catch-up --json` 并计时。若仍未追平，再以显式 `queue run` + `status` 复核（仍无下一笔落地）。断言主干未前进（`masked_by_next_landing == 0`） |

### 口径说明

- **两方场景与 `count=1`**：冲突可见性与占位释放追平需要至少两个工作目录，传入 `count=1` 时自动使用 `connected_workdirs=2` 作为最小两方基线，在输出中同时标明 `count` 与 `connected_workdirs`。
- **基线“未追平”作为观测报告**：改造前基线中，`hold` 期间跳过目录仍推进 `spread_seen`，释放占位后的 `publish --catch-up` 与显式 `queue run` 不会在无新落地时自动追平同伴修改。脚本将此记入 `observations.not_caught_up`（`caught_up_rate: 0.0`），不视为致命失败，不影响其余场景继续运行；每轮结束后仅在仍落后时于计时外用 `aigit sync` 复位 `w0`，以便下一轮从一致状态开始。
- **不启动真实插件与宿主**：`conflict_visibility` 的两段分别为公开 CLI 的第二方 `publish --path` 与对方 `status --no-plugins`，不包含外部 agent 宿主或插件进程开销。`hold_release_catchup` 预热上限为 1 次试跑，以控制高目录数下的额外落地成本。

## 用法

```sh
# 单版本小样本自验
python3 bench/collaboration.py /abs/path/to/aigit \
  --counts 1,4 --warmup 1 --rounds 2 --iters 2

# 双版本正式对照（默认：counts=1,8,16，modes=lib,no_lib，warmup=5，rounds=5，iters=20，交替顺序）
python3 bench/collaboration.py /abs/path/to/baseline/aigit /abs/path/to/candidate/aigit \
  --out /tmp/collab-bench.json
```

常用参数：
- `baseline [candidate]`：基线（必填）与候选版（可选）`aigit` 的绝对路径。
- `--counts 1,8,16`：已接入工作目录数列表（正整数 `>= 1`）。
- `--modes lib,no_lib`：Git 访问模式。
- `--scenarios publish_path_seq,publish_path_conc,conflict_visibility,hold_release_catchup`：场景子集。
- `--warmup N` / `--rounds N` / `--iters N`：预热次数、轮数、每轮操作数。
- `--order alternate|fixed`：双版本轮次顺序（默认按轮交替）。
- `--out PATH` / `--compact`：写出 JSON 文件 / 单行输出。

## 输出 JSON 结构

顶层字段与 `bench/queue.py` 对齐：`ok`、`schema_version`、`timing_scope`、`measurement_notes`、`environment`（平台、Python/Git 版本、CPU、机器负载、UTC 时间）、`config`、`binaries`（路径与含提交号的 `--version`）、`cases` 与 `failures`。

`cases` 每项对应一个 `(count, mode, scenario)`，除元信息（`count`、`connected_workdirs`、`mode`、`scenario`、`execution`、`timing_scope`）外，包含 `baseline`（双版本时另含 `candidate` 与 `comparison`）：

- 通用指标：`sample_count`、`failed_samples`、`median_ms`（P50）、`p95_ms`（P95）、`min_ms`、`max_ms`、`samples_ms`、`throughput_ops_per_sec`、`trace2`。
- `publish_path_*` 的 `observations`：`snapshot_modes`、`content_intact`。
- `conflict_visibility` 另含 `peer_status`、`end_to_end_visible` 耗时汇总，以及 `observations`（`total_probes`、`cleared_before_probe`、`warning_count`、`adjacent`、`same_line`、`overall_visible_rate`）。
- `hold_release_catchup` 的 `observations`：`trials`、`stayed_behind_while_held`、`idle_peers_caught_up`（`connected_workdirs < 3` 时为 `null`）、`stayed_behind_after_first_release`、`caught_up_on_publish_catch_up`、`caught_up_on_publish_catch_up_rate`、`caught_up_on_queue_run`、`caught_up_without_next_landing`、`caught_up_rate`、`not_caught_up`、`masked_by_next_landing`、`blocked_reasons`。
- 双版本 `comparison`：含 P50/P95 延迟差值与百分比、吞吐差值与百分比、`trace2` 进程数差值，以及冲突可见率/追平率差值。
