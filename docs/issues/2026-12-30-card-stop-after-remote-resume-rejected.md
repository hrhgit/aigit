---
status: open
area: aigit-card
seen: 2026-12-30 ruihuas-MacBook-Air.local 2c526458
---

# 跨机任务卡重新开工后，执行机叫停被当成旧操作

**现象：** a_card_for_another_machine_is_taken_there_and_followed_here 中，执行机重新开工后运行 card stop <卡号> --blocked，返回 error=changed，提示结果或操作来自旧的或不同的执行轮次、目录或会话。三插件整组运行中 facts 测试目标失败，单独复跑 facts 为 10 过 1 失败，定位到本用例。

**重现：** aigit test exec -- cargo test -p aigit-card --test facts a_card_for_another_machine_is_taken_there_and_followed_here。在用例里由发卡机暂停并继续，执行机重新 start，再在执行机 stop --blocked。

**影响：** 执行机无法用这次操作记下阻塞原因。
