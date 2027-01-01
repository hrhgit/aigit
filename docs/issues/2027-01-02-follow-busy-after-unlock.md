---
status: open
area: aigit
seen: 2027-01-02 ruihuas-MacBook-Air.local 47dc1887e
seen: 2027-01-02 ruihuas-MacBook-Air.local 17c6c032
---

# 并行回归中目录解锁后偶发仍在等待跟进

**现象：** 在 Mac 同时跑多个构建和测试时，workdirs 的 record_gap::due_record_check_does_not_replace_a_live_follow_wait 有一轮在释放工作目录锁、运行 ls 之后等了 120 秒，最后看到的目录状态仍为 busy。锁释放前核对等待号未变等断言已通过。

**重现：** aigit run -- cargo test --no-fail-fast -j 2 -p aigit --test speed --test workdirs --test main_recovery --test spread_follow --test kernel_line --test kernel_interface --test no_prose_match -- --test-threads=3。单跑该项通过。复用同一测试程序交替调用改动前后两版 release 及新 debug 各 10 次均通过。

**影响：** 该轮不能确认解锁后目录已跟上主干，整组回归报失败。未定位原因，尚未在日常使用中复现。

2027-01-02 公共底座汇合时又出现一次。原用例只关闭文件。另一个并行测试如果刚好在创建进程，子进程可能在执行新程序前短暂保有同一把锁，影响唯一一次 `ls`。两处模拟占用现按正式程序的顺序先解锁再关文件。仍只运行一次 `ls`，保留对等待号和工作文件的检查。单跑和随后两轮整组工作目录测试中该项均通过，尚无跟踪记录能确认前两次失败的原因。
