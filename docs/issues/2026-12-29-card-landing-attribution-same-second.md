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

**2026-12-31 补充：另一种表现已稳定重现。** 同一会话在一秒内依次记版本、给旧卡写结果、开新卡，改动会算到新卡名下。旧卡以为没有未落地的改动，提前变成 `closed`，等它的卡也会提前开工。在 claude-code-dev 上，同一场景各跑 4 次，本机装的 Rust 版（0.4.1-dev.470）和主干的 Go 版（e5d86748）结果相同：三步在同一秒全部出错，各隔 1.1 秒全部正确。迁到 Go 前后规则一致，不是迁移带来的。

`fields::a_written_result_survives_the_next_card_and_closes_on_landing` 因此时好时坏，单独连跑 10 次失败 9 次。重现：`cargo test -p aigit-test-kit --test cards fields::a_written`。

**这种表现的原因已确认：** 版本的 `created` 和卡的 `start`、`end` 都只精确到秒。`owners.go` 的 `attribute` 在两张卡都符合时选较新的一张。落地算到刚开的卡上，应是同一个原因，还没有单独核对。
