# 早落地机会与干扰离线回放工具

`landing_opportunities.py` 对应 `docs/plan-local/plan.md` 的“早落地与干扰”和 `docs/plan-local/plugins.md` 的统一落地入口与结局规则。它在临时仓库登记预编译的 `aigit-agent-claude`，用静态 Claude hook 样例驱动同目录的 `aigit-agent` 和 `aigit`，测量 6 种落地机会、确切原版进度、5 类阻拦原因及成功或静默阶段的额外消息。脚本复用同目录 `hookbench.py` 与 `codex_bg_replay.py` 的环境、载荷、统计和内核占位辅助函数。

## 隔离与观测口径

- **完全隔离**：每次运行、每个场景在独立临时目录建仓，设置独立 `HOME`、`XDG_*`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_NOSYSTEM=1` 与 `aigit-agent.wake=false`，清空外层 `AIGIT_*`、`GIT_*` 及各宿主/模型厂商环境变量；不连接真实宿主、凭据、远端或用户配置，不启动其他 AI，结束自动清理（`--keep` 可留现场）。
- **透传命令包装器（`AIGIT_EXE`）**：POSIX 用轻量 `/bin/sh` 包装器（非 POSIX 回退 `--wrap-aigit`）透传执行真实 `aigit`，记录 `aigit-agent` 直接发起的每条 CLI 子命令与 `aigit request` 的请求/响应 JSON，核实 `op=enqueue` 的精确 `change`、`version` 与中心回执，不丢包、不改写内容。
- **Git 进程追踪（`GIT_TRACE2_EVENT`）**：在 `lib`（默认内置 git 库）与 `no-lib`（`AIGIT_NO_LIB=1`）两种模式下采集触发 hook 及其派生的后台 runner/`spread` 全部 `git` 启动事件（`event=start`）和子命令分布；触发前后等待中心锁空闲，避免上一准备步串入计数。
- **计时口径**：`timing_scope` 明确标注为 `end_to_end_trigger_hook_with_wrapper_and_git_trace2`，报告带透传包装器与 `GIT_TRACE2_EVENT` 的触发 hook 端到端壁钟耗时（不含模型或人工等待）。无包装器/无 trace 的单 hook 纯延迟见同目录 `hookbench.py`。

## 可观测与不能测边界

| 类别 | 范围与说明 |
|---|---|
| **直接观测** | `aigit-agent` 直接调用的 `aigit` 次数、子命令与 `request:changes`/`request:enqueue` 精确目标版本和回执 |
| **直接观测** | `lib` / `no-lib` 双模式下 `GIT_TRACE2_EVENT` 捕获的 `git` 进程数与子命令分布 |
| **直接观测** | 中心队列条目状态、`refs/aigit/main` 内容与提交标题、内核/插件占位、`aigit agent status --json` 与目录状态文件 |
| **直接观测** | hook 标准输出/标准错误、待送话清单、后续只读调用是否静默，以及重复隔离运行的中位数/P95/最大耗时与失败样本 |
| **不能由本工具测** | 丢回执、`unconfirmed`、崩溃恢复与 `request_error`：纯透传包装器不注入丢包或强杀（由 Rust 集成测试 `landing_outcomes` 覆盖） |
| **不能由本工具测** | `aigit` 内部经 `std::env::current_exe()` 重起后台 `queue run`/`plugin run`/`spread` 的自身次数（`AIGIT_EXE` 仅包 `aigit-agent -> aigit`，但其派生的 `git` 子进程仍记入 `GIT_TRACE2_EVENT`） |
| **不能由本工具测** | 真实宿主进程开销、模型等待、界面渲染、真实叫醒投递及未录制的宿主 payload 变体（本工具仅用静态离线 JSON 样例） |
| **不能由本工具测** | 外部插件经 `aigit agent tell` 写入的任意自然语言语义矛盾（仅核对核心冲突与拒绝待办之间不出现矛盾指令） |
| **不能由本工具测** | 写中断恢复（`merge_files`/`merge_index`/`merge_head`）与 8/16 目录高并发锁竞争（分别归内容保护与规模压测） |

注：`6_main_advance_requeue`、`progress_waiting_and_cancel`、`progress_rejected_mid_vs_boundary` 使用 POSIX `#!/bin/sh` 的临时 `pre-land` 钩子。

## 场景清单（15 项）

