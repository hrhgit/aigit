---
status: fixed
area: aigit-line
seen: 2026-12-31 ruihuas-MacBook-Air.local 67d87a62
---

# 列目录线时每条提交都要启动一次 Git

**现象：** aigit-line --json 在 1 次与 20 次落地时，aigit 子进程 1 → 1，Git 子进程 5 → 23。

**重现：** 在空提交后接入工作目录，按 plugin_git_budget::data_growth_does_not_start_more_processes 创建 1 和 20 次落地，分别用 GIT_TRACE2_EVENT 数 start。

**影响：** 目录线列表的时间随显示条数增加，测试仅在此命令暂准多出这 18 次 Git。

**已知原因：** history.go 的 history 对每个显示的提交调用 changed，逐个执行 diff-tree。含起始提交，默认显示数量从 2 到 20。

**修复**　列出的提交一次交给共用库的 diff-tree --stdin，按第一父提交比较，根提交和空树比较。进程数测试已去掉例外。
