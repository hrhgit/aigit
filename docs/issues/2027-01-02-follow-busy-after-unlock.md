---
status: open
area: aigit
seen: 2027-01-02 ruihuas-MacBook-Air.local 47dc1887e
---

# 并行回归中目录解锁后偶发仍在等待跟进

**现象：** 在 Mac 同时跑多个构建和测试时，workdirs 的 record_gap::due_record_check_does_not_replace_a_live_follow_wait 有一轮在释放工作目录锁、运行 ls 之后等了 120 秒，最后看到的目录状态仍为 busy。锁释放前核对等待号未变等断言已通过。

**重现：** aigit run -- cargo test --no-fail-fast -j 2 -p aigit --test speed --test workdirs --test main_recovery --test spread_follow --test kernel_line --test kernel_interface --test no_prose_match -- --test-threads=3。单跑该项通过。复用同一测试程序交替调用改动前后两版 release 及新 debug 各 10 次均通过。

**影响：** 该轮不能确认解锁后目录已跟上主干，整组回归报失败。未定位原因，尚未在日常使用中复现。
