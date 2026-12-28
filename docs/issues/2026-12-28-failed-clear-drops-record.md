---
status: open
area: aigit-test
seen: 2026-12-28 windows-wsl 9ea21cc0
---

# 撤回待办没成功时，待撤的记录也删了，旧待办可能还会送到

**现象：** notify.rs 的 clear_key 忽略 agent tell --clear 的结果，deliver.rs 的 flush_pending_tells 随后就删掉待发记录，不会重试。

**重现：** 从代码看出来的，没有实际碰到。让 agent tell --clear 失败一次即可核对。

**影响：** 已经修好的问题，作者之后仍可能被要求去修。
