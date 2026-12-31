---
status: fixed
area: aigit-agent
seen: 2026-12-31 claude-code-dev 5baf1f31
---

# Claude 的 5 小时额度用完被认成临时限流，派工重试三次后停下

**现象：** 2026-12-31 卡 ce93fb82 的 `claude` 以退出码 1 结束，输出 `You've hit your 5-hour limit · resets 5:40pm (UTC)`。派工按普通失败在 10、60、300 秒后各续做一次，然后停在 `paused/failed`，没有进入等额度。

**重现：** `aigit agent stop-reason claude <那次会话> --start <那一轮开始>` 答 `rate_limit`，没有重置时间。

**影响：** 额度恢复后没人接着做，要人发现后 `card continue`。

**已知原因：** 会话记录里没有单独的 `rate_limit_event`，额度状态记在报错那条自己的 `quotaLimits` 上（`status: rejected`、`resetsAt`），适配器不读它。同一时刻另外两张卡能等上，是因为那一轮恰好答了 `unknown`（见[选错轮次](2026-12-31-claude-stop-reason-turn-not-found.md)），派工转去另查额度。

**处理：** 适配器读 `quotaLimits`，答 `quota` 和重置时间。用例 `a_saved_limit_refusal_carries_its_own_quota_state` 的样例取自这次的会话记录。
