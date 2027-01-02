---
status: open
area: aigit-plus/aigit-agent-next
seen: 2027-01-02 claude-code-dev b6166722
---

# 机器很忙时审查流程的测试偶尔找不到会话

**现象：** 全包回归时 TestReviewFlow/1.files.called 失败一次：发完用户请求的 hook，紧接着给 claude/s1 贴标签，底座答 no_session。当时负载 11 到 15。

**重现：** 偶发。单独把 TestReviewFlow 连跑 3 遍（63 个子用例）都通过，当时负载 11 到 16。

**影响：** 只见于测试，重跑可过。

**已知原因：** 多半是底座没能在 1 秒内启动，hook 先放行，会话还没记下就来贴标签。这一次的日志没留下崩溃记录，没有直接证实。同一天负载到 21 时，TestNoticesSurvive、TestRunawayRules 也这样失败过，崩溃记录里都写着“1s 内没能启动底座”，单独重跑都通过。
