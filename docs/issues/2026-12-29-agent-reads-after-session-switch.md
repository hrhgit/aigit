---
status: fixed
area: aigit-agent
seen: 2026-12-29 claude-code-dev bdd85436
---

# 换会话后仍列出上一个会话读过的文件，测试稳定失败

**现象：** core_reads.rs:114 期望只有 g.txt，实际得到 f.txt 和 g.txt。

**重现：** cargo test -p aigit-agent --test all core_reads::a_new_session_starts_its_own_record

**影响：** aigit-agent 的完整测试通不过。是多会话的新行为还是漏清记录，没有查。

**已知原因：** bdd85436 和其后的版本都稳定失败，更早的版本没有对照。

**处理：** TestSwitchInSameProcess 在同一进程换号，核对 files 仅含新会话的读取。
