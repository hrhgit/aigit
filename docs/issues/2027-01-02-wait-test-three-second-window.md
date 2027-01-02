---
status: open
area: aigit-card
seen: 2027-01-02 claude-code-dev d89389ec
---

# 任务卡等待用例只留 3 秒，机器忙时误报失败

**现象：** wait_blocks_start_until_check_at_then_notifies_via_tick_write_and_turn_start 把 check_at 定在 3 秒后，再依次跑 retry、show、ls、status，才断言到点前 start 被拒。负载约 10 时前几步就超过 3 秒，start 正常开工，断言 not_queued 失败。

**重现：** 机器忙时跑 cargo test -p aigit-test-kit --test wait。空闲时单独连跑 4 次都通过。

**影响：** 偶尔误报失败，程序行为没错。
