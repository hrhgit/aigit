# 冲突可见性与真实相关工具回执测量工具

`aigit-plus/aigit-agent/bench/conflict_latency.py` 用 Python 3 标准库测量冲突出现后相关工具收到回执的耗时。每组二进制在各自的隔离仓库中测量。Claude Code 调用 `aigit-agent-claude hook <事件>`，Codex 调用 `aigit-agent-codex hook <事件>`。`agy` 和 `dsh` 调用 `aigit-agent hook <宿主> <事件>`。

本脚本不重复造基础设施，直接复用：
- `bench/collaboration.py` 与 `bench/queue.py` 的隔离环境构造、工作区初始化、JSON CLI 调用、Trace2 解析、分位数汇总（P50 / P95）与 JSON 输出；
- `aigit-plus/aigit-agent/bench/hookbench.py` 的随包宿主 hook 事件样例（`claude`、`codex`、`agy`、`dsh`）。

## 隔离边界

- 每次运行在独立 `tempfile.TemporaryDirectory` 内为每组二进制建立各自隔离的 `HOME`、`XDG_CONFIG_HOME`、`TMPDIR` 与空全局 Git 配置（`GIT_CONFIG_NOSYSTEM=1` + `GIT_CONFIG_GLOBAL` + `GIT_TERMINAL_PROMPT=0`），清空外层 `AIGIT_*`、`GIT_*` 及宿主环境变量，仅将当前待测目录置于 `PATH` 最前并显式设置 `AIGIT_EXE`。
- `claude` 和 `codex` 的适配程序绝对路径仅在临时仓库的 `aigit-agent.host.claude.path` 和 `aigit-agent.host.codex.path` 分别登记。`AIGIT_AGENT_BIN` 指向同组的 `aigit-agent`。静态 hook 载荷不连接真实宿主进程、账户或远端仓库，不修改用户仓库或配置。
- 全部耗时均为端到端壁钟毫秒（`timing_scope: "end_to_end"`），不含等待人或模型的时间；不直接读写内部状态文件。

## 测量流程与口径

默认覆盖 `counts=1,8,16`、`modes=lib,no_lib`、`hosts=claude`（可选 `claude,codex,agy,dsh`）、`warmup=5`、`rounds=5`、`iters=20`，双版本默认按轮交替（`--order alternate`）。

### `count = 1`：单目录无冲突对照（`role: "no_conflict_control"`）

仅接入 1 个工作目录 `w00`（`connected_workdirs=1`），无并发同伴冲突，每轮依次验证并计时：
1. `publish_visible` / `status_query`：`w00` 修改并发布 `shared.txt` 及查询 `status --no-plugins`，核验无冲突；
2. `unrelated_read` / `unrelated_edit`：在 `w00.txt` 上调用 `post_read`、`post_edit` hook，核验静默无打扰；
3. `agent_reply`：在 `shared.txt` 上调用相关工具 `post_edit` hook（`agy` 含后续 `PreInvocation`），核验零误报并记录无冲突基线耗时。

### `count >= 2`（含 `8`、`16`）：两段冲突可见性与真回执（`role: "conflict_delivery"`）

接入 `count` 个工作目录。`w00` 先开启改动，`w01` 后开启改动并初始化宿主会话，其余 `count - 2` 个目录保持活跃的独立文件改动。每次探针交替构造**同文件相邻行**（`adjacent`，第 4/5 行）与**同文件同一行**（`same_line`，同第 5 行）冲突。

