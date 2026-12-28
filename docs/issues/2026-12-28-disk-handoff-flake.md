---
status: open
area: aigit-disk
seen: 2026-12-28 windows-wsl f84b404ab
seen: 2026-12-28 windows-wsl 87776cba
---

# 清理交接的测试偶尔失败：多出一圈空跑

**现象：** `event_handoff::last_event_starts_a_full_round_after_delivery` 在 `after_sweep_unlock` 这一段期望正好 2 条清理记录，实际有 3 条。第 3 条的 `trigger` 是 `pending`，`cleaned` 是 0。

**重现：** 编好测试程序，8 个进程并发，各反复跑这一条 8 次。`f84b404ab` 上 64 次失败 4 次。单独跑很少碰到。

**影响：** 全仓测试偶尔变红。多出的一圈没有删错东西。

**已知原因：** 没查。要先判断是产品多跑了一圈，还是测试不该限定正好 2 条。改测试时要保留“最后一个事件之后一定有一次完整清理”。
