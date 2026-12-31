---
status: fixed
area: aigit-card
seen: 2026-12-31 claude-code-dev 20cd3fe6
---

# 列任务卡时逐个重算以前的落地，一次启动约 80 个子进程

**现象：** 本仓库 127 个任务卡文件，aigit-card ls --json 中位数约 620 毫秒。strace 数到 28 次 aigit request、28 次 git rev-parse <落地>^{tree} 和 16 次 git merge-base --is-ancestor。aigit-dispatch status 也要问任务卡，用时 511 毫秒。

**重现：** strace -f -e trace=execve aigit-card ls --json，数成功启动的程序。

**影响：** aigit status 带插件约 660 到 930 毫秒，其中任务卡和派工最慢。落地越多越慢。

**已知原因：** delivery.rs 的 in_landing 每个版本各发一次 merge 请求，并各起一次 git 查树。同样的基线、版本和落地提交每次都重算。可以把请求合成一批，或记住已核对过的结果，合并规则变了要重算。aigit-card 正在迁 Go，迁完再改。

**迁到 Go 后复现。** 在同一接入目录里，甲开一张卡并发布，乙加另一个文件再一起落地。每轮换甲的会话，分别跑 1 和 20 轮。预热后用 plugin_git_budget::data_growth_does_not_start_more_processes 数子进程（含间接调用，不含入口）。

| 命令 | aigit 及插件 | Git | 增长原因 |
|---|---:|---:|---|
| aigit-card ls --json | 4 → 23 | 1 → 20 | delivery.go 每版各查一次树、各起一次 request merge |
| aigit-card ls --all --summary --json | 4 → 23 | 1 → 20 | 摘要也用同一套交付判断 |

**处理：** Go 版列卡对确切落地的版本直接认领，对可能被后版带上的版本继续核对内容。同轮按需共用一个 git cat-file 和一条内核请求流，复用相同基线、版本和落地树的回答。本机同一主干的落地直接用中心记录核对归属，撤回、停放仍单独判断。1 和 20 次共同落地的 ls、ls --all --summary 均为 aigit 及插件 3 → 3，Git 1 → 1。cards 35 项和 handoff 16 项通过。
