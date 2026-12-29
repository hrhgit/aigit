---
status: fixed
area: aigit-plugin-kit
seen: 2026-12-30 ruihuas-MacBook-Air.local 14f2e57c
---

# 一个集成测试进程同时请求多次构建同一个配套程序

**现象：** Mac 上 `aigit-card` 的 `cards` 测试进程曾同时派生 8 条 `cargo build -q -p aigit-host-codex --bin aigit-agent-codex`。另一个测试进程下也同时出现 8 条构建 `aigit-multi` 的命令。每组的父进程、目录和构建目标都相同。

**重现：** 在配套程序缺失或过期的独立工作目录中执行 `aigit test exec -- cargo test -p aigit-card --test cards -- --test-threads=8`，按父进程号和参数查看并发存在的 Cargo 进程。

**影响：** 多个测试线程同时申请同一构建目录，增加启动和等待开销。采样确认的是并发构建请求数，实际编译次数由 Cargo 决定。

**已知原因：** `aigit-plus/aigit-card/tests/cards.rs` 的 `Lab::agent` 逐个测试调用 `testing::build_bin`。各线程都能在首个构建完成前判定程序过期。可参考 `aigit-pro/aigit-multi/tests/common/mod.rs` 的 `plugin_bin`，同一测试进程内按配套程序共用一次准备，保留显式重编和不同目录隔离。

**处理：** 同一测试进程按包名和目标路径合并同时进行的检查与构建，显式重编逐次执行，失败可重试，下一轮重新检查输入。按源码推算，同一轮 8 个普通请求在目标过期且构建成功时只发起 1 次 Cargo 构建。已补回归用例，实际进程数和耗时待日常测试核对。