| 分组 | 场景 | 核验内容（均校验确切目标版本与干扰指标） |
|---|---|---|
| 机会 1 | `1_commit` | 真实 `git commit` 后由提交 hook 触发落地，主干提交沿用原提交标题，成功零提醒 |
| 机会 2 | `2_turn_end` | 回合结束 `Stop` 触发当前版落地，成功零提醒 |
| 机会 3 | `3_check_pass` | 前台 `cargo test && cargo clippy` 通过后当场触发落地，成功零提醒 |
| 机会 4 | `4_new_area` | 切到无关目录 `docs/guide.md` 时仅落前一版 `step.before`，新文件留在主干外，成功零提醒 |
| 机会 5 | `5_idle_steps` | 临时设 `aigit-agent.idleSteps=2`，第 1 步只读不入队、第 2 步入队并落确切版，全程静默 |
| 机会 6 | `6_main_advance_requeue` | 旧主干被拒后同主干重触发去重（0 请求）；同伴推进主干后再触发成功入队并落确切原版 |
| 阻拦 | `block_bg_hold` | 后台任务未结束时 `Stop` 零入队且内核/插件占位生效；任务结束后 `Stop` 放占位并落原版 |
| 阻拦 | `block_missed_landing` | `aigit.follow=false` 留有未跟自身落地时 `Stop` 零入队并给单一提示；`aigit sync` 后再 `Stop` 静默落成 |
| 阻拦 | `block_check_failed` | `cargo test` 失败后 `Stop` 零入队并挂 `check-failed`；无关 `cargo clippy` 不放行；`cargo test && cargo clippy` 清除并落原版 |
| 阻拦 | `block_main_conflict` | 同伴先落冲突改动后 `Stop` 零入队，`status` 记 `main_conflict`/`blocked`，仅给 `aigit merge`/`aigit sync` 无矛盾指令 |
| 阻拦 | `block_helper_role` | 同目录子 agent 提交与 `SubagentStop` 均零入队、主干不变且静默 |
| 进度 | `progress_waiting_and_cancel` | `pre-land` 返回 `pending` 后入队 `waiting` 并见于 `status.landing`；`queue cancel` 后再 `Stop` 零入队且静默 |
| 进度 | `progress_rejected_mid_vs_boundary` | 中途检查触发被拒时不挂待办、不出声但 `status.rejected` 可见；首次边界说一次，重复边界静默且不重入队 |
| 进度 | `progress_noop` | 同伴已落相同内容后触发入队记为 `noop`，零额外消息 |
| 跳过 | `skip_same_as_main` | 改动改回主干原样后 `Stop` 零入队、队列为空且零额外消息 |

注：`block_bg_hold`、`block_missed_landing`、`block_check_failed` 主测记录阻拦那一刻的触发（`enqueue=0`），并在 `sample_detail` 中一并核验后续解除阻拦后的确切原版落地与零提醒。

## 用法与输出

```sh
cargo build --locked -p aigit -p aigit-agent -p aigit-host-claude

# 单版本快速自检（双 Git 模式，每场景 1 轮）
python3 aigit-plus/aigit-agent/bench/landing_opportunities.py \
  --bin-dir /path/to/bin --git-mode both --reps 1 --warmup 0

# 正式 5 轮采集并写入 JSON
python3 aigit-plus/aigit-agent/bench/landing_opportunities.py \
  --bin-dir /path/to/bin --git-mode both --reps 5 --warmup 1 --out /tmp/land-opp.json

# 双版本交替对比（奇偶轮次交替，输出 compare.delta）
python3 aigit-plus/aigit-agent/bench/landing_opportunities.py \
  --bin-dir /path/to/candidate --compare-bin-dir /path/to/baseline \
  --git-mode both --reps 5 --warmup 1 --out /tmp/land-opp-cmp.json
```

常用参数：`--bin-dir`（或位置参数）、`--compare-bin-dir`、`--git-mode lib|no-lib|both`、`--reps N`（默认 5）、`--warmup N`（默认 1）、`--scenario NAME`（可重复指定）、`--out FILE`、`--keep`。全部场景通过返回退出码 `0`，否则返回 `1`。

JSON 顶层含 `tool`、`timing_scope`、`bin_dir`、`metadata`（UTC 时间、平台、Python/Git/aigit/aigit-agent 版本及提交号、CPU 数、1 分钟负载）、`reps`、`warmup`、`modes`（按 `lib`/`no-lib` 组织）、`observability`（`observed`/`not_measurable`）及可选 `compare`。每模式 `summary` 含 `scenarios_total`、`scenarios_all_passed`、`failed_runs_total`、`opportunity_triggers_total`、`opportunity_enqueues_total`、`opportunity_landed_exact_total`、`unexplained_at_boundary_total`、`success_extra_messages_total`、`unexpected_messages_total`、`contradictory_instructions_total`；每场景另记 `enqueue_requests_per_run`、`enqueue_exact_version_match_runs`、`landed_exact_runs`、`aigit_direct_calls_median`、`aigit_ops_sample`、`git_procs_median`/`git_procs_range`、`git_cmds_sample`、`trigger_latency`（`samples`/`median_ms`/`p90_ms`/`p95_ms`/`max_ms`）、`sample_detail` 与 `failed_samples`。
