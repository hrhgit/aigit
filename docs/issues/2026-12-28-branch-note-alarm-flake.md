---
status: open
area: aigit
seen: 2026-12-28 windows-wsl 7ce50b61
---

# 主检出久未对齐的警报测试偶尔失败

**现象：** status_and_mirror_alarms::blocked_main_checkout_records_branch_note_and_escalates_only_when_stuck 失败一次：把 branch_note 的时间改到 24 小时以前后，status 的 mirror.alarm 仍是 false。

**重现：** 几组测试同时跑时出现一次，之后所在的 main_recovery 入口跑 3 次都过。

**影响：** 全仓测试偶尔变红，重跑能过。
