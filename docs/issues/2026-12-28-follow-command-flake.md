---
status: open
area: aigit
seen: 2026-12-28 windows-wsl 9ea21cc0
---

# follow_command 的测试偶尔失败：跟进程序多被叫了一次

**现象：** follow_command::the_program_writes_and_aigit_moves_head 在 follow_command.rs:50 期望叫了 2 次，实际 3 次。整套重跑通过。

**重现：** 9ea21cc04 上整套测试第一次失败，第二次通过。没单独重复跑过。

**影响：** 全仓测试偶尔变红。

**已知原因：** 没查。要先判断是产品多叫了一次，还是测试不该限定次数。
