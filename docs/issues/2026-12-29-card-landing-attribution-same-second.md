---
status: open
area: aigit-card
seen: 2026-12-29 claude-code-dev 2ab88e15
---

# 任务卡落地归属测试时好时坏：没有会话的落地有时算到刚开的卡上

**现象：** unattributed_landing_goes_only_to_sole_open_card 在 landings.rs:55 偶尔失败，刚开的卡“并发甲”名下多出一次落地。同一个程序重复跑 6 次失败 2 次。

**重现：** cargo test -p aigit-card --test cards landings::unattributed_landing_goes_only_to_sole_open_card，多跑几次。

**影响：** 整包测试会随机不过。真实使用中，开卡前一刻落地的改动可能算到新卡名下。

**已知原因：** 推测：归属按秒比较时间，上一步没有会话的落地和新卡开卡落在同一秒就会算进去。没有核对多出来的是哪次落地。相关代码在 298b6f23 引入，早于额度功能。
