---
status: open
area: aigit-test
seen: 2026-12-30 claude-code-dev 491fe6a9
seen: 2026-12-30 ruihuas-MacBook-Air.local 69ee246c
---

# 同一提交的快检在一条测试里编了两遍

**现象：** aigit-agent 的 inherited::skipped_b_is_shared_and_fixed_c_retries_both_exact_changes 稳定失败：同一个提交在 test/fast/work 里跑了两次 cargo，期望一次。

**重现：** cargo test -p aigit-agent --test all inherited::skipped_b_is_shared

**影响：** 两个 agent 碰到同一个编译失败时会重复编译。

**已知原因：** 没查清。试过给测试设 aigit-test.isolateFastCargo=true，仍是两次，不只是环境变量不同造成的。

## 日志大改之前的复跑

2026-12-30 在 macOS arm64 的隔离检出上，用 Cargo 1.100.1 在 `eba9c491` 真跑了一次，且只跑这个用例。

```sh
aigit test exec -- cargo test --offline -p aigit-agent --test all inherited::skipped_b_is_shared_and_fixed_c_retries_both_exact_changes -- --exact --nocapture
```

用例跑到了 `inherited.rs:294`，在核对修复后的主干提交时，期望的快检编译次数是 1，实际是 2，测试退出码 101。用例记录里的提交 `cab8fd4fa451` 两次都在 `repo/.git/aigit/test/fast/work` 运行 Cargo。两条 `active:` 记录来自各自的工作目录。

`eba9c491` 是日志大改 `3ead8b83` 的直接父提交。重复编译在日志大改之前已可复现，最早出现的版本和重复触发的原因待查。
