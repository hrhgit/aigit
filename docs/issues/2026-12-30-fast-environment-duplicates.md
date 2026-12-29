---
status: open
area: aigit-test
seen: 2026-12-30 ruihuas-MacBook-Air.local 14f2e57c
---

# 同一提交在两种启动环境下各跑一次全仓快检

**现象：** Mac 上从 `a064aedd` 到 `ff22462a` 连续 9 个主干提交各有两次通过的全仓 `cargo check`。同一提交的命令、检查定义与工具链相同，执行编号和环境摘要不同。18 份 Cargo 日志每份都报 189 个本仓库目标 `fresh=false`，213 个外部依赖目标全部复用。

**重现：** 同时启用落地事件和定期巡检，在启动环境不同的终端与后台服务间核对 `test/fast/versions/<提交>/` 下的 `environment`、`attempt.id` 和 `attempt.system.inputs`，再查对应的 `attempts/<编号>/record.json` 与 `output.log`。

**影响：** 按记录的开始时间到完成落盘时间估算，前 8 个提交的第二轮总计约 88 秒。高负载时 `ff22462a` 两轮分别约 47 秒和 533 秒，含等待时间。

**已知原因：** `src/worker.rs` 中落地事件和定期巡检都能唤起快检。后台与前台的构建输入摘要分别与两组记录相符，参与构建输入摘要的变量差异包括 `RUST_LOG`。`src/fast/environment.rs` 计算复用条件时还包含其他继承变量。可让两个自动入口用同一份明确的构建环境执行并判定复用，保留真实编译选项的差别。
