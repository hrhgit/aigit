---
status: fixed
area: aigit-agent
seen: 2026-12-31 claude-code-dev 5baf1f31
---

# Claude 停止原因按开始时间找轮次时，有时明明有额度报错却答 unknown

**现象：** 2026-12-31 卡 b31523f9 的两轮以额度报错结束，`stop-reason --start` 答 `unknown`。

**重现：** 会话 bb5fd0d8 上按 1798728480 和 1798730045 查询。

**影响：** 派工只能另查当前额度。查得到且已用完时照样等待，查询失败时退回普通重试（本机 17:40 后 `aigit agent quota claude` 答过 `quota_failed`，原因没查）。

**已知原因：** 适配器按 `user` 记录切轮次，请求记录按 hook 切，两边不一致。压缩摘要、后台任务通知也是 `user` 记录，hook 的同一轮被切成几段，报错落在后一段，开始时间只对得上第一段。另一种情形是下一轮的 `queue-operation`、`attachment` 记录排在它的 `user` 记录之前、时间在同一秒，上一段的时间范围盖到了下一段的开始，两段都匹配就按不唯一处理。1798728480 属于前一种（中间有压缩摘要），1798730045 按记录顺序推断是后一种。

agy 适配器的日志匹配没有轮次结束时间，问更早的一轮会拿到之后那轮的额度报错。派工只问刚结束的一轮，目前碰不到。

**处理：** TestLimitAcrossSummaryAndQueue 用原两轮时间戳核对 quota 和重置时间，TestLimitBelongsToOneRequest 核对同秒多轮。
