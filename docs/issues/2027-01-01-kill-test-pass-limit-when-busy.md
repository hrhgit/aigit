---
status: open
area: aigit-agent-next
seen: 2027-01-01 claude-code-dev 43fbd11c
seen: 2027-01-02 ruihuas-MacBook-Air.local d18ca00f12
---

# 新底座反复强杀的用例在机器忙时会因放行次数超限而失败

**现象：** `TestKilledOverAndOver` 在全套测试里失败一次：56 次 hook，强杀 18 次，放行 2，最慢 1.6 秒。记下 57 个调用，没有漏记，没有重复，崩溃 18 次都有记录。唯一不满足的是放行次数，上限是 hook 次数的五十分之一，这次只有 1。

**重现：** 2 核机器上同时跑 `cargo test -p aigit-disk` 和 `go test -count=1 ./aigit-plus/aigit-agent-next/... ./aigit-plus/aigit-run/...`。负载约 5 时单独跑 6 次全过，每次 157 到 224 次 hook，放行都是 0。

**影响：** 全套测试偶尔报失败，底座没有出错。连不上超过 1 秒就放行是[定好的行为](../plan-agent/service.md#出问题时agent-照常干活)。

2027-01-02 在 Mac 汇合副本并行跑四个包时复现。强杀 16 次，记下 16 次；37 次调用加一次预热全部在，重复 0 次。放行 1 次，最慢 1.21 秒，37 除以 50 取整后的上限为 0。保持断言，改用 `go test -p 2 -parallel 2 ./...` 全仓通过。

**已知原因：** 上限按 hook 次数算。机器越忙，5 秒内的 hook 越少，上限越低，放行反而越多。可以把放行次数和“不漏记、不重复”分开判断，放行只在机器不忙时卡上限。
