---
status: open
area: aigit-multi
seen: 2027-01-02 ruihuas-MacBook-Air.local 5dc71c1c3
---

# 共享测试的三处用例拿不到本机作者通知或目录

**现象：** macOS 上 shared_tests.rs 第 384 行，临时移走 agent 后，收到的失败记录有作者目录，held 为空，预期有 no_agent。第 474 行，合并旁支后记录的作者待办为 0 条，预期 1 条。第 727 行，JUnit 用例减少后作者机器收到警报，缺少预期的 dir。

**重现：** aigit run -- cargo test -p aigit-multi --test all -- shared_tests::a_side_landing_never_seen shared_tests::one_runner_receivers_use shared_tests::passing_junit_disappearances

**影响：** 三处用例无法验证共享测试把通知送达本机作者。

**已知原因：** 三项都使用 author_worktree 创建 Claude 本机会话。在 5dc71c1c3 的独立源码副本和多机同步优化工作目录中，同一台 Mac 在相同断言处失败。尚未定位丢失作者信息的位置。
