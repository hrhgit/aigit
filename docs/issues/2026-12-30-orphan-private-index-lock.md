---
status: open
area: aigit
seen: 2026-12-30 ruihuas-MacBook-Air.local b3bd181d
---

# 进程被杀后私有暂存区的临时锁留在目录里

**现象：** 在 Mac 的第 50 轮随机中断现场，工作目录的 Git 数据目录已有 4 个 aigit-index.tmp.<进程号>.lock 残留。已完成的恢复轮次仍能对齐。

**重现：** 用 docs/plan-native/trials/crash.py aigit 200 22 打断落地，在试验结束清除临时目录前查看工作目录 Git 数据目录。

**影响：** 残留会随中断累积。本次观察到的锁未阻拦下一条命令。

**已知原因：** 私有暂存区用进程号区分临时文件，并在正常退出时删除。SIGKILL 会跳过退出清理。
