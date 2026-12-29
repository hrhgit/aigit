---
status: open
area: aigit-disk
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 清理交接测试末尾探锁可能使最后一轮事件退出

**现象：** 审查卡 22507d18 人为持锁复现，仅有 sweep(1) 和 pending(1)，缺少 event(0)。这次原测试正常通过。

**重现：** 在 event_handoff 的 Last 分支放行事件进程时，模拟探测者持有 disk/lock，覆盖事件进程两次尝试取锁的时间。

**影响：** 进程留下 pending 标记后退出，测试等不到预期的最后一条记录。

**已知原因：** 测试用 probe_lock_busy 判断清理是否结束。该函数会短暂持有同一把锁，可能影响被测进程。
