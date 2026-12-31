---
status: fixed
area: aigit-crosscheck
seen: 2026-12-31 ruihuas-MacBook-Air.local 30077b34
---

# 查状态时每个主干合并提交要多起一次 Git

**现象：** crosscheck status --json 在 1 个和 20 个合并提交下，aigit 及插件为 0 → 0，Git 为 4 → 23。普通直线落地则是 Git 3 → 3。

**重现：** 运行 plugin_git_budget::crosscheck_status_with_merged_branches。每步用 git commit-tree 合一条独立分支，分别把含 1 步和 20 步的提交写到临时仓库的 refs/aigit/main，调用 status 并用 Git Trace2 数 start。

**影响：** 本仓库副本的汇总状态中它最慢。25 次 Git 里 23 次是 log，另有 rev-parse 和 config 各一次。

**已知原因：** aigit-crosscheck/src/git.rs 的 main_log 先读最近一千步第一父链，再为每个有多个父提交的步骤单独查侧边历史和 notes。

**修复**　一次查这一段合并带进来的历史和说明，从旧到新认领新增提交。侧边有分叉且先后不唯一的那一步仍由 Git 单独排顺序。已去掉独立分支增长测试的例外。
