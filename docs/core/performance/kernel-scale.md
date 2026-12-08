# 内核随规模变慢的几处优化

2026-12-08 实测。Linux（WSL2）上的正式版程序，没装 hook，脚本和数据见工作区外记录。“之前”是提交 `9bd7c021`，“之后”是 `5d9f648b`（含审查报告第 1、5、7、8、10 项改动）。机器同时有多个 agent 在编译，每次耗时受负载起伏影响，除中位数外同时对比了 SQLite 查询计划、`git` 子进程数和文件落盘次数。

## 1. SQLite 历史表索引与 N+1 查询（#1）

补齐 5 条历史表索引（`changes_state`、`queue_change`、`queue_candidate`、`reverts_landing`、`conflicts_b`，随 `SCHEMA` 哈希自动在旧中心打开时补建），将 `publish::resolve` 的前缀查找从 `LIKE` 全索引扫描改为基于主键的区间查找（`id >= ? AND id < ?`），并把 `queue::list` / `last_entry`、`publish::changes` / `latest` / `show` / `status_in` 与 `conflict::of_change` 的循环查询合并为单条 `LEFT JOIN`（`latest` 整批包在同一只读事务里）。

| 场景（历史改动数 $N$） | 之前 | 之后 |
|---|---|---|
| `changes`（仅进行中），$N = 100 / 500 / 2000$ | 5.6 / 5.5 / 22.1 ms | 3.0 / 3.9 / 5.7 ms |
| `changes --all`，$N = 100 / 500 / 2000$ | 10.3 / 19.2 / 51.6 ms | 3.9 / 9.0 / 26.5 ms |
| `queue --all`，$N = 100 / 500 / 2000$ | 15.2 / 22.8 / 59.3 ms | 3.8 / 8.3 / 27.7 ms |
| `latest` 批量（100 / 500 / 1000 个改动） | 15.5 / 66.3 / 285.9 ms | 8.7 / 24.1 / 35.7 ms |
| `show`（50 版、20 次落地）/ `status`（20 次落地） | 9.4 ms / 6.9 ms | 4.5 ms / 4.2 ms |

`EXPLAIN QUERY PLAN` 核对结果：5 处查询全部从 `SCAN` 变为索引 `SEARCH`（`conflicts` 走 `MULTI-INDEX OR` 命中主键与 `conflicts_b`），`resolve` 从全索引 `SCAN` 变为区间 `SEARCH`。

## 2. 快照与 `status` 热路径去多余 `git` 进程（#5）

- `drop_newly_ignored` 改为先用进程内 `gix` 查 `HEAD`，仅当存在不在 `HEAD` 里的被忽略路径时才查用户真实索引。1000 个文件且含 5 个已提交忽略文件的仓库里，完整 `publish` 的 `git ls-files` 从 2 个降为 1 个（15.7 ms → 13.1 ms）。
- `notes::on_main` 移到释放 `aigit-work.lock` 之后，并新增 `Git::first_parent_notes` 用进程内 `gix` 沿第一父线读 `refs/notes/aigit`（支持任意 2 位扇出目录，配置了 `notes.displayRef` 或编码转换时退回 `git log`）。主干有说明（落后 20 个提交）时，`status --no-plugins` 的 `git` 进程从 1 个（`git log`）降为 0 个（7.7 ms → 4.9 ms）。

## 3. 进程内缓存与工作目录状态复用（#7）

- `merge_rules` 按工作目录缓存已在之前提交（`5018aa10`）完成；本次补上 `Store::machine_id` 进程内缓存（单次 `publish` 从 6 次查库降为 1 次）、合并 `merge3`/`merge3_readonly` 并让 `rules_checked` 跟随 `git.rest()` 失效。
- `Store::changed` 与 `Git::differing` 改为先查进程内结构化缓存再查 SQLite `diffs`（回填改用 `prepare_cached`），消除未命中时刚序列化又立刻反序列化的开销。
- `workdir` 的 `publish`/`sync` 复用内核刚算好的 `status` 供 `report` 与 `end_if_done` 使用，并把 `note_last` 和 `remember_index_snapshot` 合并为一次落盘。一次有改动的 `publish --path` 写并重命名 `aigit-work.json` 从 3 次降为 2 次（快照前防崩溃清除 + 发布后合并写入）。

## 4. `dropped` 正逆向区分与 `gix` 树条目短路（#8）

- 核对主干是否已拿回被丢落地改用正向重放 `merge3(before, after, main_tree)`（仅 `clean() && tree == main_tree` 才算拿回），修复主干出现同位置无关冲突提交时误删 `dropped` 记录的缺陷；核对携带目录仍保留逆向合并。
- 调 `merge3` 前先用进程内 `gix` 比对 `dropped.paths` 在 `before`、`after` 与目标树中的 `(mode, oid)`，可直接判定的情形零子进程短路；`reconcile` 持 SQLite 写锁回退分支跳过 `dropped::resolved`，不在写锁内起外部合并。

| 被丢落地条数 $D$（冷 `merges` 缓存） | 之前 | 之后 |
|---|---|---|
| 携带目录 `status --no-plugins`（$D = 1 / 10 / 30$） | 4.9 / 58.6 / 117.2 ms（0 / 18 / 58 个 `merge-tree`） | 3.3 / 5.0 / 8.3 ms（0 / 0 / 0 个） |
| 主干无关推进后 `ls`（$D = 1 / 10 / 30$） | 20.5 / 51.7 / 68.3 ms（0 / 9 / 29 个 `merge-tree`） | 19.7 / 29.0 / 30.0 ms（0 / 0 / 0 个） |

## 5. 冲突重算去写锁内 $O(N^2)$ SQL 与惰性 `onto_main`（#10）

- `conflict::refresh_locked` 在写锁内改为一次读取全部进行中改动的最新版本和现有 `conflicts` 表，只对有变化的稀疏对做增删改（零冲突时写锁内 SQL 从 $O(N^2)$ 降为常数条）。
- 用路径/目录倒排索引替代 $\binom{N}{2}$ 次双 `HashSet` 构造；单改动 `publish` 时先算自身的 `onto_main`，若已与主干冲突则跳过其余改动，否则仅对路径重叠的候选对惰性计算 `onto_main`；`catch_up` 把多个 `stale` 改动合并为一次调用。

| 进行中且文件互不重叠的改动数 $N$ | 之前 | 之后 |
|---|---|---|
| 冷缓存单改动 `publish`（$N = 10 / 40 / 100$） | 40.3 / 158.9 / 352.9 ms（10 / 40 / 100 个 `merge-tree`） | 28.9 / 30.0 / 32.5 ms（1 / 1 / 1 个） |
| 暖缓存全量刷新（$N = 100$，含写锁内冲突比对） | 41.3 ms | 22.2 ms |
