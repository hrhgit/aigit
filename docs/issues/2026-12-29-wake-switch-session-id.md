---
status: fixed
area: aigit-agent
seen: 2026-12-29 claude-code-dev bdd85436
---

# 切换会话后，状态里的会话号仍是上一个，外部宿主叫醒测试稳定失败

**现象：** host_wake_external.rs:343 期望会话是 s2，实际是 s1。

**重现：** cargo test -p aigit-agent --test all host_wake_external::unconfirmed_wake_skips_reidle_relaunch_and_never_leaks_across_session_switch

**影响：** aigit-agent 的完整测试通不过。是否影响真实叫醒没有查。

**已知原因：** bdd85436 和其后的版本都稳定失败，更早的版本没有对照。可能和换会话后仍列出旧读取记录是同一原因，没有核实。

**处理：** 同一进程换号后只有 s2 活跃，TestSwitchInSameProcess 通过，消息按完整会话地址路由。
