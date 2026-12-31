---
status: open
area: crates/aigit
seen: 2026-12-31 ruihuas-MacBook-Air.local a1bb29b5
---

# 松开主干锁后首次 queue list 偶发仍返回排队项

**现象：** Mac 并行测试中 kernel_consolidation/main.rs:192 期待空列表，实际 entry 1 仍为 queued，attempts 2。

**重现：** aigit test exec -- cargo test -p aigit --test kernel_and_queue

**影响：** 默认并发 219/220，改为四线程重跑时该项通过。

**已知原因：** 尚未定位，观察到的是读队列时的返回值。
