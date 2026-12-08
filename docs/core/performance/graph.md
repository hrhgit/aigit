# 依赖图建图与增量更新（`aigit-graph`）

2026-12-08 实测（Linux，正式版程序 `target/release/aigit-graph`）。

- **本仓库**（354 个文件，其中 271 个 Rust/Python 源码、269 个不同 blob，83 个不支持语言），5 次取中位数：
  - 首次冷建图（空缓存）：327 ms（194–380 ms）
  - 缓存全命中重查：47 ms（41–75 ms）
- **20,000 个源码文件的合成仓库**（Rust、Python、TypeScript 各约 1/3，`AIGIT_TEST_LONG=1 cargo test --release -p aigit-graph --test perf_large_repo -- --nocapture`，3 次取中位数）：
  - 首次冷建图（解析 20,000 个 blob 并落盘缓存）：0.82 秒（0.81–0.92 秒）
  - 改动 5 个文件后重新 `Graph::build`（命中 19,995 个磁盘缓存，只解析 5 个新 blob）：0.16 秒（0.15–0.25 秒）
  - 改动 5 个文件后基于内存里已有图 `Graph::update`（`git diff-tree` 只看变更文件，含解析 5 个新 blob）：0.058 秒（0.056–0.077 秒）；变更 blob 已在缓存中时 0.059 秒（0.046–0.070 秒）
