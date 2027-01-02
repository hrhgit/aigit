---
status: fixed
area: aigit-card
seen: 2027-01-02 ruihuas-MacBook-Air.local cd2ed297c
---

# 计划未变时重启会保留结果，交接测试仍预期清空

**现象：** golden::delivery_golden_old_result 在 aigit-plus/aigit-card/tests/handoff/golden.rs:223 失败。执行机已写入 current，原计划重启后执行号变了，卡上 result 仍是 current，重放数据预期 null。

**重现：** aigit run -- cargo test -p aigit-test-kit --test handoff delivery_golden_old_result。Mac 独立克隆中，5dc71c1c3 和 870c1f073 均通过，cd2ed297c 失败。在 5dc71c1c3 上只应用 cd2ed297c，复现同一失败。

**影响：** 交接测试在重启处停下，后面的过期请求送达和新请求生效没有跑到。

**已知原因：** cd2ed297c 修复派工卡重启丢结果的问题，见 2027-01-01-dispatch-restart-clears-result.md。dispatch.go 的 start 按计划版本保留结果，符合 docs/plus/dispatch.md 的续做规则。formal/AigitFormal/Delivery/Relay.lean 第 71 行仍在 restart 时无条件把结果置空，formal/delivery-golden.json 的 relay 对照沿用该预期。

**处理：** 按计划版本不变时保留结果的规则修改 Relay 模型并重新生成对照数据。三项交接重放通过，旧请求被拒，基于新执行号的请求生效。
