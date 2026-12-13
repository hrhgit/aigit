# 释放占位后追平与受阻原因实测工具

`bench/hold_catchup.py` 是独立的 Python 3 标准库黑盒测量脚本，配套 `docs/plan-local/plan.md` 中“释放后追平”一项。

已有 `bench/collaboration.py` 的 `hold_release_catchup` 场景仅测单一干净目录、接受二进制文件路径而非 `--bin-dir`、`count=1` 自动扩成 2 个目录、不记录追平前后 Git 树，且在未追平时回退调用 `queue run` + `status`。本脚本不修改也不复制既有脚本，直接 `import` 复用 `bench/queue.py` 与 `bench/collaboration.py` 的隔离环境、CLI 调用、Trace2 解析、分位数与 JSON 输出，在 `bench/` 下补齐独立测量能力。

## 隔离与无额外查询边界

- 每次运行在独立 `tempfile.TemporaryDirectory` 内建立真实临时仓库、独立 `HOME`、`XDG_CONFIG_HOME`、`TMPDIR` 与空 `GIT_CONFIG_GLOBAL`（配 `GIT_CONFIG_NOSYSTEM=1`、`GIT_TERMINAL_PROMPT=0`），清空外层 `AIGIT_*` / `GIT_*`；从 `--bin-dir`（及可选 `--compare-bin-dir`）解析 `aigit` 并写入 `PATH` 头部与 `AIGIT_EXE`，不连接任何真实宿主、远端或用户配置。
- **占位期间同伴落地，最后释放后不再落地**：目标目录 `w00` 同时持两个占位（`bench-a`、`bench-b`）。同伴在占位期间落地，再由前台 `queue run` 处理空闲目录，核对占位目录仍停在原位；`count=1` 时真实仅接 1 个工作目录（`aigit dirs` 核验为 1），同伴改动经中心 `publish` + `enqueue` 落地；`count>=2`（如 `8`）由 `w01` 执行真实 `aigit land`，并核验其余空闲目录（`w02..`）全部追平。先释放 `bench-a` 并过边界核验仍落后，再释放 `bench-b`，此后不再发起任何新落地。
- **无额外查询触发追平**：计时的单次安全边界（默认 `--release-mode separate` 的 `aigit publish --catch-up --json`，可选 `--release-mode combined` 的 `aigit publish --release-hold bench-b --catch-up --json`）强制设置 `AIGIT_NO_RUNNER=1` 并核验不产生 `queue.log`。追平前后只用纯 `git` 命令（`rev-parse`、`write-tree`、`diff`、`status --porcelain`、`show`）采集 Git 树、真实索引与工作树状态，不调用额外 `aigit status` / `queue run` / `sync` 触发或补救追平。仅在记录全部结果并完成判定后，于计时外复位目录供下一轮复用。

## 四个场景（未受阻对照与 dirty/暂存受阻）

| 场景（`--scenarios`） | 角色 | `w00` 占位期间构造的本地状态 | 单次边界后的关键断言 |
|---|---|---|---|
| `unblocked_clean` | 未受阻对照 | 干净工作树与干净索引 | `HEAD`、`HEAD^{tree}`、索引树均到达目标主干，`porcelain` 为空，`published` 为空 |
| `unblocked_disjoint` | 未受阻对照 | 修改无关文件 `local_only.txt`，并制造无关路径的暂存独有项 `:staged_other.txt` | 照常追平至目标主干；保留无关本地修改与 `:staged_other.txt`；本地版本安全发布 |
| `blocked_dirty` | dirty 受阻 | 工作区未暂存修改同文件 `peer_hold.txt` 第 8 行（同伴落第 2 行） | 停在原 `HEAD` 与原树，索引树不变，工作区修改不被覆盖；报 `dirty_worktree:peer_hold.txt`；本地版本仍成功发布 |
| `blocked_staged` | 暂存受阻 | 同文件 `peer_hold.txt` 第 5 行写入索引并把工作区还原回 `HEAD`（`HEAD=base, index=mine, wt=base`），另改无关 `local_only.txt` | 停在原 `HEAD` 与原树，索引树与 `:peer_hold.txt` 原样保留，工作区不被覆盖；报 `staged_index:peer_hold.txt`；`local_only.txt` 发布且不泄漏暂存内容 |

## 用法

```sh
# 默认小样本（counts=1,8，modes=lib,no_lib，warmup=1，rounds=2，iters=3）
python3 bench/hold_catchup.py --bin-dir /abs/path/to/target/debug

# 指定子集、合并释放入口或输出文件
python3 bench/hold_catchup.py --bin-dir /abs/path/to/target/debug \
  --counts 1,8 --modes lib,no_lib --release-mode combined --out /tmp/hold-catchup.json

# 双目录对比（基线 vs 候选）
python3 bench/hold_catchup.py \
  --bin-dir /abs/path/to/baseline_debug \
  --compare-bin-dir /abs/path/to/candidate_debug \
  --counts 1,8,16 --warmup 2 --rounds 5 --iters 20 --out /tmp/hold-catchup-ab.json
```

常用参数：`--bin-dir`（必填）、`--compare-bin-dir`（可选）、`--counts`（默认 `1,8`）、`--modes`（默认 `lib,no_lib`）、`--scenarios`、`--release-mode separate|combined`、`--warmup`、`--rounds`、`--iters`、`--order alternate|fixed`、`--out`、`--compact`。

## JSON 输出、未测项与失败口径

- 顶层字段包含 `ok`、`schema_version`、`timing_scope`（`end_to_end`）、`measurement_notes`、`environment`、`config`、`binaries`、`cases`、`not_measured`、`failures`。
- 每个 `(count, mode, scenario)` 报告 `sample_count`、`failed_samples`、`median_ms`（P50）、`p95_ms`（P95）、`min_ms`、`max_ms`、`throughput_ops_per_sec`、`trace2`（计时外单次探针），以及 `observations`（追平率、受阻率、`blocked_reasons`、`published_local_version`、`local_and_index_preserved`、`masked_by_next_landing` 与 `git_trees` 前后汇总及代表样本 `sample_trial`）。
- `not_measured` 显式列出本次未覆盖项（如 `aigit-agent` 宿主回话/轮末链路、未选入的目录规模如 `count=16`、另一 `--release-mode`、额外受阻类型、未提供 `--compare-bin-dir`、小样本口径等）。
- 任何未受阻却未追平、受阻却误移 `HEAD`/损毁索引或工作区、释放后主干意外前进、产生 `queue.log` 或命令报错，均不计入有效延迟样本，如实写入 `failures` 并以退出码 `1` 返回（参数错误返回 `2`）。
