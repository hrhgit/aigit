---
status: fixed
area: aigit-test
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 共用配置只设分块快编，稳定测试失败无法停放

**现象：** 审查卡 1ab0736a 用 Nextest 0.9.154 复现，主干已查明稳定失败的来源，park check 仍报 judge_block。

**重现：** 使用仓库的分块配置，在隔离仓库制造稳定失败。再配置全仓 aigit-test.fastCmd，对照运行。

**影响：** 仅配分块快编时停放判定无法开始，补上全仓快编后停放成功。

**已知原因：** judge::run 判测试用例时按 @all 取快编命令，共用配置仅在 block.nextest 上配置 fastCmd。

**处理：** 共用配置提供全仓快编，Nextest 通过 useGlobalFast 直接复用。真实 Nextest 0.9.154 验证了同一版只快编一次、稳定失败停下和修好放回。
