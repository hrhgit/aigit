---
status: fixed
area: aigit
seen: 2026-12-31 ruihuas-MacBook-Air.local 978684e8
---

# 插件 Git 进程数检查还用 Cargo 构建已迁到 Go 的 dispatch

**现象：** Mac 运行 cli_plugins 时 plugin_git_process_budgets 在准备插件时报 package ID specification aigit-dispatch did not match any packages。

**重现：** aigit test exec -- cargo test -p aigit --test cli_plugins plugin_git_budget::plugin_git_process_budgets

**影响：** 阻断后面的插件进程数检查。

**已知原因：** crates/aigit/tests/plugin_git_budget.rs 把未构建的插件统一作为 Cargo 包，dispatch 已由 Go 构建。

**修复：** 5af1a69e 改成按发行清单找插件并构建。2026-12-31 在 Linux 上跑 cli_plugins，这条检查通过。
