---
status: open
area: aigit
seen: 2026-12-30 ruihuas-MacBook-Air.local b3bd181d
---

# 进程被杀后私有暂存区的临时锁留在目录里

**现象：** 在 Mac 的第 50 轮随机中断现场，工作目录的 Git 数据目录已有 4 个 aigit-index.tmp.<进程号>.lock 残留。已完成的恢复轮次仍能对齐。

**重现：** 用 docs/plan-native/trials/crash.py aigit 200 22 打断落地，在试验结束清除临时目录前查看工作目录 Git 数据目录。

本次在 Mac 用上一版跑种子 7 的 205 轮后，干活目录还留下 13 个旧命名的 `aigit-index.tmp.<进程号>.lock`。

**影响：** 残留会随中断累积。本次观察到的锁未阻拦下一条命令。

**已知原因：** 私有暂存区用进程号区分临时文件，并在正常退出时删除。SIGKILL 会跳过退出清理。

**已覆盖的情况：** Linux 和 macOS 新生成的临时索引带进程组和本次运行编号，能确认原组及其中的 Git 子进程已退出时，下次写命令清理临时索引和锁。旧文件名只记 AIGit 的进程号，Windows 也还没有可靠的子进程退出核对，仍保留这些文件。
