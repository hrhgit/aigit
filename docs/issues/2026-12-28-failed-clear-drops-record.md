---
status: fixed
area: aigit-test
seen: 2026-12-28 windows-wsl 9ea21cc0
---

# 撤回待办没成功时，待撤的记录也删了，旧待办可能还会送到

**现象：** notify.rs 的 clear_key 忽略 agent tell --clear 的结果，deliver.rs 的 flush_pending_tells 随后就删掉待发记录，不会重试。

**重现：** 从代码看出来的，没有实际碰到。让 agent tell --clear 失败一次即可核对。

**影响：** 已经修好的问题，作者之后仍可能被要求去修。

**修复：** `notify::clear_key` 与 `notify::mark_checking` 改为返回结果；待办对账与 `gone_clear` 仅在撤回成功（或目标目录已不存在）后删除 `tells` / `pending_tells` 记录，失败的保留并在下一轮与 `_tick` 中补撤。