| 阶段 / 指标字段 | 实际执行动作 | 正确性核验 |
|---|---|---|
| 前段 `publish_visible` | `w00` 发布冲突行后，`w01` 修改冲突行并执行 `aigit publish --path shared.txt --json` | 返回 40 位提交号且 `status.conflicts` 立即含 `w00` 与 `shared.txt` |
| 前段 `status_query` | `w01` 执行 `aigit status --no-plugins --json`（与上项合计记为 `conflict_queryable`） | 核验 `status.conflicts` 可查到同冲突 |
| 无关工具 `unrelated_read` / `unrelated_edit` | `w01` 分别触发 `w01.txt` 的读与写 hook（`agy` 补 `PreInvocation`） | 冲突在途且尚未告知，两项回复均须为空（无打扰） |
| 后段 `agent_reply` | `w01` 继续修改冲突行 `shared.txt` 并触发宿主 hook（`agy` 计 `PostToolUse` + `PreInvocation`） | 须返回宿主原生格式的非空冲突回话，点名 `shared.txt` 与同伴目录（`w00`），与 `publish_visible` 之和记为 `end_to_end_delivery` |
| 解冲突 `resolve_edit` | `w01` 修改 `shared.txt` 移至非冲突行并触发宿主 hook，再查 `status --no-plugins` | 回话须为空且中心冲突清零，下一轮须能重新送达新冲突 |

此外，每组测后在计时轮之外单独执行：
- 一次带 `GIT_TRACE2_EVENT` 的后段探针（写入 `agent_reply.trace2`）；
- 一次**未曾告知即直接修改解冲突**验证（`direct_resolve_silent`）：构造未送达的冲突后直接修改解冲突并跑相关工具 hook，验证即使此前从未触发过 `told` 去重也无误报；
- 核验 `refs/aigit/main` 未意外推进（`main_unchanged`）。

## 用法

```sh
cargo build --locked -p aigit -p aigit-agent -p aigit-host-claude -p aigit-host-codex

# 单组二进制快速自检（覆盖 1 目录对照和 8 目录冲突，lib 与 no_lib）
python3 aigit-plus/aigit-agent/bench/conflict_latency.py /abs/path/to/bin_dir \
  --counts 1,8 --modes lib,no_lib --warmup 1 --rounds 2 --iters 4

# 覆盖全部四家随包宿主事件样例
python3 aigit-plus/aigit-agent/bench/conflict_latency.py /abs/path/to/bin_dir \
  --counts 1,8 --hosts claude,codex,agy,dsh --warmup 1 --rounds 1 --iters 2

# 两组二进制正式对照（默认：counts=1,8,16，modes=lib,no_lib，warmup=5，rounds=5，iters=20，交替顺序）
python3 aigit-plus/aigit-agent/bench/conflict_latency.py \
  /abs/path/to/baseline_bin_dir /abs/path/to/candidate_bin_dir \
  --out /tmp/conflict-latency.json
```

常用参数：
- `baseline [candidate]` 指向包含 `aigit` 与 `aigit-agent` 的目录（必填基线，可选候选版）。每组还需提供所选宿主的独立程序，`claude` 需要 `aigit-agent-claude`，`codex` 需要 `aigit-agent-codex`。
- `--counts 1,8,16`：工作目录数列表（`>= 1`，`1` 为单目录无冲突对照）。
- `--modes lib,no_lib`：Git 访问模式（有库 / `AIGIT_NO_LIB=1`）。
- `--hosts claude` 选择随包宿主事件样例子集（`claude,codex,agy,dsh`）。
- `--warmup N` / `--rounds N` / `--iters N` / `--order alternate|fixed` / `--out PATH` / `--compact`。

## 输出与失败口径

顶层 JSON 与 `bench/collaboration.py` 对齐：`ok`、`schema_version`、`timing_scope`、`measurement_notes`、`environment`（平台、Python/Git 版本、CPU、机器负载、UTC 时间）、`config`、`binaries`（两程序绝对路径及含提交号的 `--version`）、`cases` 与 `failures`。

每个指标块均报告 `sample_count`、`failed_samples`、`median_ms`（P50）、`p95_ms`（P95）、`min_ms`、`max_ms` 与 `samples_ms`；双版本另附 `comparison`（各段 P50/P95 差值与百分比、`trace2` 进程差值、可见率与送达率差值）。任何步骤失败、hook stderr 报错、漏报、无关工具打扰、解冲突后误报或主干漂移均不进入有效耗时样本，如实计入 `failed_samples` 与 `failures`，并以退出码 `1` 返回（参数错误返回 `2`）。
