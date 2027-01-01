---
status: open
area: aigit-agent-next
seen: 2027-01-02 ruihuas-MacBook-Air.local 7e04918e
---

# 新底座反复强杀后立即查询偶尔少两条调用

**现象：** TestKilledOverAndOver 在本机并行编译时失败一次。67 次 hook 加 1 次预热，结束时按调用号只查到 66 个，重复 0 个。强杀 16 次，放行 6 次，最慢约 1.39 秒。另有 2027-01-01-kill-test-pass-limit-when-busy 记录放行超限，那次调用数齐全。

**重现：** 在 macOS 的 aigit-plus/aigit-agent-next 目录用 TMPDIR=/tmp aigit run -- go test ./... -count=1，期间机器另有 Rust 编译。单独重跑该用例三次、再跑一次新底座全套均通过。

**影响：** 高负载下立即查到的调用数可能偏少，尚未确定稍后能否补齐。
