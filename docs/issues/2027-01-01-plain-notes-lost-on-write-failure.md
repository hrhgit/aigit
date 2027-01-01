---
status: fixed
area: aigit-agent
seen: 2027-01-01 claude-code-dev d3392e06
---

# 普通附注写给宿主失败后不再重送

**现象：** 让 hook 的输出写不进去，读取刚同步来的 new.txt。适配器报“原生输出写入失败”，退出码 1。再正常读一次，没有来源说明。对照会话收得到。

**重现：** 把 aigit-agent-claude hook PostToolUse 的标准输出接到 /dev/full，再正常重跑一次。已装的 0.4.0 (c44397d6)，Linux。

**影响：** 所有不带待办的附注都一样，包括读过的文件又被改、同伴改了同一文件。

**已知原因：** delivery/receipt.rs 的 mark_said 只对待办等回执，普通附注在锁内直接算说过。证明和改法见 docs/plan-local/notice-rules.md。

**修法：** 普通附注和待办一样等写出回执，没收到就在下一次能带话时重说。一条附注可以同时在几份回复里，只挡同一接收者的同一个文件。用例在 `host_receipts.rs` 的 `broken_native_stdout_keeps_the_note_for_the_next_hook`。
