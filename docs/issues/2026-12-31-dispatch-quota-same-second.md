---
status: fixed
area: aigit-dispatch
seen: 2026-12-31 ruihuas-MacBook-Air.local 6dd8e9ad
---

# 网络失败后立即重试，进入额度等待前偶尔多启动一次

**现象：** 在 macOS 上，第一次网络失败后第二次应报告额度不足并等待，假宿主实际偶尔收到 3 次启动请求，预期 2 次。同一组原黑盒测试分别对迁移前的 Rust 和 Go 程序运行，均出现过。

**重现：** 使用 aigit-dispatch.retry=0,0，假宿主首次返回 network，随后返回 quota。运行 cargo test -p aigit-test-kit --test dispatch quota::，查看 quota.rs:247 和 quota/move_recovery.rs:35、105 的请求数。迁移前用 -p aigit-dispatch。复现与运行时序有关。

**影响：** 可能多消耗一次普通重试，三条额度等待和换机恢复测试偶发失败。

**已知原因：** 两版都按整条会话记录比较启动前后是否有新一轮。时间精确到秒，同一秒的两次记录可能完全相同，是否因此漏问第二次停止原因还需核对。

**处理：** 派工除了比最新一条记录的内容，还比各会话的记录条数（`aigit-plus/aigit-dispatch/turn.go` 的 `newTurn`），续做时读本会话本段时间的全部记录，不再只取最后 1 条。用例 `quota::a_turn_recorded_identically_to_the_last_one_is_still_seen` 把记录时间和文件修改时间钉住，修复前稳定停在 `paused/failed`。
