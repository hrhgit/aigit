# 第一父提交线单遍遍历与队列请求种类列

2026-12-08 实测（历史记录：测于格式 1 时，之后撤回/退回表已合并进 `queue`，`op: "status"` 已并入 `op: "changes"`）。Linux（WSL2）正式版程序（`AIGIT_NO_RUNNER=1`，无 hook，交替 A/B 中位数），机器同时有其他 agent 编译。“之前”为提交 `d73251a0`，“之后”含队列 `kind` 列与第一父提交线遍历收敛。

## 1. 第一父提交线遍历（主干 10,000 个提交）

之前在 `last_main` 不在主干第一父线上时，`Store::look` 会走三遍全部历史：`gix` 走完未命中退回 `None`，`Git::log_first_parent` 起一次 `git log` 再走一遍，随后 `Store::look` 又调 `log_first_parent(None, main)` 走第三遍；`rollback`、`advance` 和 `mirror` 判断“某提交是否在第一父线上”也会把整条线的提交说明全量解出来。

改为两项：`Git::log_first_parent_or_all` 在进程内 `gix` 复用单缓冲一次走完（命中 `last` 即停返回增量，走到根未命中直接返回全量，零 `git` 子进程）；`Git::is_first_parent_ancestor` 只沿第一父指针查编号、不解提交说明（退回 `git` 时走 `rev-list --first-parent --parents`）。

| 场景（主干 10,000 提交） | 之前（中位数 / `git` 进程） | 之后（中位数 / `git` 进程） |
|---|---|---|
| 主干改写全量重读（`op: main`） | 263.4 ms / 1 个 | 146.1 ms / 0 个（1.8×） |
| `revert --to` 目标仅经第二父可达 | 126.9 ms / 1 个 | 32.6 ms / 0 个（3.9×） |
| `advance`（`merge: false`，主干在第二父） | 62.4 ms / 3 个 | 50.4 ms / 2 个（1.2×） |
| `revert --to` 目标在第一父线 9,000 步前（含入队、取消与落盘） | 92.9 ms / 0 个 | 80.2 ms / 0 个（1.2×） |
| 常规主干前进 1 个提交 | 68.7 ms / 0 个 | 67.8 ms / 0 个（无退化） |

## 2. 队列 `kind` 列（1,000 / 3,000 条请求）

`queue` 表新增 `kind` 列（`land` / `revert` / `rollback`，旧中心打开时在同一事务里 `ALTER TABLE` 并从 `reverts`/`rollbacks` 回填），替换原先 7 处 `NOT IN (SELECT entry FROM reverts)` 与 `LEFT JOIN` 推断，同时 `queue::runner` / `candidate` 对普通落地请求不再额外查 `reverts`/`rollbacks` 表。

| 场景（1,000 / 3,000 条请求，含 25% 撤回、5% 退回、20 条排队） | 之前（中位数） | 之后（中位数） |
|---|---|---|
| `aigit --json ls` | 4.8 / 5.2 ms | 5.7 / 7.7 ms |
| `aigit --json ls --all` | 6.5 / 6.8 ms | 8.0 / 7.6 ms |
| `aigit --json queue ls` | 4.2 / 4.3 ms | 5.4 / 5.4 ms |
| `aigit --json queue ls --all` | 19.2 / 53.5 ms | 21.1 / 57.0 ms |
| 流式 `status` × 200（隔离进程启动） | 212.7 / 207.9 ms | 225.9 / 219.6 ms |
| 流式 `queue --all` × 20（含新加 `kind` 字段序列化） | 240.6 / 704.6 ms | 253.7 / 773.7 ms |

在 SQLite 层 `last_entry` 与 `unstarted_of` 已去掉对 `reverts` 表的连接和子查询（`EXPLAIN QUERY PLAN` 仅走 `queue_change` 单索引）；整体命令耗时处于同量级，`queue --all` 略增约 1–3 ms 来自每条记录新增输出 `"kind"` 字段的 JSON 序列化。
