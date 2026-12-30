---
status: open
area: aigit-test
seen: 2026-12-30 claude-code-dev 491fe6a9
---

# 同一提交的快检在一条测试里编了两遍

**现象：** aigit-agent 的 inherited::skipped_b_is_shared_and_fixed_c_retries_both_exact_changes 稳定失败：同一个提交在 test/fast/work 里跑了两次 cargo，期望一次。

**重现：** cargo test -p aigit-agent --test all inherited::skipped_b_is_shared

**影响：** 两个 agent 碰到同一个编译失败时会重复编译。

**已知原因：** 没查清。试过给测试设 aigit-test.isolateFastCargo=true，仍是两次，不只是环境变量不同造成的。
