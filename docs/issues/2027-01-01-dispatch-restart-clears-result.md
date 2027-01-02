---
status: fixed
area: aigit-card
seen: 2027-01-01 claude-code-dev d3392e06
---

# 派工卡只差落地时重启，会清掉已写的结果，要求重写一遍

**现象：** 执行会话写完结果后落地遇到冲突，派工会再启动它。card start 把 Result、Lessons、Left 都清空，续做说明也要求再写一次结果。

**重现：** 读代码得出，没有单独实跑。见 aigit-card/dispatch.go 的 start 和 aigit-dispatch/run.go 的 retryReason。

**影响：** 多一遍重复的收尾。若只缩短续做说明而不保留结果，卡会以 no_result 失败。

**已知原因：** 开工时不分计划有没有变，一律清空。改法和证明见 docs/plan-local/notice-rules.md。

**解决：** 2027-01-02，卡上记下开工时给的计划版本。计划没变就保留结果，续做只说差哪步，计划变了仍清掉并给全文。
