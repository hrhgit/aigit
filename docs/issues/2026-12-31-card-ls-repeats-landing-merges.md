---
status: open
area: aigit-card
seen: 2026-12-31 claude-code-dev 20cd3fe6
---

# 列任务卡时逐个重算以前的落地，一次启动约 80 个子进程

**现象：** 本仓库 127 个任务卡文件，aigit-card ls --json 中位数约 620 毫秒。strace 数到 28 次 aigit request、28 次 git rev-parse <落地>^{tree} 和 16 次 git merge-base --is-ancestor。aigit-dispatch status 也要问任务卡，用时 511 毫秒。

**重现：** strace -f -e trace=execve aigit-card ls --json，数成功启动的程序。

**影响：** aigit status 带插件约 660 到 930 毫秒，其中任务卡和派工最慢。落地越多越慢。

**已知原因：** delivery.rs 的 in_landing 每个版本各发一次 merge 请求，并各起一次 git 查树。同样的基线、版本和落地提交每次都重算。可以把请求合成一批，或记住已核对过的结果，合并规则变了要重算。aigit-card 正在迁 Go，迁完再改。
